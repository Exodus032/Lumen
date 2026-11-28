//! # lumen-shell (WP8) — browser UI and integration
//!
//! Window (winit + softbuffer), self-drawn chrome (tab strip, toolbar,
//! omnibox, status bubble), per-tab session history, global history, tab
//! lifecycle and discarding. Talks to engines only through `lumen_common::msg`.
//! See `PLAN.md` WP8.
//!
//! Modules:
//! - `omnibox`  — input → URL/search classification, single-line editing model.
//! - `session`  — per-tab back/forward list.
//! - `history`  — global history (`%APPDATA%\Lumen\history.tsv`), autocomplete.
//! - `internal` — `about:settings`/`about:bookmarks`, bookmark store, import status.
//! - `discard`  — live-engine cap / hidden-timeout policy.
//! - `tabs`     — tab model + engine lifecycle (window-free, testable).
//! - `chrome`   — chrome geometry, hit testing, display lists.
//! - `app`      — winit `ApplicationHandler`, input, shortcuts, drawing.

#![forbid(unsafe_code)]

mod app;
mod chrome;
mod clipboard;
mod discard;
pub mod history;
pub mod internal;
mod omnibox;
mod session;
mod tabs;

use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_common::display::Rasterizer;
use lumen_common::msg::TabSpawner;

/// Everything the shell needs, built by `main`.
pub struct ShellDeps {
    /// Global history, shared with the engine's `:visited` lookup.
    pub visited: Arc<std::sync::Mutex<history::GlobalHistory>>,
    /// The concrete fetcher, so cookie imports can be persisted.
    pub fetcher: Arc<lumen_net::NetFetcher>,
    /// Internal pages (`about:settings`, `about:bookmarks`), wrapping the
    /// fetcher the engines use.
    pub pages: Arc<internal::Pages>,
    /// Shared engine services; the shell uses `services.text` for chrome text.
    pub services: EngineServices,
    pub spawner: Arc<dyn TabSpawner>,
    /// Rasterizes the page area.
    pub rasterizer: Arc<dyn Rasterizer>,
    /// A separate instance for the chrome strip and status bubble, so each
    /// rasterizer's scratch buffer keeps a stable size between frames instead
    /// of being reallocated for every differently sized target.
    pub chrome_rasterizer: Arc<dyn Rasterizer>,
}

/// Run the browser until the window closes. `start_urls` are the command-line
/// arguments: URLs or omnibox-style input, each opened in a tab (the first
/// active), plus the option `--size=WxH` (initial window size in CSS px).
pub fn run(deps: ShellDeps, start_urls: Vec<String>) -> lumen_common::Result<()> {
    app::run(deps, start_urls)
}
