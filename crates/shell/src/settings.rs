//! User settings (phase 4, PLAN.md §10.4): the [`Settings`] value, its
//! defaults, and persistence in `%APPDATA%\Lumen\settings.tsv`; the saved
//! session (`session.tsv`) for "Continue where you left off"; and the
//! parsing of `about:settings?…` requests ([`Request`]).
//!
//! File format (same family as `history.tsv`/`bookmarks.tsv`): UTF-8, one
//! `key\tvalue` pair per line, first line `version\t2`; list settings repeat
//! their key (`startup_page\t<url>` per page). Unknown keys are kept in
//! [`Settings::unknown`] and written back unchanged (a newer Lumen's
//! settings survive an older one); unparsable values fall back to the
//! default for that key only; numbers out of range are clamped. A file
//! with a newer `version` is read the same way. Written atomically (temp
//! file + rename), only when a setting changes.
//!
//! Owner: P4-Settings (load/save/forms and the `about:settings` UI in
//! `internal`); the field set is the contract with `app_settings` (live
//! application) and the other phase-4 packages.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lumen_common::Url;
use lumen_common::address::{Address, AddressField};
use lumen_common::inspect::ToolsPlace;
use lumen_common::net::Initiator;
use lumen_common::prefs::Prefs;
use lumen_common::security::{Sandbox, parse_origin};
use lumen_common::web_storage::SessionStorage;

use crate::discard::Live;
use crate::tabs::GroupColor;
use crate::theme::ThemeId;

/// Current file format version.
pub const VERSION: u32 = 2;

/// Page zoom bounds, percent.
pub const ZOOM_MIN: u16 = 25;
pub const ZOOM_MAX: u16 = 500;
/// Zoom levels the settings page offers (any value in range is accepted).
pub const ZOOM_LEVELS: [u16; 15] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 300, 500,
];
/// Live-engine cap bounds (and 0: as many as memory allows).
pub const LIVE_TABS_MIN: u8 = 1;
pub const LIVE_TABS_MAX: u8 = 16;
/// Longest hidden-tab timeout, minutes (one day).
pub const DISCARD_MINUTES_MAX: u16 = 1440;
/// Startup pages kept at most.
pub const MAX_STARTUP_PAGES: usize = 20;
/// Longest custom search template, bytes.
const MAX_TEMPLATE: usize = 2048;

/// What opens at startup (when no URL is given on the command line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Startup {
    /// One new tab.
    #[default]
    NewTab,
    /// The tabs open at the last exit (`%APPDATA%\Lumen\session.tsv`),
    /// loaded lazily (only the active one until activated).
    Continue,
    /// [`Settings::startup_pages`].
    Pages,
}

impl Startup {
    pub const ALL: [Startup; 3] = [Startup::NewTab, Startup::Continue, Startup::Pages];

    /// File / form value.
    pub fn as_str(self) -> &'static str {
        match self {
            Startup::NewTab => "newtab",
            Startup::Continue => "continue",
            Startup::Pages => "pages",
        }
    }

    pub fn parse(s: &str) -> Option<Startup> {
        Startup::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Text on the settings page.
    pub fn label(self) -> &'static str {
        match self {
            Startup::NewTab => "Open the New Tab page",
            Startup::Continue => "Continue where you left off",
            Startup::Pages => "Open a specific page or set of pages",
        }
    }
}

/// When pages without a dark version are turned dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DarkPages {
    #[default]
    Off,
    /// While the browser's theme is a dark one.
    Theme,
    Always,
}

impl DarkPages {
    pub const ALL: [DarkPages; 3] = [DarkPages::Off, DarkPages::Theme, DarkPages::Always];

    /// File / form value.
    pub fn as_str(self) -> &'static str {
        match self {
            DarkPages::Off => "off",
            DarkPages::Theme => "theme",
            DarkPages::Always => "always",
        }
    }

    pub fn parse(s: &str) -> Option<DarkPages> {
        DarkPages::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Text on the settings page.
    pub fn label(self) -> &'static str {
        match self {
            DarkPages::Off => "Off",
            DarkPages::Theme => "With a dark theme",
            DarkPages::Always => "Always",
        }
    }

    /// Whether it is on while the browser's theme is `dark` or not.
    pub fn on(self, dark: bool) -> bool {
        match self {
            DarkPages::Off => false,
            DarkPages::Theme => dark,
            DarkPages::Always => true,
        }
    }
}

/// The omnibox's search engine for non-URL input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchEngine {
    /// `https://html.duckduckgo.com/html/?q=%s` (works without JavaScript).
    #[default]
    DuckDuckGoHtml,
    DuckDuckGo,
    Google,
    Bing,
    Wikipedia,
    /// [`Settings::search_custom`], a URL template containing `%s`.
    Custom,
}

impl SearchEngine {
    pub const ALL: [SearchEngine; 6] = [
        SearchEngine::DuckDuckGoHtml,
        SearchEngine::DuckDuckGo,
        SearchEngine::Google,
        SearchEngine::Bing,
        SearchEngine::Wikipedia,
        SearchEngine::Custom,
    ];

    /// File / form value.
    pub fn as_str(self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGoHtml => "ddg_html",
            SearchEngine::DuckDuckGo => "ddg",
            SearchEngine::Google => "google",
            SearchEngine::Bing => "bing",
            SearchEngine::Wikipedia => "wikipedia",
            SearchEngine::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<SearchEngine> {
        SearchEngine::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Text on the settings page.
    pub fn label(self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGoHtml => "DuckDuckGo (HTML, works without JavaScript)",
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Google => "Google",
            SearchEngine::Bing => "Bing",
            SearchEngine::Wikipedia => "Wikipedia",
            SearchEngine::Custom => "Custom",
        }
    }

    /// Short display name ("Search DuckDuckGo" on the new-tab page); `None`
    /// for `Custom` (the caller shows the template's host).
    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            SearchEngine::DuckDuckGoHtml | SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Google => "Google",
            SearchEngine::Bing => "Bing",
            SearchEngine::Wikipedia => "Wikipedia",
            SearchEngine::Custom => return None,
        })
    }

    /// The built-in URL template (`%s` = the query); `None` for `Custom`.
    pub fn template(self) -> Option<&'static str> {
        Some(match self {
            SearchEngine::DuckDuckGoHtml => "https://html.duckduckgo.com/html/?q=%s",
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/?q=%s",
            SearchEngine::Google => "https://www.google.com/search?q=%s",
            SearchEngine::Bing => "https://www.bing.com/search?q=%s",
            SearchEngine::Wikipedia => "https://en.wikipedia.org/wiki/Special:Search?search=%s",
            SearchEngine::Custom => return None,
        })
    }
}

/// `tag` looks like a language (`en`, `pt-BR`).
fn is_language(tag: &str) -> bool {
    let good = |c: char| c.is_ascii_alphanumeric() || c == '-';
    (2..=35).contains(&tag.len()) && tag.chars().all(good)
}

/// Which proxy the connections go through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyChoice {
    /// The one set up in Windows.
    #[default]
    System,
    None,
    /// [`Settings::proxy_server`].
    Manual,
    /// [`Settings::proxy_script`].
    Script,
}

impl ProxyChoice {
    pub const ALL: [ProxyChoice; 4] = [
        ProxyChoice::System,
        ProxyChoice::None,
        ProxyChoice::Manual,
        ProxyChoice::Script,
    ];

    /// File / form value.
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyChoice::System => "system",
            ProxyChoice::None => "none",
            ProxyChoice::Manual => "manual",
            ProxyChoice::Script => "script",
        }
    }

    pub fn parse(s: &str) -> Option<ProxyChoice> {
        ProxyChoice::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Text on the settings page.
    pub fn label(self) -> &'static str {
        match self {
            ProxyChoice::System => "Use the proxy set up in Windows",
            ProxyChoice::None => "No proxy",
            ProxyChoice::Manual => "This proxy server:",
            ProxyChoice::Script => "This setup script (PAC):",
        }
    }
}

/// Who looks up host names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DnsChoice {
    /// Windows.
    #[default]
    System,
    /// Windows' DNS server, but encrypted where it is known to offer that.
    Automatic,
    /// [`Settings::dns_server`], and nobody else.
    Server,
}

impl DnsChoice {
    pub const ALL: [DnsChoice; 3] = [DnsChoice::System, DnsChoice::Automatic, DnsChoice::Server];

    /// File / form value.
    pub fn as_str(self) -> &'static str {
        match self {
            DnsChoice::System => "system",
            DnsChoice::Automatic => "automatic",
            DnsChoice::Server => "server",
        }
    }

    pub fn parse(s: &str) -> Option<DnsChoice> {
        DnsChoice::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Text on the settings page.
    pub fn label(self) -> &'static str {
        match self {
            DnsChoice::System => "Off: Windows looks up site names",
            DnsChoice::Automatic => "With the DNS server Windows uses, if it offers that",
            DnsChoice::Server => "Only with this server:",
        }
    }
}

/// Every user setting. `Default` is the behaviour before phase 4.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    // Appearance.
    pub theme: ThemeId,
    /// Default page zoom, percent (25–500).
    pub page_zoom: u16,
    pub show_bookmarks_bar: bool,
    /// Pages are dark even if their site has no dark version.
    pub dark_pages: DarkPages,

    // Startup.
    pub startup: Startup,
    pub startup_pages: Vec<String>,

    // Search.
    pub search: SearchEngine,
    pub search_custom: String,

    // Privacy and content.
    pub javascript: bool,
    pub block_third_party_cookies: bool,
    pub do_not_track: bool,
    /// Adverts and trackers stay out.
    pub block_ads: bool,
    pub global_privacy_control: bool,
    /// Lumen rejects what cookie windows ask for.
    pub answer_cookie_windows: bool,
    /// PDFs download instead of opening in the built-in viewer.
    pub download_pdfs: bool,

    // Downloads.
    /// Where files are saved; empty: the user's Downloads folder.
    pub download_folder: String,
    /// Each download asks for its place and name.
    pub ask_download: bool,

    // Network (from the next start on).
    pub proxy: ProxyChoice,
    pub proxy_server: String,
    pub proxy_script: String,
    pub dns: DnsChoice,
    /// Its address, perhaps with `{?dns}`.
    pub dns_server: String,

    /// What the user writes is looked over for misspelled words.
    pub check_spelling: bool,
    /// In these languages (tags); none: those set up in Windows.
    pub spelling_languages: Vec<String>,

    // Autofill.
    /// Sign-ins are offered for saving.
    pub save_passwords: bool,
    /// Submitted addresses are offered for saving, saved ones for filling.
    pub save_addresses: bool,

    // Performance and memory.
    /// Live engines at most (active tab included), 1–16; 0: as many as
    /// memory allows.
    pub max_live_tabs: u8,
    /// Hidden tabs are discarded after this many minutes; 0 = only by the
    /// live-tab cap.
    pub discard_after_minutes: u16,
    /// Hidden tabs' timers at ≤ 1 Hz.
    pub throttle_background: bool,
    /// The graphics card decodes large videos.
    pub hardware_video: bool,

    // Developer tools (where the user last put them).
    pub tools_place: ToolsPlace,
    /// Their width at the right and height at the bottom, CSS px; 0: as suits.
    pub tools_width: u16,
    pub tools_height: u16,

    /// Keys this version does not know, in file order (forward compat).
    pub unknown: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            theme: ThemeId::System,
            page_zoom: 100,
            show_bookmarks_bar: false,
            dark_pages: DarkPages::Off,
            startup: Startup::NewTab,
            startup_pages: Vec::new(),
            search: SearchEngine::DuckDuckGoHtml,
            search_custom: String::new(),
            javascript: true,
            block_third_party_cookies: false,
            do_not_track: false,
            block_ads: true,
            global_privacy_control: false,
            answer_cookie_windows: true,
            download_pdfs: false,
            download_folder: String::new(),
            ask_download: false,
            proxy: ProxyChoice::System,
            proxy_server: String::new(),
            proxy_script: String::new(),
            dns: DnsChoice::System,
            dns_server: String::new(),
            check_spelling: true,
            spelling_languages: Vec::new(),
            save_passwords: true,
            save_addresses: true,
            max_live_tabs: 0,
            discard_after_minutes: 0,
            throttle_background: true,
            hardware_video: true,
            tools_place: ToolsPlace::Right,
            tools_width: 0,
            tools_height: 0,
            unknown: Vec::new(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\Lumen\settings.tsv`, or `None` without `APPDATA`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("settings.tsv"))
    }

    /// Read the file at `path`; defaults when there is none or it cannot be
    /// read.
    pub fn load(path: Option<&Path>) -> Settings {
        path.and_then(|p| std::fs::read_to_string(p).ok())
            .map_or_else(Settings::default, |text| Settings::parse(&text))
    }

    /// Parse the file format (see the module docs). Never fails: bad
    /// values reset their key, unknown keys are kept.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let defaults = Settings::default();
        let mut pages_seen = false;
        let mut version = 1;
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let (key, value) = line.split_once('\t').unwrap_or((line, ""));
            match key {
                // Any version is read the same way (newer files keep their
                // extra keys in `unknown`).
                "version" => version = value.parse().unwrap_or(1),
                "theme" => s.theme = ThemeId::parse(value).unwrap_or(defaults.theme),
                "page_zoom" => {
                    s.page_zoom =
                        parse_num(value, ZOOM_MIN, ZOOM_MAX).unwrap_or(defaults.page_zoom);
                }
                "show_bookmarks_bar" => {
                    s.show_bookmarks_bar = parse_bool(value).unwrap_or(defaults.show_bookmarks_bar);
                }
                "dark_pages" => {
                    s.dark_pages = DarkPages::parse(value).unwrap_or(defaults.dark_pages);
                }
                "startup" => s.startup = Startup::parse(value).unwrap_or(defaults.startup),
                "startup_page" => {
                    if !pages_seen {
                        pages_seen = true;
                        s.startup_pages.clear();
                    }
                    if let Some(url) = valid_page(value)
                        && s.startup_pages.len() < MAX_STARTUP_PAGES
                    {
                        s.startup_pages.push(url);
                    }
                }
                "search" => s.search = SearchEngine::parse(value).unwrap_or(defaults.search),
                "search_custom" => {
                    s.search_custom = valid_template(value)
                        .map_or_else(|| defaults.search_custom.clone(), str::to_owned);
                }
                "javascript" => s.javascript = parse_bool(value).unwrap_or(defaults.javascript),
                "block_third_party_cookies" => {
                    s.block_third_party_cookies =
                        parse_bool(value).unwrap_or(defaults.block_third_party_cookies);
                }
                "block_ads" => {
                    s.block_ads = parse_bool(value).unwrap_or(defaults.block_ads);
                }
                "do_not_track" => {
                    s.do_not_track = parse_bool(value).unwrap_or(defaults.do_not_track);
                }
                "global_privacy_control" => {
                    s.global_privacy_control =
                        parse_bool(value).unwrap_or(defaults.global_privacy_control);
                }
                "answer_cookie_windows" => {
                    s.answer_cookie_windows =
                        parse_bool(value).unwrap_or(defaults.answer_cookie_windows);
                }
                "download_pdfs" => {
                    s.download_pdfs = parse_bool(value).unwrap_or(defaults.download_pdfs);
                }
                "download_folder" => s.download_folder = value.to_owned(),
                "ask_download" => {
                    s.ask_download = parse_bool(value).unwrap_or(defaults.ask_download);
                }
                "proxy" => s.proxy = ProxyChoice::parse(value).unwrap_or(defaults.proxy),
                "proxy_server" => s.proxy_server = value.to_owned(),
                "proxy_script" => s.proxy_script = value.to_owned(),
                "dns" => s.dns = DnsChoice::parse(value).unwrap_or(defaults.dns),
                "dns_server" => s.dns_server = value.to_owned(),
                "spelling_languages" => {
                    let tags = value.split(',').filter(|t| is_language(t));
                    s.spelling_languages = tags.map(str::to_owned).collect();
                }
                "check_spelling" => {
                    s.check_spelling = parse_bool(value).unwrap_or(defaults.check_spelling);
                }
                "save_passwords" => {
                    s.save_passwords = parse_bool(value).unwrap_or(defaults.save_passwords);
                }
                "save_addresses" => {
                    s.save_addresses = parse_bool(value).unwrap_or(defaults.save_addresses);
                }
                "max_live_tabs" => {
                    s.max_live_tabs =
                        parse_num(value, 0, LIVE_TABS_MAX).unwrap_or(defaults.max_live_tabs);
                }
                "discard_after_minutes" => {
                    s.discard_after_minutes = parse_num(value, 0, DISCARD_MINUTES_MAX)
                        .unwrap_or(defaults.discard_after_minutes);
                }
                "hardware_video" => {
                    s.hardware_video = parse_bool(value).unwrap_or(defaults.hardware_video);
                }
                "tools_place" => {
                    s.tools_place = ToolsPlace::parse(value).unwrap_or(defaults.tools_place);
                }
                "tools_width" => s.tools_width = value.parse().unwrap_or(0),
                "tools_height" => s.tools_height = value.parse().unwrap_or(0),
                "throttle_background" => {
                    s.throttle_background =
                        parse_bool(value).unwrap_or(defaults.throttle_background);
                }
                _ => s.unknown.push((key.to_owned(), value.to_owned())),
            }
        }
        // Version 1 wrote its defaults, three tabs and ten minutes, whether
        // the user had chosen them or not.
        if version < 2 && (s.max_live_tabs, s.discard_after_minutes) == (3, 10) {
            s.max_live_tabs = defaults.max_live_tabs;
            s.discard_after_minutes = defaults.discard_after_minutes;
        }
        s
    }

    /// The file contents for these settings.
    pub fn to_tsv(&self) -> String {
        let mut out = format!("version\t{VERSION}\n");
        let mut put = |key: &str, value: &str| {
            out.push_str(key);
            out.push('\t');
            // The value is the rest of the line, so only line breaks must
            // go (unknown values come from lines and keep their tabs).
            out.push_str(&value.replace(['\r', '\n'], " "));
            out.push('\n');
        };
        let b = |v: bool| if v { "true" } else { "false" };
        put("theme", self.theme.as_str());
        put("page_zoom", &self.page_zoom.to_string());
        put("show_bookmarks_bar", b(self.show_bookmarks_bar));
        put("dark_pages", self.dark_pages.as_str());
        put("startup", self.startup.as_str());
        for page in &self.startup_pages {
            put("startup_page", page);
        }
        put("search", self.search.as_str());
        put("search_custom", &self.search_custom);
        put("javascript", b(self.javascript));
        put(
            "block_third_party_cookies",
            b(self.block_third_party_cookies),
        );
        put("do_not_track", b(self.do_not_track));
        put("block_ads", b(self.block_ads));
        put("global_privacy_control", b(self.global_privacy_control));
        put("answer_cookie_windows", b(self.answer_cookie_windows));
        put("download_pdfs", b(self.download_pdfs));
        put("download_folder", &self.download_folder);
        put("ask_download", b(self.ask_download));
        put("proxy", self.proxy.as_str());
        put("proxy_server", &self.proxy_server);
        put("proxy_script", &self.proxy_script);
        put("dns", self.dns.as_str());
        put("dns_server", &self.dns_server);
        put("check_spelling", b(self.check_spelling));
        put("spelling_languages", &self.spelling_languages.join(","));
        put("save_passwords", b(self.save_passwords));
        put("save_addresses", b(self.save_addresses));
        put("max_live_tabs", &self.max_live_tabs.to_string());
        put(
            "discard_after_minutes",
            &self.discard_after_minutes.to_string(),
        );
        put("throttle_background", b(self.throttle_background));
        put("hardware_video", b(self.hardware_video));
        put("tools_place", self.tools_place.as_str());
        put("tools_width", &self.tools_width.to_string());
        put("tools_height", &self.tools_height.to_string());
        for (key, value) in &self.unknown {
            put(key, value);
        }
        out
    }

    /// Write the file atomically (temp file + rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_atomic(path, self.to_tsv())
    }

    /// The engine-relevant subset (shared with every engine through
    /// `EngineServices::prefs`).
    pub fn engine_prefs(&self) -> Prefs {
        Prefs {
            javascript: self.javascript,
            block_third_party_cookies: self.block_third_party_cookies,
            do_not_track: self.do_not_track,
            global_privacy_control: self.global_privacy_control,
            throttle_background: self.throttle_background,
            download_pdfs: self.download_pdfs,
            ask_when_slow: true,
            // (`App::apply_theme`: the setting may follow the system.)
            dark: false,
            hardware_video: self.hardware_video,
            block_ads: self.block_ads,
            answer_cookie_windows: self.answer_cookie_windows,
            // (So does this one.)
            dark_pages: false,
        }
    }

    /// The discard policy: how many tabs stay live, and the hidden-tab
    /// timeout (`Duration::MAX` = never by time).
    pub fn discard_policy(&self) -> (Live, Duration) {
        let timeout = match self.discard_after_minutes {
            0 => Duration::MAX,
            m => Duration::from_secs(u64::from(m) * 60),
        };
        let live = match self.max_live_tabs {
            0 => Live::Memory,
            n => Live::AtMost(usize::from(n.min(LIVE_TABS_MAX))),
        };
        (live, timeout)
    }

    /// Default page zoom as a factor.
    pub fn zoom_factor(&self) -> f32 {
        f32::from(self.page_zoom.clamp(ZOOM_MIN, ZOOM_MAX)) / 100.0
    }

    /// The search engine's URL template (`%s` = the query): the built-in
    /// engine's, or [`Settings::search_custom`] when it is valid, else
    /// DuckDuckGo HTML.
    pub fn search_template(&self) -> &str {
        match self.search.template() {
            Some(t) => t,
            None => valid_template(&self.search_custom).unwrap_or(
                SearchEngine::DuckDuckGoHtml
                    .template()
                    .expect("built-in engine"),
            ),
        }
    }

    /// Display name of [`Settings::search_template`]'s engine; `None` for a
    /// valid custom template (shown by its host).
    pub fn search_name(&self) -> Option<&'static str> {
        match self.search.name() {
            None if valid_template(&self.search_custom).is_none() => {
                SearchEngine::DuckDuckGoHtml.name()
            }
            name => name,
        }
    }

    /// Apply one section form (`about:settings?section=<name>&…`). Every
    /// field of the section is read; an absent checkbox means off (that is
    /// what the hidden `section` field is for). Invalid values keep the
    /// current setting, numbers are clamped. `false` for an unknown section.
    pub fn apply_section(&mut self, section: &str, pairs: &[(String, String)]) -> bool {
        let get = |name: &str| {
            pairs
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.trim())
        };
        let checked = |name: &str| pairs.iter().any(|(k, _)| k == name);
        match section {
            "appearance" => {
                if let Some(t) = get("theme").and_then(ThemeId::parse) {
                    self.theme = t;
                }
                if let Some(z) = get("page_zoom").and_then(|v| parse_num(v, ZOOM_MIN, ZOOM_MAX)) {
                    self.page_zoom = z;
                }
                self.show_bookmarks_bar = checked("show_bookmarks_bar");
                if let Some(v) = get("dark_pages").and_then(DarkPages::parse) {
                    self.dark_pages = v;
                }
            }
            "startup" => {
                if let Some(v) = get("startup").and_then(Startup::parse) {
                    self.startup = v;
                }
                let mut pages = Vec::new();
                for (k, v) in pairs {
                    if k == "startup_page"
                        && pages.len() < MAX_STARTUP_PAGES
                        && let Some(url) = page_from_input(v)
                        && !pages.contains(&url)
                    {
                        pages.push(url);
                    }
                }
                self.startup_pages = pages;
            }
            "search" => {
                let custom = get("search_custom").unwrap_or("");
                if custom.is_empty() {
                    self.search_custom.clear();
                } else if let Some(t) = valid_template(custom) {
                    self.search_custom = t.to_owned();
                }
                if let Some(e) = get("search").and_then(SearchEngine::parse) {
                    self.search = e;
                }
            }
            "privacy" => {
                self.block_third_party_cookies = checked("block_third_party_cookies");
                self.do_not_track = checked("do_not_track");
                self.global_privacy_control = checked("global_privacy_control");
                self.answer_cookie_windows = checked("answer_cookie_windows");
                self.download_pdfs = checked("download_pdfs");
            }
            "ads" => self.block_ads = checked("block_ads"),
            "downloads" => {
                self.ask_download = checked("ask_download");
                // (A folder that is none leaves the old one.)
                if let Some(folder) = get("download_folder") {
                    let folder = folder.trim().trim_matches('"');
                    if folder.is_empty() || Path::new(folder).is_absolute() {
                        folder.clone_into(&mut self.download_folder);
                    }
                }
            }
            "network" => {
                let take = |name, field: &mut String, good: &dyn Fn(&str) -> bool| {
                    if let Some(value) = get(name)
                        && (value.is_empty() || good(value))
                    {
                        value.clone_into(field);
                    }
                };
                take("proxy_server", &mut self.proxy_server, &|v| {
                    crate::proxy::address(v).is_some()
                });
                take("proxy_script", &mut self.proxy_script, &|v| {
                    crate::proxy::script_address(v).is_some()
                });
                take("dns_server", &mut self.dns_server, &|v| {
                    lumen_net::secure_dns_address(v).is_some()
                });
                // (A choice without what it needs is none.)
                if let Some(proxy) = get("proxy").and_then(ProxyChoice::parse)
                    && !match proxy {
                        ProxyChoice::Manual => self.proxy_server.is_empty(),
                        ProxyChoice::Script => self.proxy_script.is_empty(),
                        _ => false,
                    }
                {
                    self.proxy = proxy;
                }
                if let Some(dns) = get("dns").and_then(DnsChoice::parse)
                    && (dns != DnsChoice::Server || !self.dns_server.is_empty())
                {
                    self.dns = dns;
                }
            }
            "spelling" => {
                self.check_spelling = checked("check_spelling");
                let chosen = pairs.iter().filter(|(k, _)| k == "spelling_language");
                let chosen = chosen.map(|(_, v)| v.to_string());
                self.spelling_languages = chosen.filter(|t| is_language(t)).collect();
            }
            "passwords" => self.save_passwords = checked("save_passwords"),
            "addresses" => self.save_addresses = checked("save_addresses"),
            "javascript" => self.javascript = checked("javascript"),
            "performance" => {
                if let Some(n) = get("max_live_tabs").and_then(|v| parse_num(v, 0, LIVE_TABS_MAX)) {
                    self.max_live_tabs = n;
                }
                if let Some(m) =
                    get("discard_after_minutes").and_then(|v| parse_num(v, 0, DISCARD_MINUTES_MAX))
                {
                    self.discard_after_minutes = m;
                }
                self.throttle_background = checked("throttle_background");
                self.hardware_video = checked("hardware_video");
            }
            _ => return false,
        }
        true
    }
}

/// Data "Clear browsing data" removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClearData {
    /// Only what came in the last hours (0: all of it), as far as
    /// `history`, `cookies` and `downloads` go; the rest goes whole.
    pub hours: u32,
    pub history: bool,
    /// Cookies and site data (local storage, IndexedDB, Cache Storage),
    /// one choice as in Chrome.
    pub cookies: bool,
    pub cache: bool,
    /// The downloads list (the files stay).
    pub downloads: bool,
    /// "Site settings": every site's permission decisions (Chrome clears
    /// them only with this option).
    pub sites: bool,
    /// "Passwords and other sign-in data": saved passwords and the
    /// "Never saved" sites.
    pub passwords: bool,
    /// "Autofill form data": autocomplete entries.
    pub autofill: bool,
}

impl ClearData {
    /// From when on things go (Unix seconds; 0: all of them).
    pub fn since(&self) -> u64 {
        match u64::from(self.hours) {
            0 => 0,
            hours => crate::autofill::now_secs().saturating_sub(hours * 3600),
        }
    }
}

/// A parsed `about:settings?…` URL (the privileged bridge, PLAN.md §10.5).
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// A section form or a theme link: the settings to switch to.
    Update(Settings),
    /// `action=clear&what=history,cookies,cache,downloads` (also repeated
    /// `what`).
    Clear(ClearData),
    /// `action=refresh`: re-measure memory for the About section.
    Refresh,
    /// `action=ads-update`: fetch the filter lists now.
    AdsUpdate,
    /// `action=site&origin=…&geolocation=allow…`: one site's permissions
    /// from its "Site settings" form (only the listed ones change).
    Site {
        origin: String,
        settings: Vec<(
            lumen_common::permissions::PermissionName,
            lumen_common::permissions::Setting,
        )>,
    },
    /// `action=site-reset&origin=…`: "Reset permissions" of one site.
    SiteReset(String),
    /// `action=password-remove&origin=…&username=…`: forget one saved
    /// password.
    PasswordRemove { origin: String, username: String },
    /// `action=passwords-export` / `-import`: to or from a file still to be
    /// chosen.
    PasswordsFile { export: bool },
    /// `action=address-remove&id=…`: forget one saved address.
    AddressRemove(String),
    /// `action=address-save&id=…&name=…&address-line1=…`: a saved address with
    /// the values of its form (`id` empty: a new one).
    AddressSave { id: String, address: Address },
    /// `action=address-never-remove&origin=…`: ask about a site's addresses
    /// again.
    AddressNeverRemove(String),
    /// `action=never-remove&origin=…`: take a site off "Never saved".
    NeverRemove(String),
    /// A query the bridge does not understand: consumed, nothing changes.
    Invalid,
}

impl Request {
    /// `Some` for `about:settings` with a query (`None` for the bare page,
    /// which is an ordinary navigation, and for every other URL).
    pub fn parse(url: &Url, current: &Settings) -> Option<Request> {
        if !is_settings_query(url) {
            return None;
        }
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let get = |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        if let Some(action) = get("action") {
            return Some(match action {
                "clear" => {
                    let mut what = ClearData {
                        hours: get("hours").and_then(|h| h.parse().ok()).unwrap_or(0),
                        ..ClearData::default()
                    };
                    for (_, v) in pairs.iter().filter(|(k, _)| k == "what") {
                        for item in v.split(',') {
                            match item.trim() {
                                "history" => what.history = true,
                                "cookies" => what.cookies = true,
                                "cache" => what.cache = true,
                                "downloads" => what.downloads = true,
                                "sites" => what.sites = true,
                                "passwords" => what.passwords = true,
                                "autofill" => what.autofill = true,
                                _ => {}
                            }
                        }
                    }
                    Request::Clear(what)
                }
                "refresh" => Request::Refresh,
                "ads-update" => Request::AdsUpdate,
                "password-remove" => match get("origin").filter(|o| !o.is_empty()) {
                    Some(origin) => Request::PasswordRemove {
                        origin: origin.to_owned(),
                        username: get("username").unwrap_or("").to_owned(),
                    },
                    None => Request::Invalid,
                },
                "passwords-export" => Request::PasswordsFile { export: true },
                "passwords-import" => Request::PasswordsFile { export: false },
                "address-remove" => match get("id").filter(|i| !i.is_empty()) {
                    Some(id) => Request::AddressRemove(id.to_owned()),
                    None => Request::Invalid,
                },
                "address-save" => {
                    let mut address = Address::default();
                    for (k, v) in &pairs {
                        if let Some(field) = AddressField::from_token(k) {
                            address.add(field, v.trim().to_owned());
                        }
                    }
                    Request::AddressSave {
                        id: get("id").unwrap_or("").to_owned(),
                        address,
                    }
                }
                "address-never-remove" => match get("origin").filter(|o| !o.is_empty()) {
                    Some(origin) => Request::AddressNeverRemove(origin.to_owned()),
                    None => Request::Invalid,
                },
                "never-remove" => match get("origin").filter(|o| !o.is_empty()) {
                    Some(origin) => Request::NeverRemove(origin.to_owned()),
                    None => Request::Invalid,
                },
                "site" | "site-reset" => {
                    use lumen_common::permissions::{PermissionName, Setting};
                    let Some(origin) = get("origin").filter(|o| !o.is_empty()) else {
                        return Some(Request::Invalid);
                    };
                    if action == "site-reset" {
                        return Some(Request::SiteReset(origin.to_owned()));
                    }
                    let settings = pairs
                        .iter()
                        .filter_map(|(k, v)| Some((PermissionName::parse(k)?, Setting::parse(v)?)))
                        .collect();
                    Request::Site {
                        origin: origin.to_owned(),
                        settings,
                    }
                }
                _ => Request::Invalid,
            });
        }
        let mut next = current.clone();
        if let Some(section) = get("section") {
            if !next.apply_section(section, &pairs) {
                return Some(Request::Invalid);
            }
        } else if let Some(theme) = get("theme") {
            // Theme picker links: `about:settings?theme=dark`.
            match ThemeId::parse(theme) {
                Some(t) => next.theme = t,
                None => return Some(Request::Invalid),
            }
        } else {
            return Some(Request::Invalid);
        }
        Some(Request::Update(next))
    }
}

/// `about:settings` with a query string (what the bridge handles).
pub fn is_settings_query(url: &Url) -> bool {
    url.scheme() == "about" && url.path() == "settings" && url.query().is_some()
}

/// Name of the hidden field carrying the settings revision a section form
/// was rendered from (`internal::Pages::settings_revision`).
pub const REVISION_FIELD: &str = "rev";

/// Whether `url` is a section form rendered from other settings than
/// revision `current` (another tab changed them since, or the field is
/// missing). Applying it would write the old values of its fields back, so
/// the bridge re-renders the page instead. Theme links and actions carry
/// no field values and are never stale.
pub fn is_stale_form(url: &Url, current: u64) -> bool {
    let mut section = false;
    let mut revision = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "section" => section = true,
            REVISION_FIELD => revision = value.parse::<u64>().ok(),
            _ => {}
        }
    }
    section && revision != Some(current)
}

/// A tab to open again at the next start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedTab {
    pub url: Url,
    /// Who opened the page: loading it again is still their request, never
    /// the user's.
    pub initiator: Initiator,
    /// The restrictions of a tab a sandboxed frame opened.
    pub sandbox: Sandbox,
    /// Shown until it loads.
    pub title: String,
    pub pinned: bool,
    /// Its group's place in [`SavedSession::groups`].
    pub group: Option<usize>,
}

impl SavedTab {
    /// A page the user chose.
    pub fn of_user(url: Url) -> SavedTab {
        SavedTab {
            url,
            initiator: Initiator::Browser,
            sandbox: Sandbox::NONE,
            title: String::new(),
            pinned: false,
            group: None,
        }
    }

    fn to_line(&self) -> String {
        let initiator = match &self.initiator {
            Initiator::Browser => "user".to_owned(),
            Initiator::LocalFile => "file".to_owned(),
            Initiator::Origin(origin) => origin.ascii_serialization(),
        };
        let sandbox = self.sandbox.bits();
        let title = self.title.replace(['\t', '\r', '\n'], " ");
        // (Older versions know of no group; pinned tabs have none.)
        let more = match self.group {
            _ if self.pinned => "\tpinned".to_owned(),
            Some(n) => format!("\t\t{n}"),
            None => String::new(),
        };
        format!("tab\t{}\t{initiator}\t{sandbox}\t{title}{more}\n", self.url)
    }

    /// The fields after `tab`. (Lines without an initiator are from before
    /// it was saved.)
    fn parse(fields: &str) -> Option<SavedTab> {
        let mut fields = fields.split('\t');
        let url = Url::parse(fields.next()?).ok()?;
        let initiator = match fields.next() {
            None | Some("user") => Initiator::Browser,
            Some("file") => Initiator::LocalFile,
            Some(origin) => Initiator::Origin(parse_origin(origin).into()),
        };
        let bits = fields.next().map_or(Ok(0), str::parse).ok()?;
        Some(SavedTab {
            url,
            initiator,
            sandbox: Sandbox::from_bits(bits),
            title: fields.next().unwrap_or_default().to_owned(),
            pinned: fields.next() == Some("pinned"),
            group: fields.next().and_then(|n| n.parse().ok()),
        })
    }
}

/// A group of tabs to open again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedGroup {
    pub name: String,
    pub color: GroupColor,
    pub folded: bool,
}

impl SavedGroup {
    fn to_line(&self) -> String {
        let name = self.name.replace(['\t', '\r', '\n'], " ");
        let color = self.color.label().to_lowercase();
        format!("group\t{color}\t{}\t{name}\n", u8::from(self.folded))
    }

    /// The fields after `group`.
    fn parse(fields: &str) -> SavedGroup {
        let mut fields = fields.split('\t');
        SavedGroup {
            color: fields
                .next()
                .and_then(GroupColor::parse)
                .unwrap_or_default(),
            folded: fields.next() == Some("1"),
            name: fields.next().unwrap_or_default().to_owned(),
        }
    }
}

/// The tabs open at exit (`%APPDATA%\Lumen\session.tsv`): `version\t1`,
/// `active\t<index>`, one `group\t<color>\t<folded>\t<name>` line per group,
/// then one `tab\t<url>\t<initiator>\t<sandbox>\t<title>\t[pinned]\t[<group>]`
/// line per tab in strip order. The initiator is `user`, `file` or an origin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedSession {
    pub tabs: Vec<SavedTab>,
    /// Index into `tabs` of the tab that was visible.
    pub active: usize,
    pub groups: Vec<SavedGroup>,
}

impl SavedSession {
    /// Tabs restored at most (a huge session must not stall startup; only one
    /// of each window loads).
    pub const MAX_TABS: usize = 1000;

    /// `%APPDATA%\Lumen\session.tsv`, or `None` without `APPDATA`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("session.tsv"))
    }
}

/// The windows of [`SavedSession`]s, in one file: a `window` line, then the
/// window's lines. (Files from before several were saved have none.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedWindows {
    pub windows: Vec<SavedSession>,
    /// Written while Lumen runs (an `open` line): whoever reads that did not
    /// see it end properly.
    pub running: bool,
}

/// A file of [`SavedWindows`] (`crate::backups` has them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedFile {
    pub saved: SavedWindows,
    /// The run of Lumen it is from; empty in files of older versions.
    pub id: String,
    /// When it was written (Unix seconds; 0 in files of older versions).
    pub at: u64,
    /// Nothing of it is missing.
    pub whole: bool,
}

impl SavedFile {
    /// Read `text`. Invalid tabs are skipped, `active` is clamped to the tabs
    /// read.
    pub fn parse(text: &str) -> SavedFile {
        let mut file = SavedFile::default();
        let saved = &mut file.saved;
        let mut window = SavedSession::default();
        let (mut tabs, mut lines) = (0, 0);
        for line in text.lines() {
            let (key, value) = line.split_once('\t').unwrap_or((line, ""));
            match key {
                // (Files without a session have no end, either.)
                "version" => file.whole = true,
                "session" => {
                    file.id = value.trim().to_owned();
                    file.whole = false;
                }
                "saved" => file.at = value.trim().parse().unwrap_or(0),
                "end" => file.whole = value.parse() == Ok(lines),
                "open" => saved.running = value.trim() == "1",
                "window" => saved.push(std::mem::take(&mut window)),
                "active" => window.active = value.trim().parse().unwrap_or(0),
                "group" => window.groups.push(SavedGroup::parse(value)),
                "tab" => {
                    lines += 1;
                    if tabs < SavedSession::MAX_TABS {
                        window.tabs.extend(SavedTab::parse(value));
                        tabs += 1;
                    }
                }
                _ => {}
            }
        }
        saved.push(window);
        file
    }
}

impl SavedWindows {
    /// Windows restored at most.
    const MAX_WINDOWS: usize = 20;

    fn push(&mut self, mut window: SavedSession) {
        if !window.tabs.is_empty() && self.windows.len() < SavedWindows::MAX_WINDOWS {
            window.active = window.active.min(window.tabs.len() - 1);
            self.windows.push(window);
        }
    }

    /// The file of the run `id`, written at `at`.
    pub fn to_text(&self, id: &str, at: u64) -> String {
        let running = u8::from(self.running);
        let mut text = format!("version\t{VERSION}\nsession\t{id}\nsaved\t{at}\nopen\t{running}\n");
        for window in &self.windows {
            text.push_str(&format!("window\nactive\t{}\n", window.active));
            text.extend(window.groups.iter().map(SavedGroup::to_line));
            text.extend(window.tabs.iter().map(SavedTab::to_line));
        }
        let tabs: usize = self.windows.iter().map(|w| w.tabs.len()).sum();
        text.push_str(&format!("end\t{tabs}\n"));
        text
    }

    /// How many tabs there are, without empty ones.
    pub fn tab_count(&self) -> usize {
        let tabs = self.windows.iter().flat_map(|w| &w.tabs);
        tabs.filter(|t| t.url.as_str() != crate::omnibox::NEW_TAB_URL)
            .count()
    }

    /// Whether there is more in it than empty tabs.
    pub fn worth_restoring(&self) -> bool {
        self.tab_count() > 0
    }
}

/// The `sessionStorage` of the tabs open at exit, next to their list
/// ([`SavedSession`]). It is on disk only while Lumen is not running, and only
/// if the next start opens the tabs again.
pub struct SavedStorage;

impl SavedStorage {
    const MAGIC: &[u8] = b"LUMENSS1";

    /// `%APPDATA%\Lumen\session-storage.bin`, or `None` without `APPDATA`.
    pub fn default_path() -> Option<PathBuf> {
        Some(SavedSession::default_path()?.with_file_name("session-storage.bin"))
    }

    /// Read what is in `path` and delete it; empty when missing or damaged.
    pub fn take(path: &Path) -> Vec<SessionStorage> {
        let bytes = std::fs::read(path).unwrap_or_default();
        SavedStorage::remove(path);
        let Some(mut rest) = bytes.strip_prefix(SavedStorage::MAGIC) else {
            return Vec::new();
        };
        let mut storages = Vec::new();
        while !rest.is_empty() {
            match SessionStorage::decode(&mut rest) {
                Some(storage) => storages.push(storage),
                None => return Vec::new(),
            }
        }
        storages
    }

    pub fn remove(path: &Path) {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("lumen: session storage: {e}");
        }
    }

    /// Write `storages` (nothing when all are empty) atomically.
    pub fn save(path: &Path, storages: &[SessionStorage]) -> std::io::Result<()> {
        if storages.iter().all(SessionStorage::is_empty) {
            SavedStorage::remove(path);
            return Ok(());
        }
        let mut bytes = SavedStorage::MAGIC.to_vec();
        for storage in storages {
            storage.encode(&mut bytes);
        }
        write_atomic(path, bytes)
    }
}

/// `path.tmp` then rename over `path` (creating the directory).
pub(crate) fn write_atomic(path: &Path, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let text = text.as_ref();
    if let Err(e) = std::fs::write(&tmp, text) {
        // (Made only when it is not there, which is once.)
        let dir = path
            .parent()
            .filter(|_| e.kind() == std::io::ErrorKind::NotFound);
        std::fs::create_dir_all(dir.ok_or(e)?)?;
        std::fs::write(&tmp, text)?;
    }
    std::fs::rename(&tmp, path)
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim() {
        "true" | "on" | "1" => Some(true),
        "false" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// An integer clamped to `min..=max`; `None` when `v` is not one.
fn parse_num<T>(v: &str, min: T, max: T) -> Option<T>
where
    T: TryFrom<i64> + Into<i64> + Copy,
{
    let n: i64 = v.trim().parse().ok()?;
    T::try_from(n.clamp(min.into(), max.into())).ok()
}

/// A startup page as stored: an absolute `http(s)`/`file`/`about` URL.
fn valid_page(v: &str) -> Option<String> {
    let url = Url::parse(v.trim()).ok()?;
    matches!(url.scheme(), "http" | "https" | "file" | "about").then(|| url.to_string())
}

/// A startup page typed on the settings page: URL-looking input gets a
/// scheme like the omnibox would add; searches are not pages.
fn page_from_input(v: &str) -> Option<String> {
    let v = v.trim();
    valid_page(v).or_else(|| valid_page(crate::omnibox::input_url(v)?.as_str()))
}

/// A usable custom search template: an `http(s)` URL containing `%s`.
fn valid_template(v: &str) -> Option<&str> {
    let v = v.trim();
    let ok = v.len() <= MAX_TEMPLATE
        && v.contains("%s")
        && !v.contains(['\t', '\r', '\n'])
        && Url::parse(&v.replace("%s", "q")).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    ok.then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lumen-settings-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("Lumen").join("settings.tsv")
    }

    fn everything_changed() -> Settings {
        Settings {
            theme: ThemeId::Midnight,
            page_zoom: 150,
            show_bookmarks_bar: true,
            dark_pages: DarkPages::Always,
            startup: Startup::Pages,
            startup_pages: vec!["https://a.test/".into(), "about:bookmarks".into()],
            search: SearchEngine::Custom,
            search_custom: "https://s.test/find?x=1&q=%s".into(),
            javascript: false,
            block_third_party_cookies: true,
            do_not_track: true,
            block_ads: false,
            global_privacy_control: true,
            answer_cookie_windows: false,
            download_pdfs: true,
            download_folder: "D:\\files".into(),
            ask_download: true,
            proxy: ProxyChoice::Manual,
            proxy_server: "socks5://p.test:1080".into(),
            proxy_script: "https://p.test/p.pac".into(),
            dns: DnsChoice::Automatic,
            dns_server: "https://d.test/q{?dns}".into(),
            check_spelling: false,
            spelling_languages: vec!["de-DE".into(), "sv".into()],
            save_passwords: false,
            save_addresses: false,
            max_live_tabs: 7,
            discard_after_minutes: 0,
            throttle_background: false,
            hardware_video: false,
            tools_place: ToolsPlace::Bottom,
            tools_width: 640,
            tools_height: 320,
            unknown: vec![("future_key".into(), "value\twith tab".into())],
        }
    }

    #[test]
    fn saved_session_storage_is_read_once() {
        let path = temp_path("session-storage");
        let full = SessionStorage::default();
        full.write("https://a.test", |a| a.set("k", "wert \u{1f600}").unwrap());
        SavedStorage::save(&path, &[SessionStorage::default(), full]).unwrap();
        let read = SavedStorage::take(&path);
        assert_eq!(read.len(), 2);
        assert!(read[0].is_empty());
        let value = read[1].read("https://a.test", |a| a.get("k").map(str::to_owned));
        assert_eq!(value.as_deref(), Some("wert \u{1f600}"));
        assert!(!path.exists());
        // Nothing to keep: no file. A damaged one counts as none.
        SavedStorage::save(&path, &[SessionStorage::default()]).unwrap();
        assert!(!path.exists());
        SavedStorage::save(&path, &read).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.pop();
        std::fs::write(&path, bytes).unwrap();
        assert!(SavedStorage::take(&path).is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn defaults_match_phase_3_behaviour() {
        let s = Settings::default();
        let engine = Prefs {
            ask_when_slow: true,
            hardware_video: s.hardware_video,
            answer_cookie_windows: true,
            block_ads: true,
            ..Prefs::default()
        };
        assert_eq!(s.engine_prefs(), engine);
        assert_eq!(s.discard_policy(), (Live::Memory, Duration::MAX));
        assert_eq!(s.zoom_factor(), 1.0);
        assert_eq!(
            s.search_template(),
            "https://html.duckduckgo.com/html/?q=%s"
        );
    }

    #[test]
    fn round_trip_every_field() {
        let path = temp_path("round");
        let s = everything_changed();
        s.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("version\t2\n"), "{text}");
        assert_eq!(
            text.matches("startup_page\t").count(),
            2,
            "lists repeat the key"
        );
        assert!(!path.with_extension("tsv.tmp").exists());
        assert_eq!(Settings::load(Some(&path)), s);
        // Saving again is stable.
        Settings::load(Some(&path)).save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn missing_file_gives_defaults() {
        assert_eq!(Settings::load(None), Settings::default());
        let path = temp_path("missing");
        assert_eq!(Settings::load(Some(&path)), Settings::default());
    }

    #[test]
    fn newer_version_and_unknown_keys_survive() {
        let text = "version\t7\ntheme\tdark\nsidebar\tleft\npage_zoom\t125\nsidebar\tright\n\
                    profiles\t\n";
        let s = Settings::parse(text);
        assert_eq!(s.theme, ThemeId::Dark);
        assert_eq!(s.page_zoom, 125);
        assert_eq!(
            s.unknown,
            vec![
                ("sidebar".to_owned(), "left".to_owned()),
                ("sidebar".to_owned(), "right".to_owned()),
                ("profiles".to_owned(), String::new()),
            ]
        );
        let again = Settings::parse(&s.to_tsv());
        assert_eq!(again, s);
        assert!(s.to_tsv().contains("sidebar\tleft\nsidebar\tright\n"));
    }

    #[test]
    fn the_old_defaults_for_hidden_tabs_were_nobodys_choice() {
        let live = |text: &str| {
            let s = Settings::parse(text);
            (s.max_live_tabs, s.discard_after_minutes)
        };
        let old = "version\t1\nmax_live_tabs\t3\ndiscard_after_minutes\t10\n";
        assert_eq!(live(old), (0, 0));
        assert_eq!(live(&old.replace("\t3", "\t5")), (5, 10));
        assert_eq!(live(&old.replace("version\t1", "version\t2")), (3, 10));
    }

    #[test]
    fn bad_values_reset_only_their_key() {
        let text = "version\t1\r\ntheme\tneon\njavascript\tfalse\npage_zoom\tbig\n\
                    max_live_tabs\t99\ndiscard_after_minutes\t-5\nsearch\taltavista\n\
                    search_custom\tnot a url %s\nstartup\tsometimes\ndo_not_track\tyes\n\
                    show_bookmarks_bar\ttrue\nstartup_page\tjavascript:alert(1)\n\
                    startup_page\thttps://ok.test/\n";
        let s = Settings::parse(text);
        let d = Settings::default();
        assert_eq!(s.theme, d.theme);
        assert!(!s.javascript, "valid keys keep their value");
        assert_eq!(s.page_zoom, d.page_zoom);
        assert_eq!(s.max_live_tabs, LIVE_TABS_MAX, "clamped");
        assert_eq!(s.discard_after_minutes, 0, "clamped");
        assert_eq!(s.search, d.search);
        assert_eq!(s.search_custom, d.search_custom);
        assert_eq!(s.startup, d.startup);
        assert_eq!(s.do_not_track, d.do_not_track);
        assert!(s.show_bookmarks_bar);
        assert_eq!(s.startup_pages, vec!["https://ok.test/".to_owned()]);
        assert!(s.unknown.is_empty());
    }

    #[test]
    fn search_templates() {
        let mut s = Settings::default();
        for engine in SearchEngine::ALL {
            s.search = engine;
            assert!(s.search_template().contains("%s"), "{engine:?}");
        }
        s.search = SearchEngine::Custom;
        assert_eq!(
            s.search_template(),
            SearchEngine::DuckDuckGoHtml.template().unwrap()
        );
        s.search_custom = "https://s.test/?q=%s".into();
        assert_eq!(s.search_template(), "https://s.test/?q=%s");
        s.search_custom = "ftp://s.test/%s".into();
        assert_eq!(
            s.search_template(),
            SearchEngine::DuckDuckGoHtml.template().unwrap()
        );
    }

    fn req(url: &str, current: &Settings) -> Option<Request> {
        Request::parse(&u(url), current)
    }

    fn updated(url: &str, current: &Settings) -> Settings {
        match req(url, current) {
            Some(Request::Update(s)) => s,
            other => panic!("{url}: {other:?}"),
        }
    }

    #[test]
    fn form_appearance() {
        let d = Settings::default();
        let s = updated(
            "about:settings?section=appearance&theme=ocean&page_zoom=125&show_bookmarks_bar=on",
            &d,
        );
        assert_eq!(
            (s.theme, s.page_zoom, s.show_bookmarks_bar),
            (ThemeId::Ocean, 125, true)
        );
        // Absent checkbox = off; out-of-range zoom clamped; bad theme kept.
        let s2 = updated(
            "about:settings?section=appearance&theme=neon&page_zoom=9000",
            &s,
        );
        assert_eq!(
            (s2.theme, s2.page_zoom, s2.show_bookmarks_bar),
            (ThemeId::Ocean, 500, false)
        );
        // Theme links.
        assert_eq!(
            updated("about:settings?theme=dark", &d).theme,
            ThemeId::Dark
        );
        assert_eq!(req("about:settings?theme=neon", &d), Some(Request::Invalid));
    }

    #[test]
    fn form_startup() {
        let d = Settings::default();
        let s = updated(
            "about:settings?section=startup&startup=pages&startup_page=example.com\
             &startup_page=&startup_page=https%3A%2F%2Fb.test%2Fx&startup_page=two+words\
             &startup_page=example.com",
            &d,
        );
        assert_eq!(s.startup, Startup::Pages);
        assert_eq!(
            s.startup_pages,
            vec![
                "https://example.com/".to_owned(),
                "https://b.test/x".to_owned()
            ]
        );
        let s = updated("about:settings?section=startup&startup=continue", &s);
        assert_eq!(s.startup, Startup::Continue);
        assert!(s.startup_pages.is_empty());
    }

    #[test]
    fn form_search() {
        let d = Settings::default();
        let s = updated(
            "about:settings?section=search&search=google&search_custom=",
            &d,
        );
        assert_eq!(s.search, SearchEngine::Google);
        let s = updated(
            "about:settings?section=search&search=custom&search_custom=https%3A%2F%2Fs.test%2F%3Fq%3D%25s",
            &s,
        );
        assert_eq!(s.search, SearchEngine::Custom);
        assert_eq!(s.search_template(), "https://s.test/?q=%s");
        // An invalid template is not stored.
        let s = updated(
            "about:settings?section=search&search=custom&search_custom=nope",
            &s,
        );
        assert_eq!(s.search_custom, "https://s.test/?q=%s");
    }

    #[test]
    fn form_privacy_javascript_performance() {
        let d = Settings::default();
        let s = updated(
            "about:settings?section=privacy&block_third_party_cookies=on&global_privacy_control=on",
            &d,
        );
        assert!(s.block_third_party_cookies && s.global_privacy_control && !s.do_not_track);
        let s = updated("about:settings?section=privacy&do_not_track=on", &s);
        assert!(!s.block_third_party_cookies && !s.global_privacy_control && s.do_not_track);
        assert!(!s.download_pdfs);
        let s = updated("about:settings?section=privacy&download_pdfs=on", &s);
        assert!(s.download_pdfs && s.engine_prefs().download_pdfs && !s.do_not_track);

        let s = updated("about:settings?section=javascript", &d);
        assert!(!s.javascript);
        assert!(!s.engine_prefs().javascript);
        let s = updated("about:settings?section=javascript&javascript=on", &s);
        assert!(s.javascript);

        let s = updated(
            "about:settings?section=performance&max_live_tabs=5&discard_after_minutes=0",
            &d,
        );
        assert_eq!(s.discard_policy(), (Live::AtMost(5), Duration::MAX));
        assert!(!s.throttle_background);
        let s = updated(
            "about:settings?section=performance&max_live_tabs=0&discard_after_minutes=30&throttle_background=on",
            &s,
        );
        assert_eq!(
            s.discard_policy(),
            (Live::Memory, Duration::from_secs(1800))
        );
        assert!(s.throttle_background);
    }

    #[test]
    fn stale_forms() {
        let form = |q: &str| u(&format!("about:settings?section=privacy{q}"));
        assert!(!is_stale_form(&form("&rev=7"), 7));
        assert!(is_stale_form(&form("&rev=6"), 7), "older");
        assert!(is_stale_form(&form("&rev=8"), 7), "not rendered by us");
        assert!(is_stale_form(&form(""), 7), "missing");
        assert!(is_stale_form(&form("&rev=x"), 7), "garbage");
        // The revision field does not disturb the section's own fields.
        let Some(Request::Update(s)) =
            Request::parse(&form("&rev=7&do_not_track=on"), &Settings::default())
        else {
            panic!("update");
        };
        assert!(s.do_not_track && s.unknown.is_empty());
        // Links and actions carry no values: never stale.
        assert!(!is_stale_form(&u("about:settings?theme=dark"), 7));
        assert!(!is_stale_form(
            &u("about:settings?action=clear&what=cache"),
            7
        ));
    }

    #[test]
    fn actions_and_invalid_queries() {
        let d = Settings::default();
        assert_eq!(
            req("about:settings?action=clear&what=history,cookies", &d),
            Some(Request::Clear(ClearData {
                history: true,
                cookies: true,
                ..ClearData::default()
            }))
        );
        assert_eq!(
            req("about:settings?action=clear&what=cache&what=history", &d),
            Some(Request::Clear(ClearData {
                history: true,
                cache: true,
                ..ClearData::default()
            }))
        );
        assert_eq!(
            req("about:settings?action=clear&what=sites", &d),
            Some(Request::Clear(ClearData {
                sites: true,
                ..ClearData::default()
            }))
        );
        {
            use lumen_common::permissions::{PermissionName, Setting};
            assert_eq!(
                req(
                    "about:settings?action=site&origin=https%3A%2F%2Fa.test&geolocation=block&notifications=allow&camera=ask&bogus=allow&microphone=maybe",
                    &d
                ),
                Some(Request::Site {
                    origin: "https://a.test".into(),
                    settings: vec![
                        (PermissionName::Geolocation, Setting::Block),
                        (PermissionName::Notifications, Setting::Allow),
                        (PermissionName::Camera, Setting::Ask),
                    ],
                })
            );
            assert_eq!(
                req("about:settings?action=site-reset&origin=https://a.test", &d),
                Some(Request::SiteReset("https://a.test".into()))
            );
            assert_eq!(
                req("about:settings?action=site-reset", &d),
                Some(Request::Invalid)
            );
        }
        assert_eq!(
            req("about:settings?action=clear&what=downloads", &d),
            Some(Request::Clear(ClearData {
                downloads: true,
                ..ClearData::default()
            }))
        );
        assert_eq!(
            req("about:settings?action=refresh", &d),
            Some(Request::Refresh)
        );
        assert_eq!(
            req("about:settings?action=format", &d),
            Some(Request::Invalid)
        );
        assert_eq!(
            req("about:settings?section=nope", &d),
            Some(Request::Invalid)
        );
        assert_eq!(req("about:settings?x=1", &d), Some(Request::Invalid));
        assert_eq!(req("about:settings", &d), None);
        assert_eq!(req("about:bookmarks?theme=dark", &d), None);
        assert_eq!(req("https://evil.test/settings?theme=dark", &d), None);
    }

    #[test]
    fn session_round_trip() {
        let u = |s: &str| Url::parse(s).unwrap();
        let session = SavedSession {
            tabs: vec![
                SavedTab::of_user(u("https://a.test/")),
                SavedTab::of_user(u("about:settings")),
                SavedTab {
                    url: u("https://b.test/x?y=1#z"),
                    initiator: Initiator::of(&u("https://evil.test:8443/")),
                    sandbox: Sandbox::parse("allow-scripts allow-popups"),
                    title: "B".to_owned(),
                    pinned: true,
                    group: None,
                },
                SavedTab {
                    url: u("file:///C:/b.html"),
                    initiator: Initiator::LocalFile,
                    sandbox: Sandbox::NONE,
                    title: String::new(),
                    pinned: false,
                    group: Some(1),
                },
            ],
            active: 2,
            groups: vec![
                SavedGroup {
                    name: String::new(),
                    color: GroupColor::Grey,
                    folded: false,
                },
                SavedGroup {
                    name: "Trip to Rome".to_owned(),
                    color: GroupColor::Cyan,
                    folded: true,
                },
            ],
        };
        let saved = SavedWindows {
            windows: vec![session.clone(), session.clone()],
            running: true,
        };
        let text = saved.to_text("17-4", 99);
        let file = SavedFile {
            saved,
            id: "17-4".to_owned(),
            at: 99,
            whole: true,
        };
        assert_eq!(SavedFile::parse(&text), file);
        // Cut off anywhere, it says so.
        for end in 30..text.len() - 1 {
            assert!(!SavedFile::parse(&text[..end]).whole, "{end}");
        }
        // One without windows: bad lines skipped, active clamped.
        let text = "version\t1\nactive\t9\ntab\tnot a url\ntab\thttps://b.test/\tuser\tx\ntab\thttps://c.test/\n";
        let file = SavedFile::parse(text);
        assert!(file.whole);
        assert_eq!(
            file.saved,
            SavedWindows {
                windows: vec![SavedSession {
                    tabs: vec![SavedTab::of_user(u("https://c.test/"))],
                    ..SavedSession::default()
                }],
                running: false,
            }
        );
        // An opaque origin stays nobody's.
        let tabs = &SavedFile::parse("tab\thttps://c.test/\tnull\t0\n")
            .saved
            .windows[0]
            .tabs;
        assert!(matches!(&tabs[0].initiator, Initiator::Origin(o) if !o.is_tuple()));
    }
}
