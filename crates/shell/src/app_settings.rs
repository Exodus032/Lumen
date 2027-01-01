//! `App` glue for settings (PLAN.md §10.4–10.5): applying a [`Settings`]
//! value live, the privileged `about:settings?…` bridge, the startup tabs
//! and the state saved at exit (the session for "Continue where you left
//! off"). A child module of `app`, so it sees `App`'s fields; `app.rs` only
//! calls the hooks below.
//!
//! Security model of the bridge: a settings change is an `OpenUrl` to
//! `about:settings?…` (GET form or link) and is applied only when the
//! emitting engine (`tab`, `epoch`) shows one of the shell's own documents
//! (`TabManager::is_internal`, decided at commit). The same URLs from any
//! other document, and every POST to an internal page, are dropped here.
//!
//! Owner: P4-Settings.

use std::sync::Arc;
use std::time::Instant;

use lumen_common::Url;
use lumen_common::msg::{Disposition, EngineEvent, TabId, TabSpawner};
use lumen_common::net::Initiator;

use super::{App, UserEvent, automation_enabled};
use crate::downloads::Downloads;
use crate::history::GlobalHistory;
use crate::internal::{MemoryRow, SETTINGS_URL};
use crate::settings::{ClearData, Request, Settings, is_stale_form};
use crate::tabs::{Tab, TabManager};
use crate::{passwords_csv, sys};

/// Shown on a settings page whose form was rejected as outdated.
const STALE_NOTICE: &str = "Not saved: the settings were changed in another tab. \
                            This page now shows the current values.";

/// What the bridge does with one `OpenUrl`.
#[derive(Debug, PartialEq)]
enum Bridge {
    /// Not a privileged URL (or an import from an internal page, which
    /// `app.rs` runs): handle it normally.
    Pass,
    /// Consumed without effect.
    Drop,
    /// Consumed: a section form from an outdated settings page; show the
    /// current values instead of writing the old ones back.
    Stale,
    /// Consumed: apply this request.
    Apply(Box<Request>),
}

/// The bridge decision for an `OpenUrl` to `url` (`post`: it carries a
/// body) from a document that is `internal` or not; `revision` is the
/// settings revision current pages are rendered from.
fn bridge(url: &Url, post: bool, internal: bool, current: &Settings, revision: u64) -> Bridge {
    let page = match (url.scheme(), url.path()) {
        ("about", page @ ("settings" | "import")) => page,
        _ => return Bridge::Pass,
    };
    if post {
        // Internal pages only submit with GET; a POST comes from elsewhere.
        return Bridge::Drop;
    }
    if page == "import" {
        return if internal || url.query().is_none() {
            Bridge::Pass
        } else {
            Bridge::Drop
        };
    }
    match Request::parse(url, current) {
        // The bare page: an ordinary navigation (renders only).
        None => Bridge::Pass,
        Some(_) if !internal => Bridge::Drop,
        Some(_) if is_stale_form(url, revision) => Bridge::Stale,
        Some(request) => Bridge::Apply(Box::new(request)),
    }
}

/// `about:settings`, with or without query or fragment.
pub(super) fn is_settings_page(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "settings"
}

/// Show current settings: the `submitter` (engine `epoch`) loads `url`
/// (`about:settings`, or the one-shot notice URL of `Pages::notice_url`)
/// in place of its entry (no history growth, back at the top where notices
/// are); with `others`, every other live tab showing settings reloads,
/// keeping its scroll offset (discarded ones render fresh when shown).
/// Returns whether the window needs a redraw.
fn rerender_settings(
    tabs: &mut TabManager,
    submitter: TabId,
    epoch: u64,
    url: Url,
    others: bool,
) -> bool {
    let mut redraw = false;
    if others {
        redraw |=
            tabs.reload_where(|t| t.id() != submitter && t.is_live() && is_settings_page(t.url()));
    }
    let replace = EngineEvent::OpenUrl {
        url,
        disposition: Disposition::CurrentTabReplace,
        post: None,
        initiator: Initiator::Browser,
    };
    redraw | tabs.handle_event(submitter, epoch, replace, Instant::now())
}

/// The About section's table: one row per tab with the memory report of
/// its current document (`Tab::memory` is cleared when a tab commits a new
/// document and only accepts reports of its current engine).
fn memory_rows(tabs: &[Tab]) -> Vec<MemoryRow> {
    tabs.iter()
        .map(|t| MemoryRow {
            title: t.display_title().to_owned(),
            url: t.url().to_string(),
            live: t.is_live(),
            memory: t.memory().copied(),
        })
        .collect()
}

/// "Clear browsing data" on one profile's stores: global history (and the
/// `:visited` set), the cookie jar and its file, what is known of servers
/// (HTTPS only, HTTP/3), site storage (local storage, IndexedDB, Cache
/// Storage) and service workers, the HTTP memory cache and compiled scripts, the finished downloads (files stay).
pub(super) fn clear_browsing_data(
    what: ClearData,
    history: &mut GlobalHistory,
    fetcher: &lumen_net::NetFetcher,
    (script, engines): (Option<&lumen_script::ScriptEngine>, Option<&dyn TabSpawner>),
    downloads: &mut Downloads,
    incognito: bool,
) {
    let from = what.since();
    if what.cookies {
        if from == 0 {
            fetcher.clear_cookies();
        } else {
            fetcher.clear_cookies_since(from);
        }
        // (Whatever a site stored lately, it was open for that.)
        let origins = (from != 0).then(|| {
            let visited = history.entries().iter().filter(|e| e.last_visit >= from);
            let origins = visited.filter_map(|e| Url::parse(&e.url).ok());
            (origins.map(|u| u.origin().ascii_serialization())).collect()
        });
        // Sites with processes of their own forget first: they would write
        // it down again.
        if let Some(engines) = engines {
            engines.clear_storage(origins.as_ref());
        }
        match (script, &origins) {
            (Some(script), None) => script.clear_site_data(),
            (Some(script), Some(origins)) => script.clear_site_data_of(origins),
            (None, _) => {}
        }
    }
    if what.history {
        if from == 0 {
            history.clear();
        } else {
            history.remove_since(from);
        }
    }
    if what.cache {
        fetcher.clear_cache();
        if let Some(script) = script.filter(|_| !incognito) {
            script.clear_code_cache();
        }
    }
    if what.downloads {
        downloads.clear_finished(incognito, from);
    }
    if what.sites
        && let Some(script) = script
    {
        script.permissions().clear_all();
    }
}

fn counted(n: usize, what: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {what}{s}")
}

/// Save the passwords in the CSV file at `path`; what to tell the user.
fn import_passwords(
    store: &crate::autofill::PasswordStore,
    path: &std::path::Path,
) -> Result<String, String> {
    let problem = |e: &dyn std::fmt::Display| format!("Nothing imported: {e}.");
    let size = std::fs::metadata(path).map_err(|e| problem(&e))?.len();
    if size > passwords_csv::MAX_FILE {
        return Err(problem(&"the file is too large"));
    }
    let text = std::fs::read(path).map_err(|e| problem(&e))?;
    let (entries, skipped) = passwords_csv::read(&String::from_utf8_lossy(&text))
        .map_err(|e| format!("Nothing imported. {e}."))?;
    store.save_all(&entries, crate::autofill::now_secs());
    let mut said = format!("Imported {}.", counted(entries.len(), "password"));
    if skipped > 0 {
        said += &format!(
            " {} without a web address or password left out.",
            counted(skipped, "line")
        );
    }
    said += " Delete the file now: anyone who opens it can read the passwords.";
    Ok(said)
}

/// Text shown on the settings page after "Clear browsing data".
fn cleared_notice(what: ClearData) -> String {
    let mut parts = Vec::new();
    if what.history {
        parts.push("browsing history");
    }
    if what.cookies {
        parts.push("cookies and site data");
    }
    if what.cache {
        parts.push("cached files");
    }
    if what.downloads {
        parts.push("download history");
    }
    if what.sites {
        parts.push("site settings");
    }
    if what.passwords {
        parts.push("passwords");
    }
    if what.autofill {
        parts.push("autofill form data and addresses");
    }
    match parts.as_slice() {
        [] => "Nothing selected to clear.".to_owned(),
        [one] => format!("Cleared {one}."),
        [init @ .., last] => format!("Cleared {} and {last}.", init.join(", ")),
    }
}

impl App {
    /// Make `new` the current settings and apply every option live (§10.4
    /// table): engine prefs (next navigation / request), discard policy
    /// (next tick), zoom, search engine, theme, bookmarks bar; the settings
    /// page shows them.
    pub(super) fn apply_settings(&mut self, new: Settings) {
        let mut prefs = new.engine_prefs();
        // No script engine (`--disable-javascript`): JavaScript stays off.
        prefs.javascript &= self.js_enabled;
        prefs.dark = self.prefs.get().dark;
        prefs.dark_pages = new.dark_pages.on(prefs.dark);
        let turned = prefs.dark_pages != self.prefs.get().dark_pages;
        self.prefs.set(prefs);
        self.tabs.spawner().prefs_changed();
        if new.check_spelling != self.settings.check_spelling
            || new.spelling_languages != self.settings.spelling_languages
        {
            super::app_windows::set_spelling(&new);
        }
        lumen_media::accel::enable(new.hardware_video);
        let (live, timeout) = new.discard_policy();
        self.tabs.set_discard_policy(live, timeout);
        self.omnibox.set_search_template(new.search_template());
        let theme_changed = new.theme != self.settings.theme;
        let bar_changed = new.show_bookmarks_bar != self.settings.show_bookmarks_bar;
        self.pages.set_settings(new.clone());
        self.settings = new;
        // The default zoom applies to hosts without their own level.
        self.sync_zoom();
        if theme_changed || turned {
            self.apply_theme();
        }
        if bar_changed || self.settings.show_bookmarks_bar {
            self.refresh_bar_items();
            self.viewport_dirty = true;
        }
        self.request_redraw();
    }

    /// Reload the bookmarks-bar items (setting toggled, bookmarks imported).
    pub(super) fn refresh_bar_items(&mut self) {
        let items = if self.settings.show_bookmarks_bar {
            self.pages.bar_items()
        } else {
            Vec::new()
        };
        if items != self.bar_items {
            self.bar_items = items;
            self.viewport_dirty = true;
            self.request_redraw();
        }
    }

    /// An `OpenUrl` to `url` from `tab` (engine `epoch`; `post`: it has a
    /// body). Applies settings requests from internal pages, re-rendering
    /// every settings page; an outdated section form only re-renders its
    /// page. A notice (outdated form, cleared data) is shown only by the
    /// submitting tab's next render. Drops privileged URLs from anything
    /// else. `true` = consumed.
    pub(super) fn settings_request(
        &mut self,
        tab: TabId,
        epoch: u64,
        url: &Url,
        post: bool,
    ) -> bool {
        let internal = self.tabs.is_internal(tab, epoch);
        let revision = self.pages.settings_revision();
        let redraw = match bridge(url, post, internal, &self.settings, revision) {
            Bridge::Pass => return false,
            Bridge::Drop => return true,
            Bridge::Stale => {
                let url = self.pages.notice_url(STALE_NOTICE.to_owned());
                rerender_settings(&mut self.tabs, tab, epoch, url, false)
            }
            Bridge::Apply(request) => {
                if let Request::PasswordsFile { export } = *request {
                    self.ask_passwords_file(tab, epoch, export);
                    return true;
                }
                // (Its news is in its section.)
                let place = match *request {
                    Request::AdsUpdate => "#ads",
                    _ => "",
                };
                let url = match self.apply_request(*request) {
                    Some(notice) => self.pages.notice_url(notice),
                    None => Url::parse(&format!("{SETTINGS_URL}{place}")).expect("static URL"),
                };
                rerender_settings(&mut self.tabs, tab, epoch, url, true)
            }
        };
        if redraw {
            self.request_redraw();
        }
        true
    }

    /// Apply `request`; returns the notice for the submitting page.
    fn apply_request(&mut self, request: Request) -> Option<String> {
        match request {
            Request::Update(new) => {
                if new != self.settings {
                    if let Some(path) = Settings::default_path()
                        && let Err(e) = new.save(&path)
                    {
                        eprintln!("lumen: settings: {e}");
                    }
                    self.apply_settings(new);
                }
                None
            }
            Request::Clear(what) => {
                let engines = self.tabs.spawner();
                clear_browsing_data(
                    what,
                    &mut self.tabs.history_mut(),
                    &self.fetcher,
                    (self.script.as_deref(), Some(&*engines)),
                    &mut self.downloads.borrow_mut(),
                    self.incognito,
                );
                if what.history {
                    self.forget_sessions(what.since());
                    self.sweep_icons();
                }
                if what.cookies {
                    self.sessions_cleared = true;
                }
                if what.sites {
                    self.switches_changed = true;
                    self.zoom_map.borrow_mut().clear();
                }
                if what.downloads {
                    self.update_downloads_page();
                }
                if what.passwords {
                    self.autofill_stores.passwords.clear();
                }
                if what.autofill {
                    self.autofill_stores.entries.clear();
                    self.autofill_stores.addresses.clear();
                }
                Some(cleared_notice(what))
            }
            Request::AdsUpdate => {
                if let Some(blocker) = self.fetcher.blocker() {
                    blocker.update();
                }
                None
            }
            Request::Refresh => {
                self.update_memory_view();
                self.tabs.request_memory();
                None
            }
            Request::Site { origin, settings } => {
                if let Some(store) = self.pages.permissions() {
                    for (name, setting) in settings {
                        if store.setting(&origin, name) != setting {
                            store.set(&origin, name, setting);
                        }
                    }
                }
                self.switches_changed = true;
                None
            }
            Request::SiteReset(origin) => {
                if let Some(store) = self.pages.permissions() {
                    store.reset_origin(&origin);
                }
                self.switches_changed = true;
                Some(format!("Reset the permissions of {origin}."))
            }
            Request::PasswordRemove { origin, username } => {
                self.autofill_stores.passwords.remove(&origin, &username);
                Some(format!("Removed the saved password for {origin}."))
            }
            Request::AddressRemove(id) => {
                self.autofill_stores.addresses.remove(&id);
                Some("Removed the saved address.".to_owned())
            }
            Request::AddressSave { id, address } => {
                if let Some(problem) = crate::addresses::problem(&address) {
                    return Some(format!("Address not saved. {problem}."));
                }
                let store = &self.autofill_stores.addresses;
                let replaced = store.find(&id);
                store.save(address, replaced.as_ref(), crate::autofill::now_secs());
                Some("Saved the address.".to_owned())
            }
            Request::AddressNeverRemove(origin) => {
                self.autofill_stores.addresses.remove_never(&origin);
                None
            }
            Request::NeverRemove(origin) => {
                self.autofill_stores.passwords.remove_never(&origin);
                None
            }
            // (Goes on when a file is chosen.)
            Request::PasswordsFile { .. } | Request::Invalid => None,
        }
    }

    /// Ask on a helper thread for the file the passwords go to or come from.
    fn ask_passwords_file(&mut self, tab: TabId, epoch: u64, export: bool) {
        if automation_enabled() {
            eprintln!("lumen-passwords-file: export {export}");
            self.passwords_asked = Some((tab, epoch, export));
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let (id, proxy) = (self.window_id(), Arc::clone(&self.proxy));
        let spawned = std::thread::Builder::new()
            .name("lumen-passwords-file".into())
            .spawn(move || {
                let path = if export {
                    let filter = ("Comma-separated values", "*.csv");
                    sys::pick_save_path(owner, None, "Lumen passwords.csv", filter)
                } else {
                    let filter = ("Comma-separated values".to_owned(), "*.csv".to_owned());
                    let picked = sys::pick_files(owner, false, false, Some(filter));
                    picked.into_iter().next()
                };
                if let Some(path) = path
                    && let Ok(p) = proxy.lock()
                {
                    let _ = p.send_event(UserEvent::PasswordsFile(id, (tab, epoch, export), path));
                }
            });
        if let Err(e) = spawned {
            eprintln!("lumen: passwords: {e}");
        }
    }

    /// The file is chosen: write or read it, and say so on the settings page.
    pub(super) fn passwords_file(
        &mut self,
        (tab, epoch, export): (TabId, u64, bool),
        path: &std::path::Path,
    ) {
        let store = &self.autofill_stores.passwords;
        let done = if export {
            let all = store.all();
            let rows = all.iter().map(|c| (&*c.origin, &*c.username, &*c.password));
            std::fs::write(path, passwords_csv::write(rows))
                .map(|()| format!("Exported {}.", counted(all.len(), "password")))
                .map_err(|e| format!("Nothing exported: {e}."))
        } else {
            import_passwords(store, path)
        };
        let notice = done.unwrap_or_else(|problem| problem);
        let url = self.pages.notice_url(notice);
        if rerender_settings(&mut self.tabs, tab, epoch, url, true) {
            self.request_redraw();
        }
    }

    /// Every engine event, before the shell handles it: opening the
    /// settings page asks every engine for a memory report. Returns
    /// whether the About table must be rebuilt once the event is handled
    /// (`update_memory_view`): reports, new documents, titles, exits.
    pub(super) fn settings_engine_event(&mut self, event: &EngineEvent) -> bool {
        match event {
            EngineEvent::NavigationCommitted { url } => {
                if is_settings_page(url) {
                    self.tabs.request_memory();
                }
                true
            }
            EngineEvent::Memory(_) | EngineEvent::TitleChanged(_) | EngineEvent::Exited => true,
            _ => false,
        }
    }

    /// An attempt to fetch the filter lists ended: the settings say how.
    pub(super) fn filter_lists_changed(&mut self) {
        let shown = |t: &Tab| t.is_live() && is_settings_page(t.url());
        if self.tabs.reload_where(shown) {
            self.request_redraw();
        }
    }

    /// Hand the per-tab memory table to the settings page (shown on its
    /// next render).
    pub(super) fn update_memory_view(&mut self) {
        self.pages.set_memory(memory_rows(self.tabs.tabs()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};

    use lumen_common::Size;
    use lumen_common::msg::{EngineCommand, EventSink, TabSpawner};

    use super::*;
    use crate::clipboard::Clipboard;
    use crate::history::GlobalHistory;
    use crate::tabs::{Deliver, OpenMode, TabManager};
    use crate::theme::ThemeId;
    use lumen_common::msg::TabMemory;
    use lumen_common::net::Client;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    /// Engines that commit every navigation at once; with `pages`, they
    /// also render the document through it and report the settings
    /// page's notice as the title (empty: none).
    struct CommitSpawner {
        pages: Option<Arc<crate::internal::Pages>>,
    }

    impl TabSpawner for CommitSpawner {
        fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand> {
            use lumen_common::net::{Destination, Fetcher as _, Request as NetRequest};
            let (tx, rx) = mpsc::channel::<EngineCommand>();
            let pages = self.pages.clone();
            std::thread::spawn(move || {
                for cmd in rx {
                    match cmd {
                        EngineCommand::Navigate { url, .. } => {
                            sink.send(tab, EngineEvent::LoadStarted { url: url.clone() });
                            let rendered = pages.as_ref().map(|p| {
                                let request =
                                    NetRequest::from_browser(url.clone(), Destination::Document);
                                note(&String::from_utf8_lossy(&p.fetch(&request).unwrap().body))
                            });
                            sink.send(tab, EngineEvent::NavigationCommitted { url });
                            if let Some(note) = rendered {
                                sink.send(tab, EngineEvent::TitleChanged(note));
                            }
                            sink.send(tab, EngineEvent::LoadFinished);
                        }
                        EngineCommand::Shutdown => break,
                        _ => {}
                    }
                }
            });
            tx
        }
    }

    /// The text of the first notice paragraph of a settings page.
    fn note(html: &str) -> String {
        html.split_once("<p class=\"note\">")
            .and_then(|(_, rest)| rest.split_once("</p>"))
            .map_or_else(String::new, |(note, _)| note.to_owned())
    }

    struct NoClipboard;

    impl Clipboard for NoClipboard {
        fn copy(&self, _: &str) {}

        fn paste(&self) -> Option<String> {
            None
        }
    }

    type Events = Arc<Mutex<Receiver<(TabId, u64, EngineEvent)>>>;

    fn manager() -> (TabManager, Events) {
        manager_with(None)
    }

    fn manager_with(pages: Option<Arc<crate::internal::Pages>>) -> (TabManager, Events) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let deliver: Deliver = Arc::new(move |tab, epoch, ev| {
            let _ = tx.lock().unwrap().send((tab, epoch, ev));
        });
        let mgr = TabManager::new(
            Arc::new(CommitSpawner { pages }),
            deliver,
            std::rc::Rc::new(std::cell::RefCell::new(GlobalHistory::in_memory())),
            Arc::new(NoClipboard),
            Size::new(800.0, 600.0),
            1.0,
        );
        (mgr, Arc::new(Mutex::new(rx)))
    }

    /// Feed engine events to the manager until `LoadFinished` of `tab`;
    /// returns the epoch they came with.
    fn settle(mgr: &mut TabManager, rx: &Events, tab: TabId) -> u64 {
        let rx = rx.lock().unwrap();
        loop {
            let (t, epoch, ev) = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("engine event");
            let done = t == tab && ev == EngineEvent::LoadFinished;
            mgr.handle_event(t, epoch, ev, Instant::now());
            if done {
                return epoch;
            }
        }
    }

    #[test]
    fn bridge_applies_only_from_internal_documents() {
        let (mut mgr, rx) = manager();
        let now = Instant::now();
        mgr.open_tab(u(SETTINGS_URL), OpenMode::Foreground, None, now);
        let settings_tab = mgr.tabs()[0].id();
        let settings_epoch = settle(&mut mgr, &rx, settings_tab);
        mgr.open_tab(u("https://web.test/"), OpenMode::Foreground, None, now);
        let web_tab = mgr.tabs()[1].id();
        let web_epoch = settle(&mut mgr, &rx, web_tab);

        let current = Settings::default();
        let dark = u("about:settings?theme=dark");
        let form = u("about:settings?section=javascript&rev=1");
        let b = |url: &Url, post: bool, internal: bool| bridge(url, post, internal, &current, 1);

        // From the settings page: applied.
        let internal = mgr.is_internal(settings_tab, settings_epoch);
        assert!(internal);
        match b(&dark, false, internal) {
            Bridge::Apply(r) => {
                assert!(matches!(*r, Request::Update(s) if s.theme == ThemeId::Dark));
            }
            other => panic!("{other:?}"),
        }
        match b(&form, false, internal) {
            Bridge::Apply(r) => assert!(matches!(*r, Request::Update(s) if !s.javascript)),
            other => panic!("{other:?}"),
        }

        // From a web page (link, script or GET form): dropped.
        let internal = mgr.is_internal(web_tab, web_epoch);
        assert!(!internal);
        assert_eq!(b(&dark, false, internal), Bridge::Drop);
        assert_eq!(b(&form, false, internal), Bridge::Drop);
        assert_eq!(
            b(
                &u("about:settings?action=clear&what=history"),
                false,
                internal
            ),
            Bridge::Drop
        );
        assert_eq!(
            b(&u("about:import?from=chrome"), false, internal),
            Bridge::Drop
        );
        // A web form POSTing to the settings URL: dropped (also from
        // internal pages, which never POST).
        assert_eq!(b(&u(SETTINGS_URL), true, false), Bridge::Drop);
        assert_eq!(b(&form, true, true), Bridge::Drop);
        // Plain navigations stay navigations.
        assert_eq!(b(&u(SETTINGS_URL), false, false), Bridge::Pass);
        assert_eq!(
            b(&u("https://a.test/?theme=dark"), false, true),
            Bridge::Pass
        );
        assert_eq!(
            b(&u("about:import?from=chrome"), false, true),
            Bridge::Pass,
            "imports from internal pages run in app.rs"
        );

        // A stale epoch (an earlier engine of the settings tab) is not
        // internal.
        assert!(!mgr.is_internal(settings_tab, settings_epoch + 1000));
        assert!(!mgr.is_internal(settings_tab, 0));

        // Navigating the settings tab to a web page ends its privilege.
        mgr.activate(0, now);
        mgr.navigate(u("https://web.test/next"));
        let epoch = settle(&mut mgr, &rx, settings_tab);
        assert!(!mgr.is_internal(settings_tab, epoch));
        assert!(!mgr.is_internal(settings_tab, settings_epoch));
        mgr.shutdown_all();
    }

    /// Feed engine events to the manager until none arrives for a while;
    /// returns the tabs that started a load.
    fn drain(mgr: &mut TabManager, rx: &Events) -> Vec<TabId> {
        let rx = rx.lock().unwrap();
        let (mut started, mut finished) = (Vec::new(), 0);
        loop {
            // (What has started gets the time it needs on a busy computer.)
            let wait = if started.len() > finished {
                10_000
            } else {
                300
            };
            let Ok((t, epoch, ev)) = rx.recv_timeout(std::time::Duration::from_millis(wait)) else {
                break;
            };
            match ev {
                EngineEvent::LoadStarted { .. } => started.push(t),
                EngineEvent::LoadFinished => finished += 1,
                _ => {}
            }
            mgr.handle_event(t, epoch, ev, Instant::now());
        }
        started.sort();
        started
    }

    #[test]
    fn stale_forms_are_rejected_and_rerendered() {
        // Two settings tabs rendered at revision 1; tab A saves (revision
        // 2). Tab B's form still says 1: rejected, not applied.
        let current = Settings::default();
        let from_b = u("about:settings?section=privacy&rev=1&do_not_track=on");
        assert_eq!(bridge(&from_b, false, true, &current, 2), Bridge::Stale);
        assert!(matches!(
            bridge(&from_b, false, true, &current, 1),
            Bridge::Apply(r) if matches!(*r, Request::Update(_))
        ));
        // Still dropped, not re-rendered, from web pages.
        assert_eq!(bridge(&from_b, false, false, &current, 2), Bridge::Drop);

        let (mut mgr, rx) = manager();
        let now = Instant::now();
        mgr.open_tab(u(SETTINGS_URL), OpenMode::Foreground, None, now);
        let a = mgr.tabs()[0].id();
        let epoch_a = settle(&mut mgr, &rx, a);
        mgr.open_tab(u("about:settings#privacy"), OpenMode::Foreground, None, now);
        let b = mgr.tabs()[1].id();
        let epoch_b = settle(&mut mgr, &rx, b);
        mgr.open_tab(u("https://web.test/"), OpenMode::Foreground, None, now);
        let web = mgr.tabs()[2].id();
        settle(&mut mgr, &rx, web);

        // A stale submission re-renders only its own tab, in place.
        let entries = mgr.tabs()[1].session().entries().len();
        let notice = Url::parse("about:settings?notice=7").unwrap();
        rerender_settings(&mut mgr, b, epoch_b, notice.clone(), false);
        assert_eq!(drain(&mut mgr, &rx), [b]);
        assert_eq!(mgr.tabs()[1].url(), &notice);
        assert_eq!(
            mgr.tabs()[1].session().entries().len(),
            entries,
            "no history growth"
        );

        // An applied change re-renders every settings tab, not web tabs.
        rerender_settings(&mut mgr, a, epoch_a, u(SETTINGS_URL), true);
        assert_eq!(drain(&mut mgr, &rx), [a, b]);
        mgr.shutdown_all();
    }

    #[test]
    fn stale_notice_shows_only_in_the_rejected_tab_once() {
        let pages = Arc::new(crate::internal::Pages::new(
            Arc::new(lumen_common::fakes::MapFetcher::new()),
            crate::internal::Bookmarks::default(),
        ));
        let (mut mgr, rx) = manager_with(Some(pages.clone()));
        let now = Instant::now();
        mgr.open_tab(u(SETTINGS_URL), OpenMode::Foreground, None, now);
        let a = mgr.tabs()[0].id();
        let epoch_a = settle(&mut mgr, &rx, a);
        mgr.open_tab(u(SETTINGS_URL), OpenMode::Foreground, None, now);
        let b = mgr.tabs()[1].id();
        let epoch_b = settle(&mut mgr, &rx, b);
        // Each tab's title is the notice its last render showed.
        let notes = |mgr: &TabManager| -> Vec<String> {
            mgr.tabs().iter().map(|t| t.title().to_owned()).collect()
        };
        assert_eq!(notes(&mgr), ["", ""]);

        // B's form was stale: only B's next render says so.
        let url = pages.notice_url(STALE_NOTICE.to_owned());
        rerender_settings(&mut mgr, b, epoch_b, url, false);
        assert_eq!(drain(&mut mgr, &rx), [b]);
        assert_eq!(notes(&mgr), ["", STALE_NOTICE]);

        // A then saves: every settings page re-renders, none with the notice.
        rerender_settings(&mut mgr, a, epoch_a, u(SETTINGS_URL), true);
        assert_eq!(drain(&mut mgr, &rx), [a, b]);
        assert_eq!(notes(&mgr), ["", ""]);
        mgr.shutdown_all();
    }

    #[test]
    fn memory_rows_follow_the_current_document() {
        let (mut mgr, rx) = manager();
        let now = Instant::now();
        mgr.open_tab(u("https://one.test/"), OpenMode::Foreground, None, now);
        let tab = mgr.tabs()[0].id();
        let epoch = settle(&mut mgr, &rx, tab);
        let report = TabMemory {
            dom: 5 << 20,
            ..TabMemory::default()
        };
        mgr.handle_event(tab, epoch, EngineEvent::Memory(report), now);
        let rows = memory_rows(mgr.tabs());
        assert_eq!(rows[0].memory, Some(report));
        assert_eq!(rows[0].url, "https://one.test/");

        // The tab navigates: its old document's report is not shown.
        mgr.navigate(u("https://two.test/"));
        settle(&mut mgr, &rx, tab);
        let rows = memory_rows(mgr.tabs());
        assert_eq!(rows[0].memory, None);
        assert_eq!(rows[0].url, "https://two.test/");
        assert!(rows[0].live);

        // Reports of an earlier engine are ignored too.
        mgr.handle_event(tab, epoch + 1000, EngineEvent::Memory(report), now);
        assert_eq!(memory_rows(mgr.tabs())[0].memory, None);
        mgr.handle_event(tab, epoch, EngineEvent::Memory(report), now);
        assert_eq!(memory_rows(mgr.tabs())[0].memory, Some(report));
        mgr.shutdown_all();
    }

    #[test]
    fn clearing_browsing_data_empties_history_cookies_and_downloads() {
        use crate::downloads::DownloadEvent;
        use lumen_common::net::Fetcher as _;

        let dir = std::env::temp_dir().join(format!("lumen-clear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cookie_file = dir.join("cookies.tsv");
        let fetcher = lumen_net::NetFetcher::with_cookie_file(cookie_file.clone());
        let site = u("https://shop.test/");
        fetcher.set_document_cookie(&Client::top(site.clone()), "cart=3; Max-Age=3600");
        fetcher.save_cookies();
        assert_eq!(
            fetcher.document_cookies(&Client::top(site.clone())),
            "cart=3"
        );
        let mut history = GlobalHistory::in_memory();
        history.add_visit(&site, "Shop");
        let mut downloads = Downloads::default();
        let req = lumen_common::msg::DownloadRequest {
            url: u("https://shop.test/a.zip"),
            filename: "a.zip".into(),
            mime: None,
            body: None,
            stream: None,
            client: None,
            gesture: true,
        };
        let job = downloads.start(&req, &dir);
        downloads.update(&DownloadEvent::Complete {
            id: job.id,
            bytes: 1,
        });

        // Unchecked items stay.
        let only_cache = ClearData {
            cache: true,
            ..ClearData::default()
        };
        clear_browsing_data(
            only_cache,
            &mut history,
            &fetcher,
            (None, None),
            &mut downloads,
            false,
        );
        assert_eq!(
            fetcher.document_cookies(&Client::top(site.clone())),
            "cart=3"
        );
        assert_eq!(history.entries().len(), 1);
        assert_eq!(downloads.items().len(), 1);

        let all = ClearData {
            history: true,
            cookies: true,
            cache: true,
            downloads: true,
            sites: true,
            ..ClearData::default()
        };
        clear_browsing_data(
            all,
            &mut history,
            &fetcher,
            (None, None),
            &mut downloads,
            false,
        );
        assert_eq!(fetcher.document_cookies(&Client::top(site.clone())), "");
        assert!(history.entries().is_empty());
        assert!(history.visited().is_empty(), ":visited reset too");
        assert!(downloads.items().is_empty());
        let saved = std::fs::read_to_string(&cookie_file).unwrap_or_default();
        assert!(!saved.contains("cart"), "cookie file rewritten: {saved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_notice_text() {
        assert_eq!(
            cleared_notice(ClearData::default()),
            "Nothing selected to clear."
        );
        assert_eq!(
            cleared_notice(ClearData {
                history: true,
                ..ClearData::default()
            }),
            "Cleared browsing history."
        );
        assert_eq!(
            cleared_notice(ClearData {
                history: true,
                cookies: true,
                cache: true,
                downloads: true,
                sites: true,
                passwords: true,
                autofill: true,
                hours: 0,
            }),
            "Cleared browsing history, cookies and site data, cached files, download history, \
             site settings, passwords and autofill form data and addresses."
        );
    }
}
