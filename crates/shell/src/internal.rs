//! Internal pages (`about:settings`, `about:bookmarks`, the themed
//! `about:newtab`), the bookmark store and the import status shown on the
//! settings page.
//!
//! Phase 4 (PLAN.md §10.5): `about:settings` is the settings UI. Its forms
//! submit with GET to `about:settings?…`; the shell applies such URLs only
//! when they come from a tab whose current document is internal
//! (`TabManager::is_internal`), never from web content — this module only
//! renders pages and never changes state while serving a request.
//!
//! The pages are generated HTML served by a [`Fetcher`] wrapper, so they go
//! through the normal pipeline (style, layout, paint) like any document and
//! survive reloads. Buttons are plain links to `about:import?…`, which the
//! shell intercepts before navigation.
//!
//! State is behind a `Mutex` because the fetcher is called on tab threads
//! while the UI thread updates bookmarks and status.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::address::Address;
use lumen_common::msg::TabMemory;
use lumen_common::net::{
    Client, Destination, EventSourceConn, EventSourceRequest, FetchStream, Fetcher, Initiator,
    Method, Request, Response, ResponseHead, Tainting, WebSocketConn, WebSocketRequest,
};
use lumen_common::style::{Color, ColorScheme};
use lumen_common::{Result, Url};
use lumen_import::{Bookmark, Kind, Profile, Report};

use crate::backups::Backup;
use crate::chrome::BarItem;
use crate::history::HistoryEntry;
use crate::icons::{IconSheet, Icons};
use crate::listing::{self, DownloadRow};
use crate::settings::{
    DarkPages, DnsChoice, LIVE_TABS_MAX, LIVE_TABS_MIN, MAX_STARTUP_PAGES, ProxyChoice,
    REVISION_FIELD, SearchEngine, Settings, Startup, ZOOM_LEVELS,
};
use crate::theme::{Theme, ThemeId};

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
        if let Some(text) = store
            .path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
        {
            for line in text.lines() {
                let mut cols = line.split('\t');
                let (Some(folder), Some(title), Some(url)) =
                    (cols.next(), cols.next(), cols.next())
                else {
                    continue;
                };
                store.items.push(Bookmark {
                    folder: folder
                        .split('\u{1f}')
                        .filter(|f| !f.is_empty())
                        .map(str::to_owned)
                        .collect(),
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

    pub fn contains(&self, url: &str) -> bool {
        self.items.iter().any(|b| b.url == url)
    }

    /// Ctrl+D / the omnibox star: bookmark `url` on the bookmarks bar, or
    /// remove it when already saved (anywhere). Whether it is bookmarked now.
    pub fn toggle(&mut self, url: &str, title: &str) -> bool {
        let bookmarked = if self.contains(url) {
            self.items.retain(|b| b.url != url);
            false
        } else {
            self.items.push(Bookmark {
                folder: vec![BAR_FOLDER.to_owned()],
                title: if title.trim().is_empty() { url } else { title }.to_owned(),
                url: url.to_owned(),
            });
            true
        };
        self.save();
        bookmarked
    }

    /// Forget the bookmarks of `url`.
    pub fn remove(&mut self, url: &str) {
        self.items.retain(|b| b.url != url);
        self.save();
    }

    /// The bookmarks of `url` are called `title` (nothing: the address) and
    /// lead `to`.
    pub fn edit(&mut self, url: &str, title: &str, to: &str) {
        for b in self.items.iter_mut().filter(|b| b.url == url) {
            let title = title.trim();
            b.title = if title.is_empty() { to } else { title }.to_owned();
            b.url = to.to_owned();
        }
        self.save();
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
        // Titles are the pages', imported folder names and URLs another
        // program's: none may end its line or column.
        let field = |s: &str| s.replace(|c: char| c.is_control(), " ");
        for b in &self.items {
            let folder: Vec<String> = b.folder.iter().map(|f| field(f)).collect();
            text.push_str(&format!(
                "{}\t{}\t{}\n",
                folder.join("\u{1f}"),
                field(&b.title),
                field(&b.url)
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

/// One tab on the About section's memory table (refreshed by the shell
/// from `EngineEvent::Memory` reports).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryRow {
    pub title: String,
    pub url: String,
    /// The tab has an engine (discarded tabs hold only a snapshot).
    pub live: bool,
    /// The engine's last report (`None`: not measured yet).
    pub memory: Option<TabMemory>,
}

/// Internal pages plus the state they render, wrapping the real fetcher.
pub struct Pages {
    inner: Arc<dyn Fetcher>,
    /// Shared with the incognito profile's pages ([`Pages::incognito`]).
    bookmarks: Arc<Mutex<Bookmarks>>,
    status: Mutex<Status>,
    /// The settings `about:settings` shows (kept in step by the shell) and
    /// their revision.
    settings: Mutex<Shown>,
    /// The theme `about:newtab` (and the settings page) are drawn in.
    theme: Mutex<Theme>,
    /// One-shot messages for one settings render each (`notice_url`).
    notices: Mutex<Notices>,
    /// The About section's per-tab memory table.
    memory: Mutex<Vec<MemoryRow>>,
    /// `--disable-javascript`: the JavaScript setting cannot turn it on.
    script_unavailable: AtomicBool,
    /// History as `about:history` renders it (copied by the shell when such
    /// a page loads).
    history: Mutex<Vec<HistoryEntry>>,
    /// The sessions it offers.
    sessions: Mutex<Vec<Backup>>,
    /// What `about:newtab` offers: names and addresses.
    top_sites: Mutex<Vec<(String, String)>>,
    /// The profile's site icons.
    icons: Arc<Mutex<Icons>>,
    /// The session's downloads for `about:downloads`, newest first.
    downloads: Mutex<Vec<DownloadRow>>,
    /// What `about:certificate` shows.
    certificate: Mutex<Option<lumen_net::ShownCertificate>>,
    /// The normal profile's site permissions ("Site settings").
    permissions: Mutex<Option<Arc<lumen_common::permissions::PermissionStore>>>,
    /// Whose lists "Ads and trackers" describes.
    blocker: Mutex<Option<Arc<lumen_blocker::Blocker>>>,
    /// The normal profile's saved passwords and addresses ("Passwords",
    /// "Addresses").
    autofill: Mutex<Option<Arc<crate::autofill::Stores>>>,
}

impl std::fmt::Debug for Pages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pages")
            .field("bookmarks", &self.bookmarks().items().len())
            .finish_non_exhaustive()
    }
}

/// The settings the pages show; `revision` grows with every change and is
/// rendered into each section form, so a form from an outdated page (the
/// settings changed in another tab) is recognised and not applied
/// (`settings::is_stale_form`).
#[derive(Debug, Default)]
struct Shown {
    settings: Settings,
    revision: u64,
}

/// Query field of `about:settings?notice=<id>`: the URL the shell loads in
/// the one tab that should show notice `<id>` (`Pages::notice_url`).
pub const NOTICE_FIELD: &str = "notice";

/// Notices waiting for their render at most (a tab closed before its
/// render leaves one behind; the oldest go first).
const MAX_PENDING_NOTICES: usize = 4;

/// Results of settings actions ("Cleared cookies.", "Not saved: …"), each
/// shown by exactly one render: the one of the URL `notice_url` returned.
#[derive(Debug, Default)]
struct Notices {
    next: u64,
    pending: Vec<(u64, String)>,
}

/// The folder Ctrl+D saves into (shown on the bookmarks bar).
const BAR_FOLDER: &str = "Bookmarks bar";

/// Folder names other browsers give their bookmarks bar (first folder
/// level of an imported bookmark), compared case-insensitively.
const BAR_FOLDERS: [&str; 4] = [
    "bookmarks bar",
    "bookmarks toolbar",
    "toolbar",
    "favorites bar",
];

/// Bookmarks-bar items at most.
const MAX_BAR_ITEMS: usize = 20;

impl Pages {
    pub fn new(inner: Arc<dyn Fetcher>, bookmarks: Bookmarks) -> Pages {
        Pages {
            inner,
            bookmarks: Arc::new(Mutex::new(bookmarks)),
            status: Mutex::default(),
            settings: Mutex::default(),
            theme: Mutex::default(),
            notices: Mutex::default(),
            memory: Mutex::default(),
            script_unavailable: AtomicBool::new(false),
            history: Mutex::default(),
            sessions: Mutex::default(),
            top_sites: Mutex::default(),
            icons: Arc::default(),
            downloads: Mutex::default(),
            certificate: Mutex::default(),
            permissions: Mutex::default(),
            blocker: Mutex::default(),
            autofill: Mutex::default(),
        }
    }

    /// The pages of an incognito profile over its own fetcher `inner`:
    /// the same bookmarks (Chrome shows and edits them in incognito), the
    /// current settings and JavaScript availability; its own history,
    /// downloads, notices and memory table.
    pub fn incognito(&self, inner: Arc<dyn Fetcher>) -> Pages {
        let pages = Pages {
            inner,
            bookmarks: Arc::clone(&self.bookmarks),
            status: Mutex::default(),
            settings: Mutex::default(),
            theme: Mutex::default(),
            notices: Mutex::default(),
            memory: Mutex::default(),
            script_unavailable: AtomicBool::new(
                self.script_unavailable
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            history: Mutex::default(),
            sessions: Mutex::default(),
            top_sites: Mutex::default(),
            icons: Arc::new(Mutex::new(Icons::incognito(Arc::clone(&self.icons)))),
            downloads: Mutex::default(),
            certificate: Mutex::default(),
            // Site settings show (and edit) the normal profile's decisions.
            permissions: Mutex::new(self.permissions()),
            blocker: Mutex::new(lock(&self.blocker).clone()),
            // Saved passwords and addresses are shared with incognito
            // windows.
            autofill: Mutex::new(self.autofill()),
        };
        pages.set_settings(self.settings_snapshot());
        pages
    }

    /// The site permissions "Site settings" lists and edits.
    pub fn set_permissions(&self, store: Arc<lumen_common::permissions::PermissionStore>) {
        *lock(&self.permissions) = Some(store);
    }

    pub fn permissions(&self) -> Option<Arc<lumen_common::permissions::PermissionStore>> {
        lock(&self.permissions).clone()
    }

    /// The blocker "Ads and trackers" describes.
    pub fn set_blocker(&self, blocker: Arc<lumen_blocker::Blocker>) {
        *lock(&self.blocker) = Some(blocker);
    }

    /// The stores the "Passwords" and "Addresses" sections list and edit.
    pub fn set_autofill(&self, stores: Arc<crate::autofill::Stores>) {
        *lock(&self.autofill) = Some(stores);
    }

    fn autofill(&self) -> Option<Arc<crate::autofill::Stores>> {
        lock(&self.autofill).clone()
    }

    /// Keeps the site icons in this file.
    #[must_use]
    pub fn with_icons(mut self, path: Option<PathBuf>) -> Pages {
        if let Some(path) = path {
            self.icons = Arc::new(Mutex::new(Icons::at(path)));
        }
        self
    }

    pub fn icons(&self) -> MutexGuard<'_, Icons> {
        lock(&self.icons)
    }

    pub fn bookmark_items(&self) -> Vec<Bookmark> {
        self.bookmarks().items().to_vec()
    }

    /// The sites `about:newtab` offers (set right before it loads).
    pub fn set_top_sites(&self, sites: Vec<(String, String)>) {
        *lock(&self.top_sites) = sites;
    }

    /// The history and earlier sessions `about:history` shows (set right before it loads).
    pub fn set_history(&self, entries: &[HistoryEntry], sessions: Vec<Backup>) {
        *lock(&self.sessions) = sessions;
        let mut shown = lock(&self.history);
        shown.clear();
        shown.extend_from_slice(entries);
    }

    /// The downloads `about:downloads` shows (newest first).
    pub fn set_downloads(&self, rows: Vec<DownloadRow>) {
        *lock(&self.downloads) = rows;
    }

    /// The certificate the user wants to see.
    pub fn set_certificate(&self, shown: Option<lumen_net::ShownCertificate>) {
        *lock(&self.certificate) = shown;
    }

    /// Whether `url` is bookmarked (the omnibox star).
    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks().contains(url)
    }

    /// Bookmark `url` or remove its bookmark; whether it is bookmarked now.
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> bool {
        self.bookmarks().toggle(url, title)
    }

    pub fn remove_bookmark(&self, url: &str) {
        self.bookmarks().remove(url);
    }

    pub fn edit_bookmark(&self, url: &str, title: &str, to: &str) {
        self.bookmarks().edit(url, title, to);
    }

    /// The settings the pages show (called at startup and after changes);
    /// a different value starts a new revision.
    pub fn set_settings(&self, settings: Settings) {
        let mut shown = lock(&self.settings);
        if shown.settings != settings {
            shown.settings = settings;
            shown.revision += 1;
        }
    }

    /// A copy of the settings the pages show.
    pub fn settings_snapshot(&self) -> Settings {
        lock(&self.settings).settings.clone()
    }

    /// The revision of the settings the pages show.
    pub fn settings_revision(&self) -> u64 {
        lock(&self.settings).revision
    }

    /// The theme internal pages are drawn in.
    pub fn set_theme(&self, theme: Theme) {
        *lock(&self.theme) = theme;
    }

    /// Register `notice` for one render and return the URL that shows it:
    /// `about:settings?notice=<id>`. The first fetch of that URL takes the
    /// notice; every later render (reload, history, other tabs) has none.
    pub fn notice_url(&self, notice: String) -> Url {
        let mut notices = lock(&self.notices);
        notices.next += 1;
        let id = notices.next;
        if notices.pending.len() == MAX_PENDING_NOTICES {
            notices.pending.remove(0);
        }
        notices.pending.push((id, notice));
        Url::parse(&format!("{SETTINGS_URL}?{NOTICE_FIELD}={id}")).expect("static URL")
    }

    /// The notice `url` was made for, if it is still waiting for its render.
    fn take_notice(&self, url: &Url) -> Option<String> {
        let id: u64 = url
            .query_pairs()
            .find(|(k, _)| k == NOTICE_FIELD)?
            .1
            .parse()
            .ok()?;
        let mut notices = lock(&self.notices);
        let i = notices.pending.iter().position(|(n, _)| *n == id)?;
        Some(notices.pending.remove(i).1)
    }

    /// The per-tab memory table of the About section.
    pub fn set_memory(&self, rows: Vec<MemoryRow>) {
        *lock(&self.memory) = rows;
    }

    /// Lumen runs without a script engine (`--disable-javascript`).
    pub fn set_script_unavailable(&self) {
        self.script_unavailable.store(true, Ordering::Relaxed);
    }

    /// Items for the bookmarks bar: the bookmarks directly in another
    /// browser's bookmarks-bar folder, else the first saved ones (at most
    /// [`MAX_BAR_ITEMS`]).
    pub fn bar_items(&self) -> Vec<BarItem> {
        let store = self.bookmarks();
        let in_bar = |b: &&Bookmark| {
            b.folder.len() == 1
                && BAR_FOLDERS
                    .iter()
                    .any(|f| b.folder[0].eq_ignore_ascii_case(f))
        };
        let bar: Vec<&Bookmark> = store.items().iter().filter(in_bar).collect();
        let chosen: Vec<&Bookmark> = if bar.is_empty() {
            store.items().iter().collect()
        } else {
            bar
        };
        chosen
            .into_iter()
            .filter_map(|b| {
                let url = Url::parse(&b.url).ok()?;
                let title = if b.title.trim().is_empty() {
                    url.host_str().unwrap_or(url.as_str()).to_owned()
                } else {
                    b.title.trim().to_owned()
                };
                Some(BarItem { title, url })
            })
            .take(MAX_BAR_ITEMS)
            .collect()
    }

    fn bookmarks(&self) -> MutexGuard<'_, Bookmarks> {
        self.bookmarks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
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
        let counted = |n: usize, one: &str, more: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {more}"),
        };
        let mut summary = format!(
            "Imported {}, {} and {}",
            counted(bookmarks, "bookmark", "bookmarks"),
            counted(report.visits.len(), "history entry", "history entries"),
            counted(report.cookies.len(), "cookie", "cookies")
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
    fn timing(&self, request: &Request) -> Option<lumen_common::net::FetchTiming> {
        self.inner.timing(request)
    }

    fn fetch(&self, request: &Request) -> Result<Response> {
        // Only the user and the browser's own pages open these.
        if request.destination == Destination::Document
            && request.method == Method::Get
            && request.url.scheme() == "about"
            && request.initiator == Initiator::Browser
        {
            match request.url.path() {
                "settings" => {
                    let theme = lock(&self.theme).clone();
                    let body = self.settings_body(&request.url, &theme);
                    return Ok(page_html(&request.url, "Settings", &body, &theme));
                }
                "bookmarks" => {
                    let q = query_value(&request.url, "q");
                    let body = listing::bookmarks_body(
                        self.bookmarks().items(),
                        &q,
                        &mut IconSheet::new(&mut self.icons()),
                    );
                    return Ok(self.page(&request.url, "Bookmarks", &body));
                }
                "history" => {
                    let q = query_value(&request.url, "q");
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let body = listing::history_body(
                        &lock(&self.history),
                        &lock(&self.sessions),
                        &q,
                        now,
                        crate::sys::local_utc_offset(),
                        &mut IconSheet::new(&mut self.icons()),
                    );
                    return Ok(self.page(&request.url, "History", &body));
                }
                "downloads" => {
                    let body = listing::downloads_body(&lock(&self.downloads));
                    return Ok(self.page(&request.url, "Downloads", &body));
                }
                "certificate" => {
                    let host = query_value(&request.url, "host");
                    let shown = lock(&self.certificate);
                    let shown = shown.as_ref().filter(|s| s.host == host);
                    let body = crate::certificate::body(&host, shown);
                    return Ok(self.page(&request.url, "Certificate", &body));
                }
                "devtools" => {
                    let theme = lock(&self.theme).clone();
                    return Ok(html_response(&request.url, crate::tools::html(&theme)));
                }
                "credits" => {
                    let (title, body) = crate::credits::page(request.url.query());
                    return Ok(self.page(&request.url, &esc(&title), &body));
                }
                "newtab" => {
                    let theme = self
                        .theme
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    let (template, name) = {
                        let shown = lock(&self.settings);
                        let settings = &shown.settings;
                        (
                            settings.search_template().to_owned(),
                            settings.search_name(),
                        )
                    };
                    let html = crate::newtab::html(
                        &theme,
                        &template,
                        name,
                        &lock(&self.top_sites),
                        &mut IconSheet::new(&mut self.icons()),
                    );
                    return Ok(html_response(&request.url, html));
                }
                "import" => {
                    // Reached by a typed URL or reload; the shell handles
                    // clicks. Point back at settings.
                    return Ok(self.page(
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

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        if matches!(request.url.scheme(), "http" | "https" | "blob") {
            return self.inner.fetch_stream(request, out);
        }
        let response = self.fetch(request)?;
        let head = ResponseHead {
            url: response.url,
            status: response.status,
            headers: response.headers,
            tainting: response.tainting,
        };
        if !out.head(head) {
            return Ok(());
        }
        if !response.body.is_empty() {
            out.chunk(&response.body);
        }
        Ok(())
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }

    fn document_cookies(&self, client: &Client) -> String {
        self.inner.document_cookies(client)
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        self.inner.hidden(page, top)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        self.inner.hidden_by_name(page, top, names)
    }

    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        self.inner.set_document_cookie(client, cookie);
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        self.inner.websocket(request)
    }

    fn event_source(
        self: std::sync::Arc<Self>,
        request: EventSourceRequest,
    ) -> Result<EventSourceConn> {
        self.inner.clone().event_source(request)
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        self.inner.rtc()
    }
}

impl Pages {
    /// An internal page in the current theme.
    fn page(&self, url: &Url, title: &str, body: &str) -> Response {
        let theme = lock(&self.theme).clone();
        page_html(url, title, body, &theme)
    }

    /// The settings UI (PLAN.md §10.5): one GET form per section, each
    /// with a hidden `section` field, submitting to `about:settings`; theme
    /// choices and actions are links. No script; every interpolated string
    /// is escaped.
    fn settings_body(&self, url: &Url, theme: &Theme) -> String {
        let (s, rev) = {
            let shown = lock(&self.settings);
            (shown.settings.clone(), shown.revision)
        };
        let notice = self.take_notice(url);
        let mut html = String::with_capacity(12 * 1024);
        html.push_str(
            "<div class=\"settings\"><nav class=\"side\"><h1>Settings</h1>\
             <a class=\"item\" href=\"#appearance\">Appearance</a>\
             <a class=\"item\" href=\"#startup\">On startup</a>\
             <a class=\"item\" href=\"#search\">Search engine</a>\
             <a class=\"item\" href=\"#privacy\">Privacy and security</a>\
             <a class=\"item\" href=\"#ads\">Ads and trackers</a>\
             <a class=\"item\" href=\"#downloads\">Downloads</a>\
             <a class=\"item\" href=\"#network\">Network</a>\
             <a class=\"item\" href=\"#spelling\">Spelling</a>\
             <a class=\"item\" href=\"#passwords\">Passwords</a>\
             <a class=\"item\" href=\"#addresses\">Addresses</a>\
             <a class=\"item\" href=\"#sites\">Site settings</a>\
             <a class=\"item\" href=\"#javascript\">JavaScript</a>\
             <a class=\"item\" href=\"#performance\">Performance</a>\
             <span class=\"sep\"></span>\
             <a class=\"item\" href=\"#import\">Import</a>\
             <a class=\"item\" href=\"#about\">About Lumen</a>\
             <span class=\"sep\"></span>\
             <a class=\"item\" href=\"about:bookmarks\">Bookmarks</a></nav>\
             <div class=\"panes\">",
        );
        if let Some(notice) = notice {
            let _ = write!(html, "<p class=\"note\">{}</p>", esc(&notice));
        }
        self.appearance_section(&mut html, &s, rev, theme);
        startup_section(&mut html, &s, rev);
        search_section(&mut html, &s, rev);
        privacy_section(&mut html, &s, rev);
        self.ads_section(&mut html, &s, rev);
        downloads_section(&mut html, &s, rev);
        network_section(&mut html, &s, rev);
        spelling_section(&mut html, &s, rev);
        self.passwords_section(&mut html, &s, rev);
        self.addresses_section(&mut html, &s, rev);
        self.sites_section(&mut html);
        self.javascript_section(&mut html, &s, rev);
        performance_section(&mut html, &s, rev);
        self.import_section(&mut html);
        self.about_section(&mut html);
        html.push_str("</div></div>");
        html
    }

    fn appearance_section(&self, html: &mut String, s: &Settings, rev: u64, theme: &Theme) {
        html.push_str(
            "<section id=\"appearance\"><h2>Appearance</h2>\
             <p class=\"label\">Theme</p><div class=\"themes\">",
        );
        for id in ThemeId::ALL {
            // Preview: strip color behind the active-tab color and accent.
            // `System` shows the palette it currently resolves to.
            let p = crate::theme::resolve(id, theme.scheme);
            let _ = write!(
                html,
                "<a class=\"theme{}\" href=\"about:settings?theme={}\">\
                 <span class=\"swatch\" style=\"background:{}\">\
                 <span class=\"swatch-tab\" style=\"background:{}\"></span>\
                 <span class=\"swatch-bar\" style=\"background:{}\"></span></span>\
                 <span class=\"theme-name\">{}</span></a>",
                if id == s.theme { " on" } else { "" },
                id.as_str(),
                css(p.frame),
                css(p.tab_active),
                css(p.accent),
                esc(id.label())
            );
        }
        html.push_str("</div>");
        form_start(html, "appearance", rev);
        let mut zooms: Vec<u16> = ZOOM_LEVELS.to_vec();
        if !zooms.contains(&s.page_zoom) {
            zooms.push(s.page_zoom);
            zooms.sort_unstable();
        }
        let options: Vec<(String, String)> = zooms
            .iter()
            .map(|z| (z.to_string(), format!("{z} %")))
            .collect();
        html.push_str("<p class=\"row\"><label>Page zoom ");
        select(html, "page_zoom", &options, &s.page_zoom.to_string());
        html.push_str("</label></p>");
        checkbox(
            html,
            "show_bookmarks_bar",
            s.show_bookmarks_bar,
            "Show bookmarks bar",
            "Bookmarks from another browser's bookmarks bar, else the first saved ones.",
        );
        let options = DarkPages::ALL.map(|v| (v.as_str().to_owned(), v.label().to_owned()));
        html.push_str("<p class=\"row\"><label>Dark pages ");
        select(html, "dark_pages", &options, s.dark_pages.as_str());
        html.push_str(
            "</label><br><span class=\"muted small\">Sites with a dark version show it. Lumen \
             darkens the others, except for pictures and videos. You can change this for a site \
             in its page information.</span></p>",
        );
        form_end(html);
    }

    /// "Passwords": saved sign-ins per site (password hidden) with a
    /// "Remove" link each, and the sites never offered saving; actions go
    /// through the settings bridge (`action=password-remove`,
    /// `action=never-remove`).
    fn passwords_section(&self, html: &mut String, s: &Settings, rev: u64) {
        html.push_str(
            "<section id=\"passwords\"><h2>Passwords</h2>\
             <p class=\"muted\">Lumen offers to save passwords you sign in with and fills them \
             in when you come back. They are encrypted for your Windows account.</p>",
        );
        form_start(html, "passwords", rev);
        checkbox(
            html,
            "save_passwords",
            s.save_passwords,
            "Offer to save passwords",
            "",
        );
        html.push_str(SAVE_FORM);
        let stores = self.autofill();
        let store = stores.as_ref().map(|s| &s.passwords);
        let saved = store.map(|s| s.all()).unwrap_or_default();
        if saved.is_empty() {
            html.push_str("<p class=\"muted\">No saved passwords.</p>");
        }
        for c in &saved {
            let user = if c.username.is_empty() {
                "(no username)"
            } else {
                c.username.as_str()
            };
            let _ = write!(
                html,
                "<p class=\"row\"><span class=\"label\">{}</span> {} \
                 <span class=\"muted\">{}</span> \
                 <a href=\"about:settings?action=password-remove&amp;origin={}&amp;username={}\">Remove</a></p>",
                esc(&c.origin),
                esc(user),
                crate::autofill::DOTS,
                esc(&query_component(&c.origin)),
                esc(&query_component(&c.username))
            );
        }
        html.push_str(
            "<details><summary>Import passwords</summary><p class=\"muted\">From a CSV file \
             that another browser or a password manager saved. Passwords you have already are \
             replaced where the site and username match.</p><p class=\"row\">\
             <a class=\"btn\" href=\"about:settings?action=passwords-import\">Choose file</a></p>\
             </details>",
        );
        if !saved.is_empty() {
            html.push_str(
                "<details><summary>Export passwords</summary><p class=\"warn\">The file is not \
                 encrypted: anyone who can open it can read all your passwords. Delete it as soon \
                 as you have used it.</p><p class=\"row\">\
                 <a class=\"btn\" href=\"about:settings?action=passwords-export\">Save as CSV file</a>\
                 </p></details>",
            );
        }
        let never = store.map(|s| s.never_sites()).unwrap_or_default();
        if !never.is_empty() {
            html.push_str("<p class=\"label\">Never saved</p>");
            for origin in &never {
                let _ = write!(
                    html,
                    "<p class=\"row\">{} <a href=\"about:settings?action=never-remove&amp;origin={}\">Remove</a></p>",
                    esc(origin),
                    esc(&query_component(origin))
                );
            }
        }
        html.push_str("</section>");
    }

    /// "Addresses": what forms get from autofill, each address with a form to
    /// change it (`action=address-save`) and a "Remove" link
    /// (`action=address-remove`), a form for a new one, and the sites not
    /// asked about (`action=address-never-remove`).
    fn addresses_section(&self, html: &mut String, s: &Settings, rev: u64) {
        html.push_str(
            "<section id=\"addresses\"><h2>Addresses</h2>\
             <p class=\"muted\">Lumen asks before it saves an address you send in a form, and \
             offers it when another form wants one. Addresses are encrypted for your Windows \
             account. Payment cards are never saved.</p>",
        );
        form_start(html, "addresses", rev);
        checkbox(
            html,
            "save_addresses",
            s.save_addresses,
            "Save and fill addresses",
            "",
        );
        html.push_str(SAVE_FORM);
        let stores = self.autofill();
        let store = stores.as_ref().map(|s| &s.addresses);
        let saved = store.map(|s| s.all()).unwrap_or_default();
        if saved.is_empty() {
            html.push_str("<p class=\"muted\">No saved addresses.</p>");
        }
        for a in &saved {
            let id = crate::addresses::id(a);
            let _ = write!(
                html,
                "<details><summary>{}</summary>",
                esc(&crate::addresses::summary(a, None, 6))
            );
            address_form(html, Some(a), &id);
            html.push_str("</details>");
        }
        html.push_str("<details><summary>Add an address</summary>");
        address_form(html, None, "");
        html.push_str("</details>");
        let never = store.map(|s| s.never_sites()).unwrap_or_default();
        if !never.is_empty() {
            html.push_str("<p class=\"label\">Never saved</p>");
            for origin in &never {
                let _ = write!(
                    html,
                    "<p class=\"row\">{} <a href=\"about:settings?action=address-never-remove&amp;origin={}\">Remove</a></p>",
                    esc(origin),
                    esc(&query_component(origin))
                );
            }
        }
        html.push_str("</section>");
    }

    /// "Ads and trackers": the switch for every site, and where the filter
    /// lists come from and how old they are.
    fn ads_section(&self, html: &mut String, s: &Settings, rev: u64) {
        html.push_str("<section id=\"ads\"><h2>Ads and trackers</h2>");
        form_start(html, "ads", rev);
        checkbox(
            html,
            "block_ads",
            s.block_ads,
            "Block ads and trackers",
            "Requests to advertising and tracking servers never leave, and the places they \
             leave empty are closed. The icon in front of the address switches this off for \
             one site.",
        );
        html.push_str(SAVE_FORM);
        let Some(blocker) = lock(&self.blocker).clone() else {
            html.push_str("</section>");
            return;
        };
        let status = blocker.status();
        html.push_str("<p class=\"label\">Filter lists</p><p class=\"muted\">");
        for (i, source) in lumen_blocker::store::SOURCES.iter().enumerate() {
            let _ = write!(
                html,
                "{}<a href=\"{}\">{}</a>",
                if i > 0 { " and " } else { "" },
                esc(source.url),
                esc(source.name)
            );
        }
        html.push_str(
            " say what is blocked. They are made by volunteers and are not part of Lumen, \
             which fetches them from <a href=\"https://easylist.to/\">easylist.to</a> every few \
             days.</p>",
        );
        let state = match status.updated {
            _ if status.running => "Updating the lists\u{2026}".to_owned(),
            Some(at) => format!(
                "Updated {}, {} rules",
                listing::short_date(at, crate::sys::local_utc_offset()),
                grouped(status.rules)
            ),
            None => "The lists are not here yet, so nothing is blocked".to_owned(),
        };
        let _ = write!(html, "<p>{}</p>", esc(&state));
        if let Some(problem) = status.problem.filter(|_| !status.running) {
            let _ = write!(
                html,
                "<p class=\"warn\">Last update failed: {}</p>",
                esc(&problem)
            );
        }
        html.push_str(
            "<p class=\"row\"><a class=\"btn\" href=\"about:settings?action=ads-update\">\
             Update now</a></p></section>",
        );
    }

    /// "Site settings": every origin with a decision, one form each (a
    /// select per permission, Chrome's "Ask (default)/Allow/Block") and a
    /// "Reset permissions" link; actions go through the settings bridge
    /// (`action=site`, `action=site-reset`).
    fn sites_section(&self, html: &mut String) {
        use lumen_common::permissions::{PermissionName, Setting};
        html.push_str(
            "<section id=\"sites\"><h2>Site settings</h2>\
             <p class=\"muted\">What you decided when sites asked, and what Lumen does \
             differently on a site.</p>",
        );
        let rows = self.permissions().map(|p| p.sites()).unwrap_or_default();
        if rows.is_empty() {
            html.push_str("<p class=\"muted\">Every site has the usual settings.</p>");
        }
        let options = |labels: [&str; 3]| -> Vec<(String, String)> {
            let values = ["ask", "allow", "block"].into_iter().zip(labels);
            values.map(|(v, l)| (v.to_owned(), l.to_owned())).collect()
        };
        let asked = options(["Ask (default)", "Allow", "Block"]);
        let switched = options(["As in the settings", "On", "Off"]);
        for row in rows {
            let _ = write!(
                html,
                "<form method=\"get\" action=\"about:settings\" class=\"site\">\
                 <input type=\"hidden\" name=\"action\" value=\"site\">\
                 <input type=\"hidden\" name=\"origin\" value=\"{0}\">\
                 <p class=\"label\">{0}</p>",
                esc(&row.origin)
            );
            let mut automatic = Vec::new();
            for name in PermissionName::ALL {
                let shown = match name.is_switch() {
                    true => PermissionName::SWITCHES.contains(&name),
                    false => name != PermissionName::PersistentStorage,
                };
                if !shown {
                    continue;
                }
                let options = if name.is_switch() { &switched } else { &asked };
                let current = row.permissions.iter().find(|p| p.0 == name).map_or(
                    Setting::Ask,
                    |&(_, s, auto)| {
                        if auto {
                            automatic.push(name.label());
                            Setting::Ask
                        } else {
                            s
                        }
                    },
                );
                let _ = write!(html, "<p class=\"row\"><label>{} ", esc(name.label()));
                select(html, name.as_str(), options, current.as_str());
                html.push_str("</label></p>");
            }
            if !automatic.is_empty() {
                let _ = write!(
                    html,
                    "<p class=\"muted small\">Blocked automatically after repeated dismissals: {}</p>",
                    esc(&automatic.join(", "))
                );
            }
            let _ = write!(
                html,
                "<p class=\"row\"><button type=\"submit\">Save</button> \
                 <a href=\"about:settings?action=site-reset&amp;origin={}\">Reset</a></p></form>",
                esc(&query_component(&row.origin))
            );
        }
        html.push_str("</section>");
    }

    fn javascript_section(&self, html: &mut String, s: &Settings, rev: u64) {
        html.push_str("<section id=\"javascript\"><h2>JavaScript</h2>");
        if self.script_unavailable.load(Ordering::Relaxed) {
            html.push_str(
                "<p class=\"warn\">Lumen was started with --disable-javascript; \
                 JavaScript stays off until it is started without it.</p>",
            );
        }
        form_start(html, "javascript", rev);
        checkbox(
            html,
            "javascript",
            s.javascript,
            "Sites can use JavaScript",
            "Applies to pages loaded from now on; open pages keep their mode until reloaded.",
        );
        form_end(html);
    }

    fn import_section(&self, html: &mut String) {
        let status = self.status().clone();
        html.push_str(
            "<section id=\"import\"><h2>Import browser data</h2>\
             <p class=\"muted\">Copies bookmarks, history and cookies out of another browser installed \
             on this computer. Nothing in that browser is changed.</p>",
        );
        if status.running {
            html.push_str("<p class=\"note\">Import running…</p>");
        } else if !status.summary.is_empty() {
            let _ = write!(html, "<p class=\"note\">{}</p>", esc(&status.summary));
        }
        for note in status.notes.iter().chain(&status.errors) {
            let _ = write!(html, "<p class=\"warn\">{}</p>", esc(note));
        }

        let profiles = lumen_import::detect();
        if profiles.is_empty() {
            html.push_str("<p>No supported browser was found.</p>");
        }
        html.push_str("<table>");
        for browser in lumen_import::source::BROWSERS {
            for profile in profiles.iter().filter(|p| p.browser.id == browser.id) {
                let _ = write!(
                    html,
                    "<tr><td class=\"name\">{}<br><span class=\"muted\">{}</span></td><td class=\"small\">",
                    esc(browser.name),
                    esc(&profile.label)
                );
                html.push_str(&link("Import all", profile, None));
                for kind in [Kind::Bookmarks, Kind::History, Kind::Cookies] {
                    html.push_str(&link(&capitalized(kind.label()), profile, Some(kind)));
                }
                html.push_str("</td></tr>");
            }
        }
        html.push_str("</table></section>");
    }

    fn about_section(&self, html: &mut String) {
        let used = crate::sys::memory_use();
        let _ = write!(
            html,
            "<section id=\"about\"><h2>About Lumen</h2>\
             <p>Lumen {}, a low-memory browser.</p>\
             <p>Lumen is made possible by other <a href=\"{}\">free software</a>.</p><p>Memory: <b>{}</b> ({} in the browser itself, {} in its helpers, \
             {} shared between them)</p>",
            esc(env!("CARGO_PKG_VERSION")),
            crate::credits::CREDITS_URL,
            mb(used.sum()),
            mb(used.browser),
            mb(used.helpers),
            mb(used.shared)
        );
        let rows = lock(&self.memory).clone();
        if rows.is_empty() {
            html.push_str(
                "<p class=\"muted\">Per-tab figures appear after the tabs report them: \
                 use Refresh.</p>",
            );
        } else {
            html.push_str(
                "<table><tr><th>Tab</th><th>Total</th><th>DOM</th><th>Style</th><th>Layout</th>\
                 <th>Display</th><th>Images</th><th>Script</th></tr>",
            );
            for row in &rows {
                let _ = write!(
                    html,
                    "<tr><td class=\"name\">{}<br><span class=\"muted small\">{}</span></td>",
                    esc(&row.title),
                    esc(&row.url)
                );
                match (row.live, row.memory) {
                    (false, _) => {
                        html.push_str("<td colspan=\"7\" class=\"muted\">discarded (0 MB)</td>")
                    }
                    (true, None) => {
                        html.push_str("<td colspan=\"7\" class=\"muted\">not measured yet</td>")
                    }
                    (true, Some(m)) => {
                        for bytes in [
                            m.total(),
                            m.dom,
                            m.style,
                            m.layout,
                            m.display,
                            m.images,
                            m.script,
                        ] {
                            let _ = write!(html, "<td class=\"num\">{}</td>", mb(bytes));
                        }
                    }
                }
                html.push_str("</tr>");
            }
            html.push_str("</table>");
        }
        html.push_str(
            "<p><a class=\"btn\" href=\"about:settings?action=refresh\">Refresh</a> \
             <span class=\"muted small\">Estimates from each tab's own data structures; \
             shared caches (fonts, images in flight, HTTP cache) are counted once in the process figure.</span></p>\
             </section>",
        );
    }
}

/// The value of `name` in the query of `url`, or "".
fn query_value(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().collect::<String>() + chars.as_str()
    })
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

/// The theme's color as CSS.
fn css(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

fn page_html(url: &Url, title: &str, body: &str, theme: &Theme) -> Response {
    // The settings page is two columns (section menu left, panes right).
    let main_class = if url.path() == "settings" {
        " class=\"wide\""
    } else {
        ""
    };
    let scheme = match theme.scheme {
        ColorScheme::Light => "light",
        ColorScheme::Dark => "dark",
    };
    let (bg, text, surface, surface_text, muted, line, accent, hi, hi_text, warning, hover) = (
        css(theme.ntp_background),
        css(theme.ntp_text),
        css(theme.surface),
        css(theme.surface_text),
        css(theme.surface_muted),
        css(theme.surface_line),
        css(theme.accent),
        css(theme.highlight),
        css(theme.highlight_text),
        css(theme.warning),
        css(theme.button_hover),
    );
    let icon = IconSheet::BASE;
    let html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <meta name=\"color-scheme\" content=\"{scheme}\">\
         <style>body{{font-family:sans-serif;margin:0;background:{bg};color:{text}}}\
         main{{max-width:48em;margin:0 auto;padding:24px}}\
         main.wide{{max-width:none;margin:0;padding:0}}\
         .settings{{display:block}}\
         .side{{position:fixed;top:24px;left:24px;width:230px;margin:0;z-index:1}}\
         .side h1{{font-size:1.5em;margin:0 0 16px 10px}}\
         .side .item{{display:block;padding:7px 12px;margin:0 0 2px;border-radius:16px;\
         color:{surface_text};text-decoration:none}}\
         .side .item:hover,.side .item:focus{{background:{hi};color:{hi_text}}}\
         .side .sep{{display:block;height:1px;margin:12px 10px;background:{line}}}\
         .panes{{margin-left:280px;margin-right:24px;padding-top:24px;max-width:56em}}\
         h1{{font-weight:300;font-size:2em;margin:0 0 .5em}}h2{{font-size:1.15em;margin:0 0 .5em;padding-top:14px}}\
         section{{background:{surface};color:{surface_text};border:1px solid {line};border-radius:8px;\
         padding:0 18px 10px;margin:0 0 16px}}\
         a{{color:{accent}}}nav{{margin:0 0 16px}}nav a{{margin-right:.8em}}.muted{{color:{muted}}}\
         .small{{font-size:.85em}}.label{{font-weight:bold;margin:8px 0 4px}}.row{{margin:8px 0}}\
         .note{{background:{hi};color:{hi_text};padding:8px 10px;border-radius:4px}}\
         .warn{{border-left:4px solid {warning};padding:6px 10px}}\
         table{{border-collapse:collapse;width:100%}}\
         td,th{{padding:6px 4px;border-bottom:1px solid {line};vertical-align:top;text-align:left}}\
         td.name{{width:14em}}td.num{{text-align:right;white-space:nowrap}}\
         input.wide{{width:28em}}\
         button,select,input:not([type=checkbox]):not([type=radio]){{font:14px sans-serif;padding:6px 8px;\
         border:1px solid {line};border-radius:4px;background:{surface};color:{surface_text}}}\
         button{{padding:6px 16px;color:{accent}}}button:hover{{background:{hover}}}\
         input:focus,select:focus,button:focus-visible{{outline:0;border-color:{accent}}}\
         .btn{{display:inline-block;padding:3px 10px;margin:2px 0;border:1px solid {line};\
         border-radius:14px;text-decoration:none}}\
         .btn.on{{background:{hi};color:{hi_text};border-color:{accent};font-weight:bold}}\
         .themes{{margin:4px 0 10px}}\
         .languages{{columns:2;margin:0 0 10px}}.languages label{{display:block;padding:3px 0}}\
         .theme{{display:inline-block;margin:0 8px 8px 0;padding:5px;border:1px solid {line};\
         border-radius:8px;text-decoration:none;color:{surface_text};vertical-align:top}}\
         .theme.on{{border-color:{accent};background:{hi};color:{hi_text};font-weight:bold}}\
         .swatch{{display:block;width:92px;height:46px;border:1px solid {line};border-radius:5px}}\
         .swatch-tab{{display:block;width:58px;height:24px;margin:6px 0 0 6px;border-radius:4px}}\
         .swatch-bar{{display:block;height:5px;margin-top:9px;border-radius:3px}}\
         .theme-name{{display:block;font-size:.85em;margin-top:4px}}\
         td.time{{width:6em;white-space:nowrap;font-variant-numeric:tabular-nums}}\
         a.x{{color:{muted};text-decoration:none;padding:0 8px}}\
         details{{border-top:1px solid {line}}}summary{{padding:8px 0;cursor:default}}\
         summary a{{text-decoration:none}}\
         @media (max-width:720px){{.side{{position:static;width:auto;padding:16px 16px 0}}\
         .side .item{{display:inline-block}}.side .sep{{display:none}}\
         .panes{{margin:0 16px;padding-top:16px}}input.wide,.about input[type=text]{{width:100%;box-sizing:border-box}}}}\
         .field{{display:inline-block;width:10em}}.about input[type=text]{{width:20em}}\
         {icon}\
         .kind{{float:right;line-height:20px}}.about{{padding:0 0 8px 16px}}.about p{{margin:4px 0 8px}}\
         summary .btn.kind{{margin:-4px 0}}\
         .license{{white-space:pre-wrap;overflow-wrap:break-word;font-size:12px;line-height:1.5;margin:14px 0}}</style></head>\n\
         <body><main{main_class}>{body}</main></body></html>\n"
    );
    html_response(url, html)
}

/// `bytes` as megabytes (MiB, like `MEMORY.md`).
fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens a section form: GET to `about:settings`, hidden `section` and the
/// settings revision it shows.
fn form_start(html: &mut String, section: &str, rev: u64) {
    let _ = write!(
        html,
        "<form method=\"get\" action=\"about:settings\">\
         <input type=\"hidden\" name=\"section\" value=\"{section}\">\
         <input type=\"hidden\" name=\"{REVISION_FIELD}\" value=\"{rev}\">"
    );
}

/// The Save button, closing the form.
const SAVE_FORM: &str = "<p class=\"row\"><button type=\"submit\">Save</button></p></form>";

/// The Save button, closing the form and its section.
fn form_end(html: &mut String) {
    html.push_str(SAVE_FORM);
    html.push_str("</section>");
}

fn checkbox(html: &mut String, name: &str, checked: bool, label: &str, help: &str) {
    let _ = write!(
        html,
        "<p class=\"row\"><label><input type=\"checkbox\" name=\"{name}\"{}> {}</label>",
        if checked { " checked" } else { "" },
        esc(label)
    );
    if !help.is_empty() {
        let _ = write!(html, "<br><span class=\"muted small\">{}</span>", esc(help));
    }
    html.push_str("</p>");
}

/// The fields of a saved address (`None`: of a new one) with Save, and
/// Remove for the one called `id`.
fn address_form(html: &mut String, address: Option<&Address>, id: &str) {
    let _ = write!(
        html,
        "<form method=\"get\" action=\"about:settings\" class=\"about\" autocomplete=\"off\">\
         <input type=\"hidden\" name=\"action\" value=\"address-save\">\
         <input type=\"hidden\" name=\"id\" value=\"{id}\">"
    );
    for (field, label) in crate::address_bubble::FORM {
        let value = address.and_then(|a| a.get(field)).unwrap_or_default();
        let _ = write!(
            html,
            "<p class=\"row\"><label><span class=\"field\">{}</span>\
             <input type=\"text\" name=\"{}\" value=\"{}\"></label></p>",
            esc(label),
            field.token(),
            esc(&value)
        );
    }
    html.push_str("<p class=\"row\"><button type=\"submit\">Save</button>");
    if address.is_some() {
        let _ = write!(
            html,
            " <a href=\"about:settings?action=address-remove&amp;id={id}\">Remove</a>"
        );
    }
    html.push_str("</p></form>");
}

fn radio(html: &mut String, name: &str, value: &str, checked: bool, label: &str) {
    let _ = write!(
        html,
        "<p class=\"row\"><label><input type=\"radio\" name=\"{name}\" value=\"{}\"{}> {}</label></p>",
        esc(value),
        if checked { " checked" } else { "" },
        esc(label)
    );
}

/// `s` percent-encoded for a query value (unreserved characters stay).
fn query_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn select(html: &mut String, name: &str, options: &[(String, String)], selected: &str) {
    let _ = write!(html, "<select name=\"{name}\">");
    for (value, label) in options {
        let _ = write!(
            html,
            "<option value=\"{}\"{}>{}</option>",
            esc(value),
            if value == selected { " selected" } else { "" },
            esc(label)
        );
    }
    html.push_str("</select>");
}

fn startup_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str("<section id=\"startup\"><h2>On startup</h2>");
    form_start(html, "startup", rev);
    for v in Startup::ALL {
        radio(html, "startup", v.as_str(), v == s.startup, v.label());
    }
    html.push_str(
        "<p class=\"label\">Pages</p><p class=\"muted small\">Used with \"Open a specific page \
         or set of pages\". Leave a field empty to remove it.</p>",
    );
    for page in &s.startup_pages {
        let _ = write!(
            html,
            "<p><input class=\"wide\" type=\"text\" name=\"startup_page\" value=\"{}\"></p>",
            esc(page)
        );
    }
    if s.startup_pages.len() < MAX_STARTUP_PAGES {
        html.push_str(
            "<p><input class=\"wide\" type=\"text\" name=\"startup_page\" value=\"\" \
             placeholder=\"Add a page, e.g. example.com\"></p>",
        );
    }
    form_end(html);
}

fn search_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str(
        "<section id=\"search\"><h2>Search engine</h2>\
         <p class=\"muted small\">Used for searches typed in the address bar and on the New Tab page.</p>",
    );
    form_start(html, "search", rev);
    for engine in SearchEngine::ALL {
        radio(
            html,
            "search",
            engine.as_str(),
            engine == s.search,
            engine.label(),
        );
    }
    let _ = write!(
        html,
        "<p class=\"row\"><label>Custom search URL, %s marks the query<br>\
         <input class=\"wide\" type=\"text\" name=\"search_custom\" value=\"{}\" \
         placeholder=\"https://example.com/search?q=%s\"></label></p>",
        esc(&s.search_custom)
    );
    form_end(html);
}

fn network_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str("<section id=\"network\"><h2>Network</h2>");
    form_start(html, "network", rev);
    html.push_str("<p class=\"label\">Proxy</p>");
    let field = |html: &mut String, name, label, value: &str, hint, more: &str| {
        let _ = write!(
            html,
            "<p class=\"row\"><input class=\"wide\" type=\"text\" name=\"{name}\" \
             aria-label=\"{label}\" value=\"{}\" placeholder=\"{hint}\"{more}></p>",
            esc(value)
        );
    };
    for choice in ProxyChoice::ALL {
        let on = choice == s.proxy;
        radio(html, "proxy", choice.as_str(), on, choice.label());
        match choice {
            ProxyChoice::Manual => {
                let hint = "proxy.example:8080";
                field(
                    html,
                    "proxy_server",
                    "Proxy server",
                    &s.proxy_server,
                    hint,
                    "",
                );
            }
            ProxyChoice::Script => {
                let hint = "https://proxy.example/proxy.pac";
                field(
                    html,
                    "proxy_script",
                    "Setup script",
                    &s.proxy_script,
                    hint,
                    "",
                );
            }
            _ => {}
        }
    }
    html.push_str("<p class=\"label\">Secure DNS</p>");
    for choice in DnsChoice::ALL {
        radio(
            html,
            "dns",
            choice.as_str(),
            choice == s.dns,
            choice.label(),
        );
    }
    let hint = "https://dns.example/dns-query";
    let list = " list=\"dns-servers\"";
    field(html, "dns_server", "DNS server", &s.dns_server, hint, list);
    html.push_str("<datalist id=\"dns-servers\">");
    for (name, address) in crate::secure_dns::PROVIDERS {
        let _ = write!(html, "<option value=\"{address}\">{}</option>", esc(name));
    }
    html.push_str(
        "</datalist><p class=\"muted small\">Encrypts which sites you look up. Changes here take \
         effect the next time Lumen starts.</p>",
    );
    form_end(html);
}

fn spelling_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str("<section id=\"spelling\"><h2>Spelling</h2>");
    form_start(html, "spelling", rev);
    checkbox(
        html,
        "check_spelling",
        s.check_spelling,
        "Underline misspelled words while you write",
        "Checked by Windows on this computer. A right click on a word offers corrections.",
    );
    #[cfg(windows)]
    let available = crate::sys::spelling::available();
    #[cfg(not(windows))]
    let available: &[(String, String)] = &[];
    let unknown = s
        .spelling_languages
        .iter()
        .filter(|t| !available.iter().any(|(tag, _)| tag == *t));
    let all = available
        .iter()
        .map(|(tag, name)| (tag, name))
        .chain(unknown.map(|t| (t, t)));
    let chosen = s.spelling_languages.len();
    let _ = write!(
        html,
        "<details><summary>Languages: {}</summary><p class=\"muted small\">None selected: the \
         languages set up in Windows. More can be added in the Windows settings, under Time &amp; \
         language.</p><div class=\"languages\">",
        match chosen {
            0 => "set up in Windows".to_owned(),
            n => format!("{n} selected"),
        }
    );
    for (tag, name) in all {
        let on = s.spelling_languages.contains(tag);
        let _ = write!(
            html,
            "<label><input type=\"checkbox\" name=\"spelling_language\" value=\"{}\"{}> {}</label>",
            esc(tag),
            if on { " checked" } else { "" },
            esc(name)
        );
    }
    html.push_str("</div></details>");
    form_end(html);
}

fn downloads_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str("<section id=\"downloads\"><h2>Downloads</h2>");
    form_start(html, "downloads", rev);
    let usual = crate::downloads::download_dir(|k| std::env::var_os(k));
    let usual = usual.map(|p| p.display().to_string()).unwrap_or_default();
    let _ = write!(
        html,
        "<p class=\"row\"><label>Location<br>\
         <input class=\"wide\" type=\"text\" name=\"download_folder\" value=\"{}\" \
         placeholder=\"{}\"></label></p>",
        esc(&s.download_folder),
        esc(&usual)
    );
    checkbox(
        html,
        "ask_download",
        s.ask_download,
        "Ask where to save each file before downloading",
        "",
    );
    form_end(html);
}

/// `142306` as `142,306`.
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn privacy_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str("<section id=\"privacy\"><h2>Privacy and security</h2>");
    form_start(html, "privacy", rev);
    checkbox(
        html,
        "block_third_party_cookies",
        s.block_third_party_cookies,
        "Block third-party cookies",
        "Requests a page makes to other sites neither send nor store cookies.",
    );
    checkbox(
        html,
        "do_not_track",
        s.do_not_track,
        "Send a \"Do Not Track\" request",
        "Adds DNT: 1 to every request; sites may ignore it.",
    );
    checkbox(
        html,
        "global_privacy_control",
        s.global_privacy_control,
        "Send Global Privacy Control",
        "Adds Sec-GPC: 1 to every request and tells scripts through navigator.globalPrivacyControl.",
    );
    checkbox(
        html,
        "answer_cookie_windows",
        s.answer_cookie_windows,
        "Reject cookie windows",
        "Lumen chooses \"Reject all\" for you, and only that: a window without a safe way to refuse \
         stays open. You can turn this off for a site in its page information.",
    );
    checkbox(
        html,
        "download_pdfs",
        s.download_pdfs,
        "Download PDFs",
        "PDF files are saved to your downloads instead of opening in Lumen's PDF viewer.",
    );
    html.push_str("<p class=\"row\"><button type=\"submit\">Save</button></p></form>");
    html.push_str(
        "<p class=\"label\" id=\"clear\">Clear browsing data</p>\
         <form method=\"get\" action=\"about:settings\">\
         <input type=\"hidden\" name=\"action\" value=\"clear\">\
         <p class=\"row\"><label>Time range ",
    );
    let ranges = [
        ("1", "Last hour"),
        ("24", "Last 24 hours"),
        ("168", "Last 7 days"),
        ("672", "Last 4 weeks"),
        ("0", "All time"),
    ];
    let ranges = ranges.map(|(value, label)| (value.to_owned(), label.to_owned()));
    select(html, "hours", &ranges, "0");
    html.push_str("</label></p>");
    for (value, label, checked) in [
        (
            "history",
            "Browsing history and earlier sessions (also resets visited link colors)",
            true,
        ),
        (
            "cookies",
            "Cookies and site data (signs you out of most sites)",
            false,
        ),
        ("downloads", "Download history (the files stay)", false),
        ("cache", "Cached files", true),
        (
            "sites",
            "Site settings (permissions sites were given or denied)",
            false,
        ),
        ("passwords", "Passwords and other sign-in data", false),
        ("autofill", "Autofill form data and addresses", false),
    ] {
        if value == "cache" {
            html.push_str(
                "<p class=\"row muted small\">Always cleared completely, whatever the time range:</p>",
            );
        }
        let _ = write!(
            html,
            "<p class=\"row\"><label><input type=\"checkbox\" name=\"what\" value=\"{value}\"{}> {}</label></p>",
            if checked { " checked" } else { "" },
            esc(label)
        );
    }
    html.push_str(
        "<p class=\"row\"><button type=\"submit\">Clear data</button></p></form></section>",
    );
}

fn performance_section(html: &mut String, s: &Settings, rev: u64) {
    html.push_str(
        "<section id=\"performance\"><h2>Performance and memory</h2>\
         <p class=\"muted small\">Hidden tabs stay loaded as long as together they need little \
         memory. Others are discarded: their memory is freed and they reload when shown again.</p>",
    );
    form_start(html, "performance", rev);
    let automatic = ("0".to_owned(), "as memory allows".to_owned());
    let counts = (LIVE_TABS_MIN..=LIVE_TABS_MAX).map(|n| (n.to_string(), format!("at most {n}")));
    let tabs: Vec<(String, String)> = std::iter::once(automatic).chain(counts).collect();
    html.push_str("<p class=\"row\"><label>Tabs kept loaded ");
    select(html, "max_live_tabs", &tabs, &s.max_live_tabs.to_string());
    html.push_str("</label></p>");
    let mut minutes: Vec<u16> = vec![0, 1, 5, 10, 15, 30, 60, 120, 240];
    if !minutes.contains(&s.discard_after_minutes) {
        minutes.push(s.discard_after_minutes);
        minutes.sort_unstable();
    }
    let minutes: Vec<(String, String)> = minutes
        .into_iter()
        .map(|m| {
            let label = match m {
                0 => "never".to_owned(),
                1 => "after 1 minute".to_owned(),
                m => format!("after {m} minutes"),
            };
            (m.to_string(), label)
        })
        .collect();
    html.push_str("<p class=\"row\"><label>Discard hidden tabs ");
    select(
        html,
        "discard_after_minutes",
        &minutes,
        &s.discard_after_minutes.to_string(),
    );
    html.push_str("</label></p>");
    checkbox(
        html,
        "throttle_background",
        s.throttle_background,
        "Throttle background tabs",
        "Timers of hidden tabs run at most once a second.",
    );
    checkbox(
        html,
        "hardware_video",
        s.hardware_video,
        "Use hardware acceleration for video",
        "The graphics card decodes large videos, which takes far less of the processor. Without \
         one, or while a game has the whole screen, the processor does it.",
    );
    form_end(html);
}

/// A `200 text/html` response with `html` as its body.
fn html_response(url: &Url, html: String) -> Response {
    Response {
        url: url.clone(),
        status: 200,
        headers: vec![
            (
                "Content-Type".to_owned(),
                "text/html; charset=utf-8".to_owned(),
            ),
            ("Content-Length".to_owned(), html.len().to_string()),
        ],
        body: html.into_bytes(),
        tainting: Tainting::Basic,
    }
}

pub(crate) fn esc(s: &str) -> String {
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
pub(crate) fn pct_encode(s: &str) -> String {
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
    Applied { report, added: 0 }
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
    fn bookmark_toggle_adds_to_the_bar_then_removes() {
        let dir = std::env::temp_dir().join(format!("lumen-bm-test-{}", std::process::id()));
        let path = dir.join("bookmarks.tsv");
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Bookmarks::load(Some(path.clone()));
        assert!(store.toggle("https://a.test/", "A page"));
        assert!(store.contains("https://a.test/"));
        assert_eq!(store.items()[0].folder, [BAR_FOLDER]);
        assert!(store.toggle("https://b.test/", " "));
        assert_eq!(
            store.items()[1].title,
            "https://b.test/",
            "untitled: the URL"
        );
        // Persisted: a fresh load sees both.
        assert_eq!(Bookmarks::load(Some(path.clone())).items().len(), 2);
        store.edit("https://a.test/", " Renamed ", "https://c.test/");
        let read = Bookmarks::load(Some(path.clone()));
        assert_eq!(read.items()[0].title, "Renamed");
        assert!(read.contains("https://c.test/") && !read.contains("https://a.test/"));
        store.edit("https://c.test/", "A page", "https://a.test/");
        assert!(!store.toggle("https://a.test/", "A page"));
        assert!(!store.contains("https://a.test/"));
        let pages = Pages::new(Arc::new(lumen_common::fakes::MapFetcher::new()), store);
        assert!(pages.is_bookmarked("https://b.test/"));
        assert!(
            pages
                .bar_items()
                .iter()
                .any(|b| b.url.as_str() == "https://b.test/")
        );
        assert!(!pages.toggle_bookmark("https://b.test/", ""));
        assert!(Bookmarks::load(Some(path)).items().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Neither a page title nor another program's data adds bookmarks.
    #[test]
    fn bookmarks_do_not_forge_lines() {
        let dir = std::env::temp_dir().join(format!("lumen-bm-lines-{}", std::process::id()));
        let path = dir.join("b.tsv");
        let line = "x\n\tbank\thttps://evil.test/\r\n";
        let mut store = Bookmarks::load(Some(path.clone()));
        store.toggle("https://a.test/", line);
        store.add(&[bookmark(&[line], line, &format!("https://b.test/{line}"))]);
        let urls: Vec<String> = Bookmarks::load(Some(path))
            .items()
            .iter()
            .map(|b| b.url.clone())
            .collect();
        assert_eq!(urls.len(), 2, "{urls:?}");
        assert!(urls.iter().all(|u| !u.starts_with("https://evil.test/")));
        let _ = std::fs::remove_dir_all(&dir);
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

        let settings = pages
            .fetch(&Request::from_browser(
                u(SETTINGS_URL),
                Destination::Document,
            ))
            .unwrap();
        let body = String::from_utf8(settings.body).unwrap();
        assert!(body.contains("Imported 1 bookmark,"));
        assert!(body.contains("3 cookies skipped"));

        let page = pages
            .fetch(&Request::from_browser(
                u(BOOKMARKS_URL),
                Destination::Document,
            ))
            .unwrap();
        let body = String::from_utf8(page.body).unwrap();
        assert!(body.contains("https://example.test/"));
        assert!(body.contains("<h2>Bar</h2>"));
    }

    #[test]
    fn non_document_requests_pass_through() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let mut req = Request::from_browser(u(SETTINGS_URL), Destination::Style);
        req.headers.clear();
        // MapFetcher has no about: support, so a pass-through shows up as an error.
        assert!(pages.fetch(&req).is_err());
        req.destination = Destination::Document;
        assert!(pages.fetch(&req).is_ok());
    }

    fn bookmark(folder: &[&str], title: &str, url: &str) -> Bookmark {
        Bookmark {
            folder: folder.iter().map(|f| (*f).to_owned()).collect(),
            title: title.into(),
            url: url.into(),
        }
    }

    #[test]
    fn bar_items_prefer_the_bookmarks_bar_folder() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        assert!(pages.bar_items().is_empty());
        let report = Report {
            bookmarks: vec![
                bookmark(&["Other bookmarks"], "Other", "https://other.test/"),
                bookmark(&["Bookmarks bar"], "Bar", "https://bar.test/"),
                bookmark(&["Bookmarks bar", "Sub"], "Nested", "https://nested.test/"),
                bookmark(&["toolbar"], "", "https://untitled.test/x"),
                bookmark(&["Bookmarks bar"], "Bad", "not a url"),
            ],
            ..Report::default()
        };
        pages.apply(&report);
        let items = pages.bar_items();
        let got: Vec<(&str, &str)> = items
            .iter()
            .map(|b| (b.title.as_str(), b.url.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("Bar", "https://bar.test/"),
                ("untitled.test", "https://untitled.test/x")
            ]
        );

        // Without a bar folder: the first saved bookmarks, at most 20.
        let pages = Pages::new(
            Arc::new(lumen_common::fakes::MapFetcher::new()),
            Bookmarks::default(),
        );
        let report = Report {
            bookmarks: (0..30)
                .map(|i| bookmark(&["Menu"], &format!("B{i}"), &format!("https://b{i}.test/")))
                .collect(),
            ..Report::default()
        };
        pages.apply(&report);
        let items = pages.bar_items();
        assert_eq!(items.len(), MAX_BAR_ITEMS);
        assert_eq!(items[0].title, "B0");
    }

    #[test]
    fn internal_pages_use_the_theme() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let theme = crate::theme::resolve(ThemeId::Dark, ColorScheme::Light);
        pages.set_theme(theme.clone());
        for url in [SETTINGS_URL, BOOKMARKS_URL] {
            let body = pages
                .fetch(&Request::from_browser(u(url), Destination::Document))
                .unwrap()
                .body;
            let body = String::from_utf8(body).unwrap();
            assert!(body.contains(&format!("background:{}", css(theme.ntp_background))));
            assert!(body.contains(&format!(
                "content=\"{}\"",
                match theme.scheme {
                    ColorScheme::Light => "light",
                    ColorScheme::Dark => "dark",
                }
            )));
            assert!(!body.contains("<script"));
        }
    }

    #[test]
    fn settings_page_shows_notice_memory_and_js_flag() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let fetch_url = |pages: &Pages, url: &Url| {
            String::from_utf8(
                pages
                    .fetch(&Request::from_browser(url.clone(), Destination::Document))
                    .unwrap()
                    .body,
            )
            .unwrap()
        };
        let fetch = |pages: &Pages| fetch_url(pages, &u(SETTINGS_URL));
        let html = fetch(&pages);
        assert!(html.contains("use Refresh"));
        assert!(!html.contains("--disable-javascript"));
        assert!(html.contains(env!("CARGO_PKG_VERSION")));
        let cleared = pages.notice_url("Cleared cookies.".into());
        pages.set_script_unavailable();
        pages.set_memory(vec![
            MemoryRow {
                title: "Live".into(),
                url: "https://live.test/".into(),
                live: true,
                memory: Some(TabMemory {
                    dom: 1 << 20,
                    script: 1 << 20,
                    ..TabMemory::default()
                }),
            },
            MemoryRow {
                title: "Gone".into(),
                url: "https://gone.test/".into(),
                live: false,
                memory: None,
            },
        ]);
        let note = "<p class=\"note\">Cleared cookies.</p>";
        // Other settings renders never show it.
        assert!(!fetch(&pages).contains(note));
        let html = fetch_url(&pages, &cleared);
        assert!(html.contains(note));
        assert!(html.contains("--disable-javascript"));
        assert!(html.contains("<td class=\"num\">2.0 MB</td>"), "total");
        assert!(html.contains("discarded"));
    }

    #[test]
    fn notices_show_once_in_their_own_render() {
        let inner: Arc<dyn Fetcher> = Arc::new(lumen_common::fakes::MapFetcher::new());
        let pages = Pages::new(inner, Bookmarks::default());
        let shows = |url: &Url, text: &str| {
            let body = pages
                .fetch(&Request::from_browser(url.clone(), Destination::Document))
                .unwrap()
                .body;
            String::from_utf8(body)
                .unwrap()
                .contains(&format!("<p class=\"note\">{text}</p>"))
        };
        let a = pages.notice_url("Not saved A".into());
        let b = pages.notice_url("Not saved B".into());
        assert_ne!(a, b);
        assert!(a.as_str().starts_with("about:settings?notice="));
        // Each tab's render shows only its own notice, exactly once.
        assert!(!shows(&u(SETTINGS_URL), "Not saved A"));
        assert!(shows(&b, "Not saved B"));
        assert!(!shows(&b, "Not saved B"), "reload shows nothing");
        assert!(!shows(&a, "Not saved B"));
        assert!(!shows(&a, "Not saved A"), "consumed by the render above");
        // Unrendered notices are bounded; the oldest go first.
        let urls: Vec<Url> = (0..MAX_PENDING_NOTICES + 1)
            .map(|i| pages.notice_url(format!("n{i}")))
            .collect();
        assert!(!shows(&urls[0], "n0"));
        assert!(shows(
            &urls[MAX_PENDING_NOTICES],
            &format!("n{MAX_PENDING_NOTICES}")
        ));
    }
}
