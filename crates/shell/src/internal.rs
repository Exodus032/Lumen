//! Internal pages (`about:settings`, `about:bookmarks`), the bookmark store
//! and the import status shown on the settings page.
//!
//! The pages are generated HTML served by a [`Fetcher`] wrapper, so they go
//! through the normal pipeline (style, layout, paint) like any document and
//! survive reloads. Buttons are plain links to `about:import?…`, which the
//! shell intercepts before navigation.
//!
//! State is behind a `Mutex` because the fetcher is called on tab threads
//! while the UI thread updates bookmarks and status.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::net::{Destination, Fetcher, Method, Request, Response};
use lumen_common::{Result, Url};
use lumen_import::{Bookmark, Kind, Profile, Report};


pub const SETTINGS_URL: &str = "about:settings";
pub const BOOKMARKS_URL: &str = "about:bookmarks";

/// Outcome of the most recent import, as the settings page shows it.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub summary: String,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
    pub running: bool,
}

/// Saved bookmarks: `%APPDATA%\Lumen\bookmarks.tsv`.
#[derive(Debug, Default)]
pub struct Bookmarks {
    items: Vec<Bookmark>,
    path: Option<PathBuf>,
}

impl Bookmarks {
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("bookmarks.tsv"))
    }

    /// Load the file at `path` (kept in memory only when there is none).
    pub fn load(path: Option<PathBuf>) -> Bookmarks {
        let mut store = Bookmarks {
            items: Vec::new(),
            path,
        };
        if let Some(text) = store.path.as_deref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let mut cols = line.split('\t');
                let (Some(folder), Some(title), Some(url)) = (cols.next(), cols.next(), cols.next())
                else {
                    continue;
                };
                store.items.push(Bookmark {
                    folder: folder.split('\u{1f}').filter(|f| !f.is_empty()).map(str::to_owned).collect(),
                    title: title.to_owned(),
                    url: url.to_owned(),
                });
            }
        }
        store
    }

    pub fn items(&self) -> &[Bookmark] {
        &self.items
    }

    /// Add imported bookmarks, skipping URLs already stored. Returns how many
    /// were new.
    pub fn add(&mut self, imported: &[Bookmark]) -> usize {
        let mut added = 0;
        for bookmark in imported {
            if self.items.iter().any(|b| b.url == bookmark.url) {
                continue;
            }
            self.items.push(bookmark.clone());
            added += 1;
        }
        if added > 0 {
            self.save();
        }
        added
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let mut text = String::new();
        for b in &self.items {
            text.push_str(&format!(
                "{}\t{}\t{}\n",
                b.folder.join("\u{1f}"),
                b.title.replace(['\t', '\n'], " "),
                b.url
            ));
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("tsv.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// Internal pages plus the state they render, wrapping the real fetcher.
pub struct Pages {
    inner: Arc<dyn Fetcher>,
    bookmarks: Mutex<Bookmarks>,
    status: Mutex<Status>,
}

impl std::fmt::Debug for Pages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pages")
            .field("bookmarks", &self.bookmarks().items().len())
            .finish_non_exhaustive()
    }
}

impl Pages {
    pub fn new(inner: Arc<dyn Fetcher>, bookmarks: Bookmarks) -> Pages {
        Pages {
            inner,
            bookmarks: Mutex::new(bookmarks),
            status: Mutex::default(),
        }
    }

    fn bookmarks(&self) -> MutexGuard<'_, Bookmarks> {
        self.bookmarks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of the current import status.
    pub fn status_snapshot(&self) -> Status {
        self.status().clone()
    }

    pub fn set_running(&self, running: bool) {
        self.status().running = running;
    }

    /// Record a finished import and store its bookmarks. Returns the number of
    /// bookmarks added and whether any source was read.
    pub fn apply(&self, report: &Report) -> (bool, usize) {
        let bookmarks = self.bookmarks().add(&report.bookmarks);
        let mut summary = format!(
            "Imported {bookmarks} bookmarks, {} history entries and {} cookies",
            report.visits.len(),
            report.cookies.len()
        );
        if !report.sources.is_empty() {
            summary.push_str(&format!(" from {}", report.sources.join(", ")));
        }
        *self.status() = Status {
            summary,
            notes: report.notes.clone(),
            errors: report.errors.clone(),
            running: false,
        };
        (!report.sources.is_empty(), bookmarks)
    }

}

impl Fetcher for Pages {
    fn fetch(&self, request: &Request) -> Result<Response> {
        if request.destination == Destination::Document && request.method == Method::Get {
            match request.url.path() {
                "settings" => return Ok(page_html(&request.url, "Settings", &self.settings_body())),
                "bookmarks" => return Ok(page_html(&request.url, "Bookmarks", &self.bookmarks_body())),
                "import" => {
                    // Reached by a typed URL or reload; the shell handles
                    // clicks. Point back at settings.
                    return Ok(page_html(
                        &request.url,
                        "Import",
                        "<h1>Import</h1><p>Start an import from <a href=\"about:settings\">Settings</a>.</p>",
                    ));
                }
                _ => {}
            }
        }
        self.inner.fetch(request)
    }

    fn document_cookies(&self, url: &Url) -> String {
        self.inner.document_cookies(url)
    }

    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        self.inner.set_document_cookie(url, cookie);
    }
}

impl Pages {
    fn settings_body(&self) -> String {
        let status = self.status().clone();
        let mut html = String::from(
            "<h1>Settings</h1>\
             <nav><a href=\"about:bookmarks\">Bookmarks</a></nav>\
             <h2>Import browser data</h2>\
             <p class=\"muted\">Copies bookmarks, history and cookies out of another browser installed \
             on this computer. Nothing in that browser is changed.</p>",
        );
        if status.running {
            html.push_str("<p class=\"note\">Import running…</p>");
        } else if !status.summary.is_empty() {
            html.push_str(&format!("<p class=\"note\">{}</p>", esc(&status.summary)));
        }
        for note in &status.notes {
            html.push_str(&format!("<p class=\"warn\">{}</p>", esc(note)));
        }
        for error in &status.errors {
            html.push_str(&format!("<p class=\"warn\">{}</p>", esc(error)));
        }

        let profiles = lumen_import::detect();
        if profiles.is_empty() {
            html.push_str("<p>No supported browser was found.</p>");
        }
        html.push_str("<table>");
        for browser in lumen_import::source::BROWSERS {
            let own: Vec<&Profile> = profiles.iter().filter(|p| p.browser.id == browser.id).collect();
            if own.is_empty() {
                continue;
            }
            for profile in own {
                html.push_str(&format!(
                    "<tr><td class=\"name\">{}<br><span class=\"muted\">{}</span></td><td>",
                    esc(browser.name),
                    esc(&profile.label)
                ));
                html.push_str(&link("Import all", profile, None));
                for kind in [Kind::Bookmarks, Kind::History, Kind::Cookies] {
                    html.push_str(&link(
                        &format!("<span class=\"small\">{}</span>", capitalized(kind.label())),
                        profile,
                        Some(kind),
                    ));
                }
                html.push_str("</td></tr>");
            }
        }
        html.push_str("</table>");
        html
    }

    fn bookmarks_body(&self) -> String {
        let store = self.bookmarks();
        if store.items().is_empty() {
            return "<h1>Bookmarks</h1><p>No bookmarks yet. Import some from \
                    <a href=\"about:settings\">Settings</a>.</p>"
                .to_owned();
        }
        let mut html = format!(
            "<h1>Bookmarks</h1><p class=\"muted\">{} saved.</p>\
             <p><a href=\"about:settings\">Import more</a></p>",
            store.items().len()
        );
        let mut last_folder: Option<&[String]> = None;
        for bookmark in store.items() {
            if last_folder != Some(bookmark.folder.as_slice()) {
                if !bookmark.folder.is_empty() {
                    html.push_str(&format!(
                        "<h2>{}</h2>",
                        esc(&bookmark.folder.join(" / "))
                    ));
                }
                last_folder = Some(bookmark.folder.as_slice());
            }
            html.push_str(&format!(
                "<p><a href=\"{}\">{}</a></p>",
                esc(&bookmark.url),
                esc(&bookmark.title)
            ));
        }
        html
    }
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().collect::<String>() + chars.as_str())
}

/// `about:import` link for one profile and optional kind.
fn link(text: &str, profile: &Profile, kind: Option<Kind>) -> String {
    let mut href = format!(
        "about:import?from={}&profile={}",
        profile.browser.id,
        pct_encode(&profile.label)
    );
    if let Some(kind) = kind {
        href.push_str("&what=");
        href.push_str(kind.label());
    }
    format!("<a class=\"btn\" href=\"{href}\">{text}</a> ")
}

fn page_html(url: &Url, title: &str, body: &str) -> Response {
    let html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:sans-serif;margin:24px;color:#202124;max-width:50em}}\
         h1{{font-weight:300;font-size:2em;margin:0 0 .6em}}h2{{font-size:1.15em;margin:1.4em 0 .4em}}\
         a{{color:#1a73e8}}nav a{{margin-right:1em}}.muted{{color:#5f6368}}.small{{font-size:.85em}}\
         .note{{background:#e8f0fe;padding:8px 10px;border-radius:4px}}\
         .warn{{background:#fef7e0;padding:8px 10px;border-radius:4px}}\
         table{{border-collapse:collapse;width:100%}}td{{padding:8px 4px;border-bottom:1px solid #e0e0e0;vertical-align:top}}\
         td.name{{width:14em}}.btn{{display:inline-block;padding:3px 9px;border:1px solid #dadce0;\
         border-radius:14px;text-decoration:none}}</style></head>\n<body>{body}</body></html>\n"
    );
    Response {
        url: url.clone(),
        status: 200,
        headers: vec![
            ("Content-Type".to_owned(), "text/html; charset=utf-8".to_owned()),
            ("Content-Length".to_owned(), html.len().to_string()),
        ],
        body: html.into_bytes(),
    }
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Percent-encode everything outside the unreserved set.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parse an `about:import?from=…&profile=…&what=…` URL.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportRequest {
    pub browser: String,
    pub profile: String,
    pub kinds: Vec<Kind>,
}

impl ImportRequest {
    pub fn parse(url: &Url) -> Option<ImportRequest> {
        if url.as_str() != "about:import" && !url.as_str().starts_with("about:import?") {
            return None;
        }
        let mut request = ImportRequest {
            browser: String::new(),
            profile: String::new(),
            kinds: Vec::new(),
        };
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "from" => request.browser = value.into_owned(),
                "profile" => request.profile = value.into_owned(),
                "what" => request.kinds.push(Kind::parse(&value)?),
                _ => {}
            }
        }
        if request.browser.is_empty() {
            return None;
        }
        if request.kinds.is_empty() {
            request.kinds = vec![Kind::Bookmarks, Kind::History, Kind::Cookies];
        }
        Some(request)
    }
}

/// Everything an import applied, gathered off the UI thread.
#[derive(Debug, Default)]
pub struct Applied {
    pub report: Report,
    pub added: usize,
}

/// Run one import to completion (called on a helper thread).
pub fn run_import(request: &ImportRequest) -> Applied {
    let report = lumen_import::import(&request.browser, &request.profile, &request.kinds);
    Applied {
        report,
        added: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn import_url_roundtrip() {
        let profile = Profile {
            browser: lumen_import::Browser::by_id("chrome").unwrap(),
            label: "Work profile".into(),
            dir: PathBuf::new(),
        };
        let href = link("Import", &profile, Some(Kind::Cookies));
        assert_eq!(
            href,
            "<a class=\"btn\" href=\"about:import?from=chrome&profile=Work%20profile&what=cookies\">Import</a> "
        );
        let url = u("about:import?from=chrome&profile=Work%20profile&what=cookies");
        let parsed = ImportRequest::parse(&url).unwrap();
        assert_eq!(parsed.browser, "chrome");
        assert_eq!(parsed.profile, "Work profile");
        assert_eq!(parsed.kinds, vec![Kind::Cookies]);
    }

    #[test]
    fn import_url_defaults_to_all_kinds() {
        let parsed = ImportRequest::parse(&u("about:import?from=firefox")).unwrap();
        assert_eq!(parsed.kinds.len(), 3);
        assert!(ImportRequest::parse(&u("about:import")).is_none());
        assert!(ImportRequest::parse(&u("about:settings")).is_none());
    }

    #[test]
    fn escaping_covers_markup() {
        assert_eq!(esc("<b>\"&"), "&lt;b&gt;&quot;&amp;");
    }

    #[test]
    fn bookmarks_dedupe_by_url() {
        let dir = std::env::temp_dir().join(format!("lumen-bm-{}", std::process::id()));
        let path = dir.join("b.tsv");
        let _ = std::fs::remove_file(&path);
        let mut store = Bookmarks::load(Some(path.clone()));
        let item = Bookmark {
            folder: vec!["Bar".into()],
            title: "A".into(),
            url: "https://a.test/".into(),
        };
        assert_eq!(store.add(std::slice::from_ref(&item)), 1);
        assert_eq!(store.add(std::slice::from_ref(&item)), 0);
        let reloaded = Bookmarks::load(Some(path));
        assert_eq!(reloaded.items(), &[item]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_and_pages() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let mut report = Report::default();
        report.sources.push("Google Chrome › Default".into());
        report.bookmarks.push(Bookmark {
            folder: vec!["Bar".into()],
            title: "Example".into(),
            url: "https://example.test/".into(),
        });
        report.notes.push("3 cookies skipped".into());
        let (ok, added) = pages.apply(&report);
        assert!(ok);
        assert_eq!(added, 1);

        let settings = pages.fetch(&Request::get(u(SETTINGS_URL), Destination::Document)).unwrap();
        let body = String::from_utf8(settings.body).unwrap();
        assert!(body.contains("Imported 1 bookmarks"));
        assert!(body.contains("3 cookies skipped"));

        let page = pages.fetch(&Request::get(u(BOOKMARKS_URL), Destination::Document)).unwrap();
        let body = String::from_utf8(page.body).unwrap();
        assert!(body.contains("https://example.test/"));
        assert!(body.contains("<h2>Bar</h2>"));
    }

    #[test]
    fn non_document_requests_pass_through() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let mut req = Request::get(u(SETTINGS_URL), Destination::Style);
        req.headers.clear();
        // MapFetcher has no about: support, so a pass-through shows up as an error.
        assert!(pages.fetch(&req).is_err());
        req.destination = Destination::Document;
        assert!(pages.fetch(&req).is_ok());
    }
}
