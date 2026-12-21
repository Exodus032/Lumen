//! File inputs and OS file drops, shell side: the native file chooser for
//! `EngineEvent::FileChooser` (on a helper thread; automation runs print a
//! marker and wait for `choose-files` instead, never opening a dialog) and
//! the files dragged from Explorer onto the window (`EngineCommand::FileDrag`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use lumen_common::forms::SelectedFile;
use lumen_common::geom::Point;
use lumen_common::msg::{EngineCommand, FileChooserRequest};
use lumen_common::net::mime_from_extension;

/// At most this many files from one picked or dropped folder.
const DIRECTORY_LIMIT: usize = 10_000;

/// Extensions the `accept` MIME types (`image/*`, `text/plain`) expand to in
/// the dialog's file type filter.
const KNOWN_EXTENSIONS: &[&str] = &[
    "html", "htm", "xhtml", "css", "js", "mjs", "json", "xml", "txt", "csv", "svg", "png", "jpg",
    "jpeg", "gif", "webp", "avif", "bmp", "ico", "woff", "woff2", "ttf", "otf", "wasm", "pdf",
    "zip", "gz", "mp4", "webm", "mp3", "ogg", "wav",
];

/// The files for chosen or dropped `paths`: a folder stands for every file
/// below it (`webkitRelativePath` set), missing paths are skipped.
pub fn selected_files(paths: &[PathBuf]) -> Vec<SelectedFile> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            out.extend(SelectedFile::from_dir(
                path,
                DIRECTORY_LIMIT.saturating_sub(out.len()),
            ));
        } else if let Some(file) = SelectedFile::from_path(path) {
            out.push(file);
        }
    }
    out
}

/// The automation line announcing a chooser request.
pub fn marker(request: &FileChooserRequest) -> String {
    format!(
        "lumen-file-chooser: multiple={} accept={}",
        request.multiple,
        request.accept.join(",")
    )
}

/// The dialog's file type for an `accept` list: `(label, "*.png;*.jpg")`,
/// `None` when it names nothing the dialog can filter by.
pub fn filter_spec(accept: &[String]) -> Option<(String, String)> {
    let mut patterns: Vec<String> = Vec::new();
    let mut add = |ext: &str| {
        let p = format!("*.{ext}");
        if !patterns.contains(&p) {
            patterns.push(p);
        }
    };
    for token in accept {
        if let Some(ext) = token.strip_prefix('.') {
            if !ext.is_empty() && !ext.contains(['*', ';', '/']) {
                add(ext);
            }
        } else if let Some((major, minor)) = token.split_once('/') {
            for ext in KNOWN_EXTENSIONS {
                let Some(mime) = mime_from_extension(ext) else {
                    continue;
                };
                let matches = if minor == "*" {
                    mime.split_once('/').is_some_and(|(m, _)| m == major)
                } else {
                    mime == token
                };
                if matches {
                    add(ext);
                }
            }
        }
    }
    if patterns.is_empty() {
        return None;
    }
    let all = |prefix: &str| accept.iter().all(|t| t.starts_with(prefix));
    let label = if all("image/") {
        "Image Files"
    } else if all("audio/") {
        "Audio Files"
    } else if all("video/") {
        "Video Files"
    } else {
        "Custom Files"
    };
    Some((label.to_owned(), patterns.join(";")))
}

/// The file chooser: one open at a time per window.
#[derive(Default)]
pub struct FileChooser {
    /// Automation: the engine waiting for `choose-files`.
    pending: Option<Sender<EngineCommand>>,
    /// A native dialog is open (cleared by its thread).
    open: Arc<AtomicBool>,
}

impl FileChooser {
    /// Answer `request` from the engine behind `engine`: in automation runs
    /// print [`marker`] and wait for [`FileChooser::answer`]; otherwise open
    /// the native dialog owned by `owner` on a helper thread, which answers
    /// the engine itself. A second request while a dialog is open is
    /// canceled at once.
    pub fn request(
        &mut self,
        engine: Sender<EngineCommand>,
        request: &FileChooserRequest,
        owner: isize,
        automation: bool,
    ) {
        if automation {
            eprintln!("{}", marker(request));
            if let Some(previous) = self.pending.replace(engine) {
                let _ = previous.send(EngineCommand::FilesChosen(Vec::new()));
            }
            return;
        }
        if self.open.swap(true, Ordering::AcqRel) {
            let _ = engine.send(EngineCommand::FilesChosen(Vec::new()));
            return;
        }
        let open = Arc::clone(&self.open);
        let (multiple, directory) = (request.multiple, request.directory);
        let filter = filter_spec(&request.accept);
        let cancel = engine.clone();
        let spawned = std::thread::Builder::new()
            .name("lumen-file-chooser".into())
            .spawn(move || {
                let paths = crate::sys::pick_files(owner, multiple, directory, filter);
                let _ = engine.send(EngineCommand::FilesChosen(selected_files(&paths)));
                open.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.open.store(false, Ordering::Release);
            let _ = cancel.send(EngineCommand::FilesChosen(Vec::new()));
        }
    }

    /// Automation `choose-files`: answer the pending request with `paths`
    /// (none = canceled). `false` when no request is pending.
    pub fn answer(&mut self, paths: &[PathBuf]) -> bool {
        let Some(engine) = self.pending.take() else {
            return false;
        };
        let _ = engine.send(EngineCommand::FilesChosen(selected_files(paths)));
        true
    }
}

/// Files dragged from the OS over the window. winit reports one
/// `HoveredFile`/`DroppedFile` per path in a burst and no pointer moves
/// while the drag is over the window; the app collects a burst and sends
/// it in `about_to_wait`, and polls the pointer while a drag is over it.
#[derive(Default)]
pub struct OsDrop {
    /// Paths of a drag that just entered (one burst).
    pub hovered: Vec<PathBuf>,
    /// Paths of a drop that just happened (one burst).
    pub dropped: Vec<PathBuf>,
    /// The files of the drag over the window (empty: none), sent with
    /// every step so the page sees a drag that comes back in.
    pub files: Vec<SelectedFile>,
    /// The last pointer position sent (window CSS px).
    pub over: Option<Point>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(s: &[&str]) -> Vec<String> {
        s.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn accept_lists_become_dialog_filters() {
        assert_eq!(
            filter_spec(&tokens(&[".png", ".JPG", ".png"])),
            Some(("Custom Files".into(), "*.png;*.JPG".into()))
        );
        let (label, spec) = filter_spec(&tokens(&["image/*"])).unwrap();
        assert_eq!(label, "Image Files");
        assert!(spec.contains("*.png") && spec.contains("*.svg") && !spec.contains("*.txt"));
        assert_eq!(
            filter_spec(&tokens(&["text/csv", ".tsv"])),
            Some(("Custom Files".into(), "*.csv;*.tsv".into()))
        );
        assert_eq!(filter_spec(&tokens(&["application/x-unknown"])), None);
        assert_eq!(filter_spec(&[]), None);
    }

    #[test]
    fn chosen_paths_become_files() {
        let dir = std::env::temp_dir().join(format!("lumen-files-{}", std::process::id()));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        std::fs::write(sub.join("b.png"), [1, 2, 3]).unwrap();
        let files = selected_files(&[dir.join("a.txt"), dir.join("missing.bin")]);
        assert_eq!(files.len(), 1);
        assert_eq!(
            (
                files[0].name.as_str(),
                files[0].mime.as_str(),
                files[0].size
            ),
            ("a.txt", "text/plain", 5)
        );
        assert!(files[0].relative_path.is_empty());
        let tree = selected_files(std::slice::from_ref(&dir));
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let rel: Vec<&str> = tree.iter().map(|f| f.relative_path.as_str()).collect();
        assert_eq!(rel, [format!("{name}/a.txt"), format!("{name}/sub/b.png")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
