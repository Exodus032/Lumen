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
//! - [`style`]   — [`style::ComputedStyle`], [`style::StyleMap`], [`style::StyleEngine`].
//! - [`text`]    — fonts/shaping/glyph contracts: [`text::TextSystem`].
//! - [`image`]   — [`image::DecodedImage`], [`image::ImageDecoder`].
//! - [`layout`]  — fragment tree [`layout::LayoutTree`] + [`layout::LayoutEngine`].
//! - [`display`] — [`display::DisplayList`], builder and [`display::Rasterizer`].
//! - [`script`]  — JavaScript: [`script::ScriptService`], [`script::ScriptContext`],
//!   [`script::ScriptHost`].
//! - [`msg`]     — shell ⇄ engine messages, [`msg::TabSpawner`], [`msg::EventSink`].
//! - [`fakes`]   — tiny deterministic implementations for unit tests.

#![forbid(unsafe_code)]

pub mod display;
pub mod dom;
pub mod error;
pub mod fakes;
pub mod geom;
pub mod image;
pub mod layout;
pub mod msg;
pub mod net;
pub mod script;
pub mod style;
pub mod text;

use std::sync::Arc;

pub use error::{Error, Result};
pub use geom::{EdgeSizes, Edges, Point, Rect, Size};
/// The one URL type used everywhere (WHATWG URL Standard, `url` crate).
pub use url::Url;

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
    /// JavaScript; `None` = disabled (pages parse with the scripting flag off
    /// and `<noscript>` renders).
    pub script: Option<Arc<dyn script::ScriptService>>,
    /// Global-history lookup for `:visited` (implemented by the shell).
    pub visited: Arc<dyn dom::VisitedLinks>,
}

impl std::fmt::Debug for EngineServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EngineServices { .. }")
    }
}
