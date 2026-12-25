//! Text clipboard (`sys::{set_clipboard_text, clipboard_text}`; other
//! platforms: none). Used by the omnibox, dialogs and pages
//! (`SetClipboard` / `RequestPaste` → `Paste`); [`Clipboard`] lets tests swap
//! in a fake.

/// The system clipboard as the shell uses it.
pub trait Clipboard: Send + Sync {
    /// Put `text` on the clipboard.
    fn copy(&self, text: &str);
    /// Read clipboard text (`None` when it holds none). Waits for a
    /// program that is busy with it: call off the UI thread.
    fn paste(&self) -> Option<String>;
}

/// The real clipboard ([`copy`], [`paste`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn copy(&self, text: &str) {
        copy(text);
    }

    fn paste(&self) -> Option<String> {
        paste()
    }
}

/// Put `text` on the clipboard. Automation runs
/// (`LUMEN_AUTOMATION`) report it on stderr (`lumen-clipboard: <escaped>`)
/// instead of replacing the user's clipboard.
pub fn copy(text: &str) {
    if std::env::var_os("LUMEN_AUTOMATION").is_some() {
        eprintln!("lumen-clipboard: {}", text.escape_debug());
        return;
    }
    #[cfg(windows)]
    crate::sys::set_clipboard_text(text);
    #[cfg(not(windows))]
    let _ = text;
}

/// Read clipboard text exactly (line breaks inside and at the end kept).
pub fn paste() -> Option<String> {
    #[cfg(windows)]
    return crate::sys::clipboard_text();
    #[cfg(not(windows))]
    None
}
