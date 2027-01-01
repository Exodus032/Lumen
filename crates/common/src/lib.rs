//! # lumen-common — the frozen contract crate
//!
//! Every Lumen package talks to every other package **only** through the types
//! and traits in this crate. It is frozen after scaffolding: changes go through
//! the "Contract change requests" section of `PLAN.md` and are applied by Main.
//!
//! Pipeline (one engine thread per live tab, see `PLAN.md` §1):
//!
//! ```text
//!  Fetcher ──bytes──▶ HtmlParser ──Document──▶ StyleEngine ──StyleMap──▶ LayoutEngine
//!   (net)              (html)                   (css)                    (layout, uses TextSystem)
//!                                                                              │ LayoutTree
//!                                                                              ▼
//!  shell ◀──EngineEvent::FrameReady(Arc<DisplayList>)── page ◀── DisplayListBuilder (paint)
//!    │
//!    └─ Rasterizer (paint) + TextSystem (text) ──▶ softbuffer window
//! ```
//!
//! Module map:
//! - [`geom`]    — `Point`, `Size`, `Rect`, `Edges` (CSS px, f32).
//! - [`error`]   — the single shared [`Error`] type.
//! - [`net`]     — [`net::Request`], [`net::Response`], [`net::Fetcher`].
//! - [`dom`]     — arena DOM ([`dom::Document`], [`dom::NodeId`], mutation +
//!   change log, element state) + [`dom::HtmlParser`], [`dom::VisitedLinks`].
//! - [`forms`]   — form-control contract (phase 3): [`forms::InputType`],
//!   [`forms::ControlState`], [`forms::Validity`].
//! - [`datetime`] — date/time/color input values and editor formats.
//! - [`style`]   — [`style::ComputedStyle`], [`style::StyleMap`], [`style::StyleEngine`].
//! - [`text`]    — fonts/shaping/glyph contracts: [`text::TextSystem`].
//! - [`image`]   — [`image::DecodedImage`], [`image::ImageDecoder`].
//! - [`media`]   — media elements: [`media::VideoSurface`], [`media::MediaPlayer`],
//!   the process-wide [`media::MediaService`] and [`media::VideoMap`].
//! - [`tracks`]  — live media tracks behind `MediaStreamTrack`: producers,
//!   readers, frames and sound blocks.
//! - [`capture_use`] — which tabs hold a camera or microphone open or share
//!   the screen.
//! - [`display_capture`] — screen sharing between script and shell.
//! - [`layout`]  — fragment tree [`layout::LayoutTree`] + [`layout::LayoutEngine`].
//! - [`display`] — [`display::DisplayList`], builder and [`display::Rasterizer`].
//! - [`script`]  — JavaScript: [`script::ScriptService`], [`script::ScriptContext`],
//!   [`script::ScriptHost`].
//! - [`security`] — a document's origin, sandbox and permissions policy.
//! - [`csp`]     — content security policies ([`csp::Csp`]).
//! - [`msg`]     — shell ⇄ engine messages, [`msg::TabSpawner`], [`msg::EventSink`].
//! - [`web_storage`] — `localStorage` areas and the `sessionStorage` of a tab.
//! - [`farewell`] — what the process waits for as it quits.
//! - [`prefs`]   — run-time engine preferences ([`prefs::EnginePrefs`], phase 4).
//! - [`fakes`]   — tiny deterministic implementations for unit tests.

#![forbid(unsafe_code)]

pub mod a11y;
pub mod address;
pub mod autofill;
pub mod blocking;
pub mod canvas;
pub mod capture_use;
pub mod charset;
pub mod codecs;
pub mod consent;
pub mod corner;
pub mod csp;
pub mod dark;
pub mod datetime;
pub mod direction;
pub mod disk;
pub mod display;
pub mod display_capture;
pub mod dns;
pub mod dom;
pub mod embed;
pub mod envelope;
pub mod error;
pub mod external;
pub mod fakes;
pub mod farewell;
pub mod fetch;
pub mod filter;
pub mod flow;
pub mod forms;
pub mod frameset;
pub mod geom;
pub mod hash;
pub mod image;
pub mod inspect;
pub mod integrity;
pub mod jitter;
pub mod json;
pub mod layout;
pub mod lookup;
pub mod mathfont;
pub mod matrix;
pub mod media;
pub mod msg;
pub mod net;
pub mod net_error;
pub mod patience;
pub mod permissions;
pub mod planes;
pub mod prefs;
pub mod proxy_script;
pub mod queue;
pub mod rtc;
pub mod script;
pub mod security;
pub mod sha2;
pub mod shape;
pub mod shown;
pub mod sight;
pub mod site;
pub mod spelling;
pub mod stored;
pub mod style;
pub mod tally;
pub mod text;
pub mod text_rects;
pub mod timeline;
pub mod tracks;
pub mod trouble;
pub mod web_storage;
pub mod webvtt;
pub mod zoom;

use std::sync::Arc;

pub use error::{Error, Result};
pub use geom::{EdgeSizes, Edges, Point, Rect, Size};
/// The one URL type used everywhere (WHATWG URL Standard, `url` crate).
pub use url::{Origin, Url};

/// All engine-side services, shared by **every** tab of the process.
///
/// Sharing is deliberate and central to the low-RAM design: one font database
/// and glyph cache, one HTTP connection pool / cookie jar / memory cache, one
/// UA stylesheet. Every implementation must therefore be `Send + Sync` and use
/// interior mutability (e.g. `Mutex`) where it caches.
///
/// Built once by the shell (integration) in `main` and handed to the
/// [`msg::TabSpawner`] implementation (`lumen-page`).
#[derive(Clone)]
pub struct EngineServices {
    pub fetcher: Arc<dyn net::Fetcher>,
    pub html: Arc<dyn dom::HtmlParser>,
    pub style: Arc<dyn style::StyleEngine>,
    pub text: Arc<dyn text::TextSystem>,
    pub layout: Arc<dyn layout::LayoutEngine>,
    pub display: Arc<dyn display::DisplayListBuilder>,
    pub images: Arc<dyn image::ImageDecoder>,
    /// Canvas 2D surfaces and rasterizer (`<canvas>`, `OffscreenCanvas`);
    /// implemented by `lumen-paint`, [`fakes::NoCanvas`] in tests without
    /// canvas support.
    pub canvas: Arc<dyn canvas::CanvasService>,
    /// JavaScript; `None` = disabled (pages parse with the scripting flag off
    /// and `<noscript>` renders).
    pub script: Option<Arc<dyn script::ScriptService>>,
    /// Media decoding and playback (`<video>`/`<audio>`, MSE); implemented by
    /// `lumen-media`, [`fakes::NoMedia`] in tests without media support.
    pub media: Arc<dyn media::MediaService>,
    /// Global-history lookup for `:visited` (implemented by the shell).
    pub visited: Arc<dyn dom::VisitedLinks>,
    /// User preferences the engines honour (phase 4): JavaScript on/off per
    /// navigation (with `script: None` JavaScript stays off regardless),
    /// third-party cookies, DNT/GPC. Written by the shell's settings.
    pub prefs: Arc<prefs::EnginePrefs>,
}

impl std::fmt::Debug for EngineServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EngineServices { .. }")
    }
}
