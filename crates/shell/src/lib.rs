//! # lumen-shell (WP8) — browser UI and integration
//!
//! Window (winit + softbuffer), self-drawn chrome (tab strip, toolbar,
//! omnibox, status bubble), per-tab session history, global history, tab
//! lifecycle and discarding. Talks to engines only through `lumen_common::msg`.
//! See `PLAN.md` WP8.
//!
//! Modules:
//! - `omnibox`  — input → URL/search classification, single-line editing model.
//! - `keys`     — key routing (shortcut / omnibox / dialog / popup / page), DOM keys.
//! - `dialog`   — tab-modal `alert`/`confirm`/`prompt` (and "Resend form data?") state.
//! - `session`  — per-tab back/forward list (with kept POST bodies).
//! - `history`  — global history (`%APPDATA%\Lumen\history.tsv`), autocomplete,
//!   the `:visited` set.
//! - `internal` — `about:settings`/`about:bookmarks`, bookmark store, import status.
//! - `isolate`  — decoders of untrusted data in processes without rights.
//! - `discard`  — live-engine cap / hidden-timeout policy.
//! - `caret`    — text-control caret blinking and its pixel overlay.
//! - `popup`    — `<select>` drop-down list state and geometry.
//! - `bubble`   — constraint-validation bubble timeout.
//! - `autofill` — autocomplete entries, saved passwords (DPAPI), the
//!   suggestion list and "Save password?" bubble models.
//! - `address_bubble` — the "Save address?" bubble's model and layout.
//! - `credits`  — `about:credits`: the free software in Lumen and its licences.
//! - `clipboard` — system clipboard (copy, paste on a helper thread).
//! - `tabs`     — tab model + engine lifecycle (window-free, testable).
//! - `chrome`   — chrome geometry, hit testing, display lists (incl. dialogs,
//!   select lists, validation bubbles, IME preedit).
//! - `app`      — winit `ApplicationHandler`, input, IME, shortcuts, drawing;
//!   phase 4 splits it by owner: `app_frame` (window frame glue),
//!   `app_settings` (live settings, the `about:settings` bridge) and
//!   `app_windows` (the `Browser` owning every window, profiles, incognito).
//! - `frame`    — frameless window: caption buttons, hit regions (phase 4).
//! - `theme`    — chrome themes and palettes (phase 4).
//! - `settings` — user settings and `settings.tsv` (phase 4).
//! - `menus`    — what the toolbar, tab, omnibox and site menus offer.
//! - `tools`    — the developer tools' page and its line to the tab (F12).
//! - `newtab`   — the themed `about:newtab` page (phase 4).
//! - `sys`      — the shell's only `unsafe` code: Win32 calls (phase 4).

// `unsafe` is denied everywhere except the `sys` module (PLAN.md §10.2).
#![deny(unsafe_code)]

mod a11y;
mod address_bubble;
pub mod addresses;
mod app;
pub mod autofill;
mod automation;
mod bubble;
mod caret;
mod certificate;
mod chrome;
pub mod clipboard;
mod context_menu;
mod credits;
mod damage;
mod dialog;
mod discard;
mod downloads;
mod external;
mod files;
mod find;
mod footprint;
mod frame;
pub mod history;
pub mod icons;
pub mod internal;
pub mod isolate;
mod keys;
mod last_picture;
mod listing;
mod menus;
mod newtab;
mod omnibox;
pub mod passwords_csv;
mod pdf_out;
pub mod permissions;
mod picker;
mod picture;
mod popup;
mod preview;
mod print;
pub mod proxy;
pub mod secure_dns;
mod session;
pub mod settings;
mod share;
pub mod site_processes;
mod suggest;
#[allow(unsafe_code)]
mod sys;
pub mod tabs;
pub mod theme;
pub mod tools;
mod zoom;

use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_common::display::Rasterizer;
use lumen_common::msg::TabSpawner;

/// Everything the shell needs, built by `main`.
pub struct ShellDeps {
    /// User settings, loaded by `main` (it needs them to build the engine
    /// services: `services.prefs` starts as `settings.engine_prefs()`).
    pub settings: settings::Settings,
    /// Global history; `main` hands its [`history::GlobalHistory::visited`]
    /// set to the engines as `services.visited`.
    pub history: history::GlobalHistory,
    /// The concrete fetcher, so cookie imports can be persisted.
    pub fetcher: Arc<lumen_net::NetFetcher>,
    /// Internal pages (`about:settings`, `about:bookmarks`), wrapping the
    /// fetcher the engines use.
    pub pages: Arc<internal::Pages>,
    /// Shared engine services; the shell uses `services.text` for chrome text.
    pub services: EngineServices,
    /// The media engine (`services.media`), kept concrete so the shell can
    /// install its frame waker.
    pub media: Arc<lumen_media::MediaEngine>,
    pub spawner: Arc<dyn TabSpawner>,
    /// The concrete script engine behind `services.script` ("Clear
    /// browsing data" clears its site storage); `None` without JavaScript.
    pub script: Option<Arc<lumen_script::ScriptEngine>>,
    /// Rasterizes the page area, the chrome, notices, dialogs and the status
    /// bubble (one scratch buffer, kept at the largest recent target size).
    pub rasterizer: Arc<dyn Rasterizer>,
}

/// What every process with pages needs from Windows.
fn tune_process() {
    sys::high_resolution_timers();
    // Date/time inputs use the OS user locale's formats, as Chrome does.
    if let Some(locale) = picker::os_date_locale() {
        lumen_common::datetime::set_locale(locale);
    }
}

/// Run the browser until the last window closes. `start_urls` are the command-line
/// arguments: URLs or omnibox-style input, each opened in a tab (the first
/// active), plus the option `--size=WxH` (initial window size in CSS px).
pub fn run(deps: ShellDeps, start_urls: Vec<String>) -> lumen_common::Result<()> {
    tune_process();
    app::run(deps, start_urls)
}
