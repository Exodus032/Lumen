//! Site permissions (Chrome's content settings for powerful features):
//! the per-origin decisions behind `navigator.permissions`,
//! `Notification.permission`, geolocation, camera/microphone and
//! `navigator.clipboard.read*`, the prompt the shell shows for an undecided
//! request, and the platform services those features use once granted.
//!
//! One [`PermissionStore`] per profile, shared by the shell (prompt answers,
//! `about:settings` "Site settings", "Clear browsing data") and the script
//! engine (synchronous state reads, change events for every document of the
//! origin). A normal profile persists its decisions in
//! `%APPDATA%/Lumen/permissions.tsv`; an incognito store
//! ([`PermissionStore::incognito`]) keeps them in memory and inherits the
//! normal profile's blocks, never its grants (Chrome).
//!
//! Chrome's prompt bookkeeping is kept too: closing a prompt (✕, Escape)
//! counts as a dismissal and three dismissals embargo the permission for
//! seven days (`PermissionDecisionAutoBlocker`); a prompt that goes away
//! unanswered (navigation, tab closed) counts as ignored and four ignores
//! embargo it as well. An embargoed permission reads `denied` and requests
//! resolve without a prompt. "Allow this time" grants until no page of the
//! origin is open any more ([`PermissionStore::end_one_time`]).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use url::Url;

use crate::tracks::TrackSource;

/// A permission the store keeps decisions for (Permissions API names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PermissionName {
    Geolocation,
    Notifications,
    Camera,
    Microphone,
    ClipboardRead,
    /// Never prompted: `navigator.storage.persist()` is granted by Chrome's
    /// heuristic (here: the origin may show notifications).
    PersistentStorage,
    /// Switches of the browser's own, which no page can ask for or read
    /// ([`PermissionStore::switched`]): Lumen keeps adverts out,
    Ads,
    /// answers cookie windows,
    CookieWindows,
    /// and darkens pages.
    DarkPages,
}

impl PermissionName {
    /// Every permission, in `about:settings` column order.
    pub const ALL: [PermissionName; 9] = [
        PermissionName::Geolocation,
        PermissionName::Notifications,
        PermissionName::Camera,
        PermissionName::Microphone,
        PermissionName::ClipboardRead,
        PermissionName::PersistentStorage,
        PermissionName::Ads,
        PermissionName::CookieWindows,
        PermissionName::DarkPages,
    ];

    /// The switches the settings and the page information show.
    pub const SWITCHES: &[PermissionName] = &[
        PermissionName::Ads,
        PermissionName::CookieWindows,
        PermissionName::DarkPages,
    ];

    /// What Lumen does by itself on a site, not what the site may do.
    pub fn is_switch(self) -> bool {
        matches!(
            self,
            PermissionName::Ads | PermissionName::CookieWindows | PermissionName::DarkPages
        )
    }

    /// The Permissions API name (`geolocation`, `clipboard-read`, …).
    pub fn parse(name: &str) -> Option<PermissionName> {
        Some(match name {
            "geolocation" => PermissionName::Geolocation,
            "notifications" => PermissionName::Notifications,
            "camera" => PermissionName::Camera,
            "microphone" => PermissionName::Microphone,
            "clipboard-read" => PermissionName::ClipboardRead,
            "persistent-storage" => PermissionName::PersistentStorage,
            "ads" => PermissionName::Ads,
            "cookie-windows" => PermissionName::CookieWindows,
            "dark-pages" => PermissionName::DarkPages,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PermissionName::Geolocation => "geolocation",
            PermissionName::Notifications => "notifications",
            PermissionName::Camera => "camera",
            PermissionName::Microphone => "microphone",
            PermissionName::ClipboardRead => "clipboard-read",
            PermissionName::PersistentStorage => "persistent-storage",
            PermissionName::Ads => "ads",
            PermissionName::CookieWindows => "cookie-windows",
            PermissionName::DarkPages => "dark-pages",
        }
    }

    /// Chrome's prompt offers "Allow this time" (geolocation, camera,
    /// microphone) instead of a plain Allow/Block pair.
    pub fn one_time(self) -> bool {
        matches!(
            self,
            PermissionName::Geolocation | PermissionName::Camera | PermissionName::Microphone
        )
    }

    /// The prompt's line for this permission (Chrome's wording).
    pub fn prompt_text(self) -> &'static str {
        match self {
            PermissionName::Geolocation => "Know your location",
            PermissionName::Notifications => "Show notifications",
            PermissionName::Camera => "Use your camera",
            PermissionName::Microphone => "Use your microphone",
            PermissionName::ClipboardRead => "See text and images copied to the clipboard",
            PermissionName::PersistentStorage => "Store files on this device",
            // (Never asked for.)
            PermissionName::Ads | PermissionName::CookieWindows | PermissionName::DarkPages => {
                self.label()
            }
        }
    }

    /// The `about:settings` column title (Chrome's site settings names).
    pub fn label(self) -> &'static str {
        match self {
            PermissionName::Geolocation => "Location",
            PermissionName::Notifications => "Notifications",
            PermissionName::Camera => "Camera",
            PermissionName::Microphone => "Microphone",
            PermissionName::ClipboardRead => "Clipboard",
            PermissionName::PersistentStorage => "Storage",
            PermissionName::Ads => "Block ads and trackers",
            PermissionName::CookieWindows => "Reject cookie windows",
            PermissionName::DarkPages => "Dark pages",
        }
    }
}

/// A stored decision (Chrome's content setting values).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Setting {
    #[default]
    Ask,
    Allow,
    Block,
}

impl Setting {
    pub fn parse(s: &str) -> Option<Setting> {
        Some(match s {
            "ask" => Setting::Ask,
            "allow" => Setting::Allow,
            "block" => Setting::Block,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Setting::Ask => "ask",
            Setting::Allow => "allow",
            Setting::Block => "block",
        }
    }
}

/// The Permissions API state of a permission for an origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionState {
    Granted,
    Denied,
    Prompt,
}

impl PermissionState {
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionState::Granted => "granted",
            PermissionState::Denied => "denied",
            PermissionState::Prompt => "prompt",
        }
    }
}

/// How the user answered a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// "Allow" / "Allow while visiting the site".
    Allow,
    /// "Allow this time" (one-time grant).
    AllowOnce,
    /// "Block" / "Never allow".
    Block,
    /// ✕ or Escape: nothing stored, one more dismissal.
    Dismiss,
    /// The prompt went away unanswered (navigation, tab closed).
    Ignore,
}

/// An undecided request the shell shows a prompt for
/// ([`crate::msg::EngineEvent::PermissionPrompt`]). Answered through
/// [`PermissionStore::answer`] with the same `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionPrompt {
    /// Unique in the process ([`next_id`]).
    pub id: u64,
    /// The requesting origin (`https://example.com`).
    pub origin: String,
    /// One prompt may ask for several permissions (camera + microphone
    /// from one `getUserMedia`).
    pub names: Vec<PermissionName>,
    /// The request came during user activation.
    pub gesture: bool,
}

/// A page notification to show ([`NotificationAction::Show`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationRequest {
    /// Unique in the process ([`next_id`]); clicks and closes name it.
    pub id: u64,
    pub origin: String,
    pub title: String,
    pub body: String,
    /// Absolute icon URL, or empty.
    pub icon: String,
    /// `tag`: a new notification replaces a shown one with the same tag.
    pub tag: String,
    pub silent: bool,
    pub require_interaction: bool,
    /// Buttons: their name and title.
    pub actions: Vec<(String, String)>,
}

/// A notification change requested by a page
/// ([`crate::msg::EngineEvent::Notification`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationAction {
    Show(NotificationRequest),
    /// `notification.close()`.
    Close(u64),
}

/// What happened to a shown notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotificationEventKind {
    Click,
    Close,
}

/// A change every document of `origin` hears about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteEvent {
    /// The state of `names` may have changed (decision, reset, embargo,
    /// one-time grant ended). `dismissed`: the prompt of that request was
    /// dismissed or ignored (its promise settles, the state stays).
    Changed {
        origin: String,
        names: Vec<PermissionName>,
        dismissed: Option<u64>,
    },
    /// The user clicked or closed notification `id`.
    Notification {
        origin: String,
        id: u64,
        kind: NotificationEventKind,
        /// The button clicked (empty: the notification itself).
        action: String,
    },
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// The numbers of [`next_id`] begin at `first` in this process.
pub fn number_from(first: u64) {
    NEXT.store(first.max(1), Ordering::Relaxed);
}

/// A process-unique id for prompts and notifications.
pub fn next_id() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The store key of a document URL: its tuple origin, when the document is
/// a secure context (`https:`, or on this computer); `None`
/// for opaque origins and insecure documents, which Chrome never prompts
/// for (powerful features are denied there).
pub fn origin_key(url: &Url) -> Option<String> {
    let origin = url.origin();
    if !origin.is_tuple() {
        return None;
    }
    let secure = match url.scheme() {
        "https" => true,
        "http" => crate::net::on_this_computer(url),
        _ => false,
    };
    secure.then(|| origin.ascii_serialization())
}

/// Where the switches of the page at `url` are kept: its origin, secure or
/// not. `None`: not a page of the web.
pub fn switch_key(url: &Url) -> Option<String> {
    let web = matches!(url.scheme(), "http" | "https");
    web.then(|| url.origin().ascii_serialization())
}

/// How Chrome shows an origin in a prompt (`url_formatter`'s
/// `OMIT_CRYPTOGRAPHIC`): `https://` is dropped, other schemes stay.
pub fn display_origin(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

/// Chrome's embargo: three dismissals or four ignores block for 7 days.
const DISMISSALS_BEFORE_BLOCK: u8 = 3;
const IGNORES_BEFORE_BLOCK: u8 = 4;
const EMBARGO: Duration = Duration::from_secs(7 * 24 * 3600);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Entry {
    setting: Setting,
    dismissals: u8,
    ignores: u8,
    /// Unix seconds; 0 = none.
    embargo_until: u64,
}

impl Entry {
    fn is_default(&self) -> bool {
        *self == Entry::default()
    }
}

#[derive(Default)]
struct Inner {
    sites: BTreeMap<String, BTreeMap<PermissionName, Entry>>,
    once: HashSet<(String, PermissionName)>,
}

/// One row of `about:settings` "Site settings".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteRow {
    pub origin: String,
    /// Each permission with a stored or embargoed state: the setting and
    /// whether it is an automatic (embargo) block.
    pub permissions: Vec<(PermissionName, Setting, bool)>,
}

type Listener = Box<dyn Fn(&SiteEvent) + Send + Sync>;

/// A profile's permission decisions (see the module docs).
pub struct PermissionStore {
    inner: Mutex<Inner>,
    path: Option<PathBuf>,
    /// The normal profile behind an incognito store.
    parent: Option<Arc<PermissionStore>>,
    listeners: Mutex<Vec<Listener>>,
    /// Unix seconds for tests (0 = the real clock).
    now_override: AtomicU64,
    /// Another process decides, for an incognito profile or not.
    elsewhere: Option<(Arc<dyn Decisions>, bool)>,
}

/// Permission decisions made in another process.
pub trait Decisions: Send + Sync {
    fn state(&self, origin: &str, name: PermissionName) -> PermissionState;
    /// See [`PermissionStore::answer`].
    fn answer(&self, origin: &str, names: &[PermissionName], answer: Answer);
}

impl std::fmt::Debug for PermissionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionStore { .. }")
    }
}

impl Default for PermissionStore {
    fn default() -> PermissionStore {
        PermissionStore {
            inner: Mutex::default(),
            path: None,
            parent: None,
            listeners: Mutex::default(),
            now_override: AtomicU64::new(0),
            elsewhere: None,
        }
    }
}

const HEADER: &str = "# Lumen site permissions v1";

impl PermissionStore {
    /// A store that lives in memory (tests, no profile directory).
    pub fn in_memory() -> Arc<PermissionStore> {
        Arc::new(PermissionStore::default())
    }

    /// `%APPDATA%/Lumen/permissions.tsv`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("permissions.tsv"))
    }

    /// The decisions saved in `path` (missing or damaged lines are
    /// skipped); every change is written back there.
    pub fn load(path: PathBuf) -> Arc<PermissionStore> {
        let mut inner = Inner::default();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                let mut f = line.split('\t');
                let (Some(origin), Some(name), Some(setting)) = (f.next(), f.next(), f.next())
                else {
                    continue;
                };
                let (Some(name), Some(setting)) =
                    (PermissionName::parse(name), Setting::parse(setting))
                else {
                    continue;
                };
                let mut num = || f.next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                let entry = Entry {
                    setting,
                    dismissals: num().min(255) as u8,
                    ignores: num().min(255) as u8,
                    embargo_until: num(),
                };
                if !origin.is_empty() && !entry.is_default() {
                    inner
                        .sites
                        .entry(origin.to_owned())
                        .or_default()
                        .insert(name, entry);
                }
            }
        }
        Arc::new(PermissionStore {
            inner: Mutex::new(inner),
            path: Some(path),
            ..PermissionStore::default()
        })
    }

    /// An incognito store over `normal`: in memory, inheriting `normal`'s
    /// blocks (live) but not its grants.
    pub fn incognito(normal: &Arc<PermissionStore>) -> Arc<PermissionStore> {
        Arc::new(PermissionStore {
            parent: Some(Arc::clone(normal)),
            ..PermissionStore::default()
        })
    }

    /// Of a process that does not decide itself. What changes, it learns by
    /// [`Self::tell`].
    pub fn elsewhere(decisions: Arc<dyn Decisions>, incognito: bool) -> Arc<PermissionStore> {
        Arc::new(PermissionStore {
            elsewhere: Some((decisions, incognito)),
            ..PermissionStore::default()
        })
    }

    pub fn tell(&self, event: &SiteEvent) {
        self.notify(event);
    }

    /// An incognito profile's store (notification requests are denied
    /// there without a prompt, as in Chrome).
    pub fn is_incognito(&self) -> bool {
        self.parent.is_some() || self.elsewhere.as_ref().is_some_and(|(_, private)| *private)
    }

    /// Pin the clock (unix seconds) for embargo tests.
    pub fn set_now(&self, secs: u64) {
        self.now_override.store(secs, Ordering::Relaxed);
    }

    fn now(&self) -> u64 {
        match self.now_override.load(Ordering::Relaxed) {
            0 => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            t => t,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Call `f` for every later [`SiteEvent`] (on the thread making the
    /// change; it must not subscribe from inside).
    pub fn subscribe(&self, f: impl Fn(&SiteEvent) + Send + Sync + 'static) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(f));
    }

    fn notify(&self, event: &SiteEvent) {
        for f in self
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            f(event);
        }
    }

    fn changed(&self, origin: &str, names: Vec<PermissionName>, dismissed: Option<u64>) {
        self.notify(&SiteEvent::Changed {
            origin: origin.to_owned(),
            names,
            dismissed,
        });
    }

    /// The current state of `name` for `origin`.
    pub fn state(&self, origin: &str, name: PermissionName) -> PermissionState {
        if let Some((decisions, _)) = &self.elsewhere {
            return decisions.state(origin, name);
        }
        let now = self.now();
        {
            let inner = self.lock();
            if inner.once.contains(&(origin.to_owned(), name)) {
                return PermissionState::Granted;
            }
            if let Some(e) = inner.sites.get(origin).and_then(|s| s.get(&name)) {
                match e.setting {
                    Setting::Allow => return PermissionState::Granted,
                    Setting::Block => return PermissionState::Denied,
                    Setting::Ask if e.embargo_until > now => return PermissionState::Denied,
                    Setting::Ask => {}
                }
            }
        }
        match &self.parent {
            Some(p) if p.setting(origin, name) == Setting::Block => PermissionState::Denied,
            // (A switch is the user's, and grants the site nothing.)
            Some(p) if name.is_switch() && p.setting(origin, name) == Setting::Allow => {
                PermissionState::Granted
            }
            _ => PermissionState::Prompt,
        }
    }

    /// Whether the switch `name` is on for the page at `url`; `usual`: where
    /// the user has not set it for the site.
    pub fn switched(&self, url: &Url, name: PermissionName, usual: bool) -> bool {
        match switch_key(url).map(|origin| self.state(&origin, name)) {
            Some(PermissionState::Granted) => true,
            Some(PermissionState::Denied) => false,
            Some(PermissionState::Prompt) => usual,
            None => false,
        }
    }

    /// The stored setting (`Ask` when nothing is stored; one-time grants and
    /// embargoes are not settings).
    pub fn setting(&self, origin: &str, name: PermissionName) -> Setting {
        self.lock()
            .sites
            .get(origin)
            .and_then(|s| s.get(&name))
            .map_or(Setting::Ask, |e| e.setting)
    }

    /// Record the answer to prompt `request` for `names` of `origin` and
    /// tell every document of the origin.
    pub fn answer(&self, origin: &str, names: &[PermissionName], answer: Answer, request: u64) {
        if let Some((decisions, _)) = &self.elsewhere {
            return decisions.answer(origin, names, answer);
        }
        let now = self.now();
        let mut dismissed = None;
        {
            let mut inner = self.lock();
            for &name in names {
                match answer {
                    Answer::AllowOnce => {
                        inner.once.insert((origin.to_owned(), name));
                    }
                    Answer::Allow | Answer::Block => {
                        inner.once.remove(&(origin.to_owned(), name));
                        let setting = if answer == Answer::Allow {
                            Setting::Allow
                        } else {
                            Setting::Block
                        };
                        let e = inner
                            .sites
                            .entry(origin.to_owned())
                            .or_default()
                            .entry(name)
                            .or_default();
                        *e = Entry {
                            setting,
                            ..Entry::default()
                        };
                    }
                    Answer::Dismiss | Answer::Ignore => {
                        dismissed = Some(request);
                        let e = inner
                            .sites
                            .entry(origin.to_owned())
                            .or_default()
                            .entry(name)
                            .or_default();
                        if answer == Answer::Dismiss {
                            e.dismissals = e.dismissals.saturating_add(1);
                        } else {
                            e.ignores = e.ignores.saturating_add(1);
                        }
                        if e.dismissals >= DISMISSALS_BEFORE_BLOCK
                            || e.ignores >= IGNORES_BEFORE_BLOCK
                        {
                            e.embargo_until = now + EMBARGO.as_secs();
                            e.dismissals = 0;
                            e.ignores = 0;
                        }
                    }
                }
            }
        }
        self.save();
        self.changed(origin, names.to_vec(), dismissed);
    }

    /// Settle request `request` as dismissed without counting it (a
    /// duplicate request that shared an already counted prompt).
    pub fn settle_unanswered(&self, origin: &str, names: &[PermissionName], request: u64) {
        self.changed(origin, names.to_vec(), Some(request));
    }

    /// Set a permission from `about:settings` (`Ask` forgets it, clearing
    /// any embargo).
    pub fn set(&self, origin: &str, name: PermissionName, setting: Setting) {
        {
            let mut inner = self.lock();
            inner.once.remove(&(origin.to_owned(), name));
            let site = inner.sites.entry(origin.to_owned()).or_default();
            match setting {
                Setting::Ask => {
                    site.remove(&name);
                }
                _ => {
                    site.insert(
                        name,
                        Entry {
                            setting,
                            ..Entry::default()
                        },
                    );
                }
            }
            if site.is_empty() {
                inner.sites.remove(origin);
            }
        }
        self.save();
        self.changed(origin, vec![name], None);
    }

    /// Chrome's "Reset permissions" for one origin: every decision,
    /// embargo and one-time grant goes.
    pub fn reset_origin(&self, origin: &str) {
        {
            let mut inner = self.lock();
            inner.sites.remove(origin);
            inner.once.retain(|(o, _)| o != origin);
        }
        self.save();
        self.changed(origin, PermissionName::ALL.to_vec(), None);
    }

    /// "Clear browsing data" → "Site settings": every origin's decisions.
    pub fn clear_all(&self) {
        let origins: Vec<String> = {
            let mut inner = self.lock();
            let mut origins: Vec<String> = inner.sites.keys().cloned().collect();
            origins.extend(inner.once.iter().map(|(o, _)| o.clone()));
            origins.sort();
            origins.dedup();
            inner.sites.clear();
            inner.once.clear();
            origins
        };
        self.save();
        for origin in origins {
            self.changed(&origin, PermissionName::ALL.to_vec(), None);
        }
    }

    /// No page of `origin` is open any more: its one-time grants end.
    pub fn end_one_time(&self, origin: &str) {
        let names: Vec<PermissionName> = {
            let mut inner = self.lock();
            let names = inner
                .once
                .iter()
                .filter(|(o, _)| o == origin)
                .map(|&(_, n)| n)
                .collect();
            inner.once.retain(|(o, _)| o != origin);
            names
        };
        if !names.is_empty() {
            self.changed(origin, names, None);
        }
    }

    /// Origins holding one-time grants.
    pub fn one_time_origins(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lock().once.iter().map(|(o, _)| o.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The user clicked or closed a notification of `origin`.
    pub fn notification_event(
        &self,
        origin: &str,
        id: u64,
        kind: NotificationEventKind,
        action: &str,
    ) {
        self.notify(&SiteEvent::Notification {
            origin: origin.to_owned(),
            id,
            kind,
            action: action.to_owned(),
        });
    }

    /// Every origin with a stored decision or a running embargo, sorted.
    pub fn sites(&self) -> Vec<SiteRow> {
        let now = self.now();
        let inner = self.lock();
        inner
            .sites
            .iter()
            .filter_map(|(origin, perms)| {
                let permissions: Vec<(PermissionName, Setting, bool)> = perms
                    .iter()
                    .filter_map(|(&name, e)| match e.setting {
                        Setting::Ask if e.embargo_until > now => Some((name, Setting::Block, true)),
                        Setting::Ask => None,
                        s => Some((name, s, false)),
                    })
                    .collect();
                (!permissions.is_empty()).then(|| SiteRow {
                    origin: origin.clone(),
                    permissions,
                })
            })
            .collect()
    }

    /// Write the decisions (atomic temp + rename); a no-op in memory.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let mut text = String::from(HEADER);
        text.push('\n');
        {
            let inner = self.lock();
            for (origin, perms) in &inner.sites {
                for (name, e) in perms {
                    if e.is_default() {
                        continue;
                    }
                    text.push_str(&format!(
                        "{origin}\t{}\t{}\t{}\t{}\t{}\n",
                        name.as_str(),
                        e.setting.as_str(),
                        e.dismissals,
                        e.ignores,
                        e.embargo_until
                    ));
                }
            }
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

/// A position from the platform's location service.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    /// Metres (95 % confidence).
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    /// Degrees clockwise from true north.
    pub heading: Option<f64>,
    /// Metres per second.
    pub speed: Option<f64>,
    /// Unix milliseconds of the fix.
    pub timestamp: f64,
}

/// Why no position came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeoError {
    /// The OS refused (Windows location access off for desktop apps):
    /// `PERMISSION_DENIED`.
    Denied,
    /// No fix (`POSITION_UNAVAILABLE`), with the provider's message.
    Unavailable(String),
    /// No fix within the request's timeout (`TIMEOUT`).
    Timeout,
}

/// The kind of a media device (`MediaDeviceInfo.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    AudioInput,
    VideoInput,
    AudioOutput,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::AudioInput => "audioinput",
            MediaKind::VideoInput => "videoinput",
            MediaKind::AudioOutput => "audiooutput",
        }
    }
}

/// A capture or output device the OS reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaDevice {
    pub kind: MediaKind,
    /// The OS device id (scripts see a per-origin hash of it, except of
    /// `default` and `communications`: aliases of another entry).
    pub id: String,
    pub label: String,
    /// Shared by the devices of one physical unit (a webcam and its
    /// microphone); scripts see a hash of it.
    pub group: String,
}

/// A picture format a camera delivers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFormat {
    pub width: u32,
    pub height: u32,
    /// Frames per second.
    pub rate: f64,
}

/// A device to open ([`DeviceServices::capture`]); `id` is
/// [`MediaDevice::id`].
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureRequest {
    Camera {
        id: String,
        format: CameraFormat,
    },
    Microphone {
        id: String,
        /// 1 or 2.
        channels: u16,
        /// Let the system remove echo and noise and level the volume (its
        /// "communications" processing).
        voice: bool,
    },
}

/// An open device; it closes with the source's last track.
pub type CaptureResult = Result<Arc<TrackSource>, String>;

/// Callback types of [`DeviceServices`] (called on any thread).
pub type PositionCallback = Box<dyn FnOnce(Result<Position, GeoError>) + Send>;
pub type DevicesCallback = Box<dyn FnOnce(Vec<MediaDevice>) + Send>;
pub type ClipboardCallback = Box<dyn FnOnce(Option<String>) + Send>;
pub type FormatsCallback = Box<dyn FnOnce(Vec<CameraFormat>) + Send>;
pub type CaptureCallback = Box<dyn FnOnce(CaptureResult) + Send>;

/// Platform services behind granted permissions (implemented by the shell
/// over Windows APIs; [`NoDevices`] elsewhere). Every call answers once,
/// from any thread; none may block the caller.
pub trait DeviceServices: Send + Sync {
    /// One position fix (`timeout`: give up with [`GeoError::Timeout`]).
    fn locate(&self, high_accuracy: bool, timeout: Option<Duration>, done: PositionCallback);
    /// The capture and output devices.
    fn media_devices(&self, done: DevicesCallback);
    /// The clipboard's text (`navigator.clipboard.readText`).
    fn read_clipboard(&self, done: ClipboardCallback);
    /// The formats of camera `id` (none: it is gone or in use).
    fn camera_formats(&self, id: &str, done: FormatsCallback) {
        let _ = id;
        done(Vec::new());
    }
    /// Open a camera or microphone. The caller has the user's permission.
    fn capture(&self, request: CaptureRequest, done: CaptureCallback) {
        let _ = request;
        done(Err("capture is not available".to_owned()));
    }
    /// Call `changed` whenever a media device is plugged in or removed, until
    /// the returned guard is dropped (`None`: never).
    fn watch_media_devices(
        &self,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn std::any::Any + Send>> {
        let _ = changed;
        None
    }
}

/// No platform: no position, no devices, an empty clipboard.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoDevices;

impl DeviceServices for NoDevices {
    fn locate(&self, _: bool, _: Option<Duration>, done: PositionCallback) {
        done(Err(GeoError::Unavailable(
            "Position update is unavailable".to_owned(),
        )));
    }

    fn media_devices(&self, done: DevicesCallback) {
        done(Vec::new());
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        done(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.test";

    fn events(store: &PermissionStore) -> Arc<Mutex<Vec<SiteEvent>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        store.subscribe(move |e| sink.lock().unwrap().push(e.clone()));
        seen
    }

    #[test]
    fn switches_follow_the_site_then_the_usual() {
        let normal = PermissionStore::in_memory();
        let private = PermissionStore::incognito(&normal);
        let page = Url::parse("http://plain.test/a").unwrap();
        let name = PermissionName::CookieWindows;
        assert!(normal.switched(&page, name, true) && !normal.switched(&page, name, false));
        normal.set("http://plain.test", name, Setting::Block);
        assert!(!normal.switched(&page, name, true) && !private.switched(&page, name, true));
        normal.set("http://plain.test", name, Setting::Allow);
        assert!(private.switched(&page, name, false));
        private.set("http://plain.test", name, Setting::Block);
        assert!(!private.switched(&page, name, true) && normal.switched(&page, name, true));
        assert!(!normal.switched(&Url::parse("about:settings").unwrap(), name, true));
    }

    #[test]
    fn origin_keys_need_a_secure_tuple_origin() {
        let key = |s: &str| origin_key(&Url::parse(s).unwrap());
        assert_eq!(key("https://a.test/x?y").as_deref(), Some("https://a.test"));
        assert_eq!(
            key("http://127.0.0.1:8797/p").as_deref(),
            Some("http://127.0.0.1:8797")
        );
        assert_eq!(
            key("http://localhost/").as_deref(),
            Some("http://localhost")
        );
        assert_eq!(key("http://a.test/"), None, "insecure");
        assert_eq!(key("data:text/html,x"), None, "opaque");
        assert_eq!(display_origin("https://a.test"), "a.test");
        assert_eq!(
            display_origin("http://127.0.0.1:8797"),
            "http://127.0.0.1:8797"
        );
    }

    #[test]
    fn answers_set_states_and_notify_the_origin() {
        let store = PermissionStore::in_memory();
        let seen = events(&store);
        let geo = PermissionName::Geolocation;
        assert_eq!(store.state(A, geo), PermissionState::Prompt);
        store.answer(A, &[geo], Answer::Allow, 7);
        assert_eq!(store.state(A, geo), PermissionState::Granted);
        assert_eq!(
            store.state("https://b.test", geo),
            PermissionState::Prompt,
            "per origin"
        );
        store.answer(A, &[PermissionName::Notifications], Answer::Block, 8);
        assert_eq!(
            store.state(A, PermissionName::Notifications),
            PermissionState::Denied
        );
        assert_eq!(
            seen.lock().unwrap()[0],
            SiteEvent::Changed {
                origin: A.into(),
                names: vec![geo],
                dismissed: None
            }
        );
        store.reset_origin(A);
        assert_eq!(store.state(A, geo), PermissionState::Prompt);
        assert!(store.sites().is_empty());
    }

    #[test]
    fn three_dismissals_embargo_for_seven_days() {
        let store = PermissionStore::in_memory();
        store.set_now(1_000_000);
        let seen = events(&store);
        let n = PermissionName::Notifications;
        store.answer(A, &[n], Answer::Dismiss, 1);
        store.answer(A, &[n], Answer::Dismiss, 2);
        assert_eq!(store.state(A, n), PermissionState::Prompt);
        assert_eq!(
            seen.lock().unwrap()[1],
            SiteEvent::Changed {
                origin: A.into(),
                names: vec![n],
                dismissed: Some(2)
            }
        );
        store.answer(A, &[n], Answer::Dismiss, 3);
        assert_eq!(store.state(A, n), PermissionState::Denied, "embargoed");
        assert_eq!(store.setting(A, n), Setting::Ask, "not a stored block");
        assert_eq!(
            store.sites()[0].permissions,
            vec![(n, Setting::Block, true)]
        );
        store.set_now(1_000_000 + 7 * 24 * 3600 + 1);
        assert_eq!(store.state(A, n), PermissionState::Prompt, "embargo over");
        // Ignores need four.
        let g = PermissionName::Geolocation;
        for i in 0..3 {
            store.answer(A, &[g], Answer::Ignore, 10 + i);
        }
        assert_eq!(store.state(A, g), PermissionState::Prompt);
        store.answer(A, &[g], Answer::Ignore, 13);
        assert_eq!(store.state(A, g), PermissionState::Denied);
        // A reset lifts it.
        store.set(A, g, Setting::Ask);
        assert_eq!(store.state(A, g), PermissionState::Prompt);
    }

    #[test]
    fn one_time_grants_end_with_the_last_page() {
        let store = PermissionStore::in_memory();
        let seen = events(&store);
        let cam = PermissionName::Camera;
        store.answer(A, &[cam, PermissionName::Microphone], Answer::AllowOnce, 1);
        assert_eq!(store.state(A, cam), PermissionState::Granted);
        assert_eq!(store.setting(A, cam), Setting::Ask, "nothing stored");
        assert_eq!(store.one_time_origins(), vec![A.to_owned()]);
        store.end_one_time(A);
        assert_eq!(store.state(A, cam), PermissionState::Prompt);
        assert!(matches!(
            seen.lock().unwrap().last(),
            Some(SiteEvent::Changed { names, .. }) if names.len() == 2
        ));
    }

    #[test]
    fn incognito_inherits_blocks_but_not_grants() {
        let normal = PermissionStore::in_memory();
        normal.answer(A, &[PermissionName::Geolocation], Answer::Allow, 1);
        normal.answer(A, &[PermissionName::Camera], Answer::Block, 2);
        let private = PermissionStore::incognito(&normal);
        assert!(private.is_incognito());
        assert_eq!(
            private.state(A, PermissionName::Geolocation),
            PermissionState::Prompt
        );
        assert_eq!(
            private.state(A, PermissionName::Camera),
            PermissionState::Denied
        );
        private.answer(A, &[PermissionName::Microphone], Answer::Allow, 3);
        assert_eq!(
            normal.state(A, PermissionName::Microphone),
            PermissionState::Prompt,
            "incognito decisions stay there"
        );
        // Live: a block made later in the normal profile applies.
        normal.answer(A, &[PermissionName::Geolocation], Answer::Block, 4);
        assert_eq!(
            private.state(A, PermissionName::Geolocation),
            PermissionState::Denied
        );
    }

    #[test]
    fn decisions_survive_a_reload_of_the_file() {
        let dir = std::env::temp_dir().join(format!("lumen-perm-{}", std::process::id()));
        let path = dir.join("permissions.tsv");
        let _ = std::fs::remove_file(&path);
        let store = PermissionStore::load(path.clone());
        store.set_now(5_000);
        store.answer(A, &[PermissionName::Notifications], Answer::Allow, 1);
        store.answer(A, &[PermissionName::Geolocation], Answer::Dismiss, 2);
        store.answer(A, &[PermissionName::Camera], Answer::AllowOnce, 3);
        let again = PermissionStore::load(path.clone());
        assert_eq!(
            again.state(A, PermissionName::Notifications),
            PermissionState::Granted
        );
        assert_eq!(
            again.state(A, PermissionName::Camera),
            PermissionState::Prompt,
            "one-time grants are not saved"
        );
        // The dismissal count is kept: two more embargo it.
        again.set_now(5_000);
        again.answer(A, &[PermissionName::Geolocation], Answer::Dismiss, 4);
        again.answer(A, &[PermissionName::Geolocation], Answer::Dismiss, 5);
        assert_eq!(
            again.state(A, PermissionName::Geolocation),
            PermissionState::Denied
        );
        again.clear_all();
        assert!(PermissionStore::load(path.clone()).sites().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
