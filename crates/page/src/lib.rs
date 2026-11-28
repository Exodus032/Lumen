//! # lumen-page (WP7) — the per-tab engine
//!
//! [`PageSpawner`] implements [`lumen_common::msg::TabSpawner`]: every live
//! tab gets one named thread (`tab-<id>`) that owns that tab's document state
//! and runs the whole pipeline (see `PLAN.md` §1.1 and WP7):
//!
//! ```text
//! Navigate ─▶ fetch ─▶ parse (by MIME) ─▶ stylesheets + @import (≤6 parallel)
//!          ─▶ style ─▶ layout ─▶ display list ─▶ FrameReady
//!          ─▶ <img> fetch + decode (≤6 parallel) ─▶ relayout ─▶ FrameReady ─▶ LoadFinished
//! ```
//!
//! Events follow the order documented on [`EngineEvent`]. Additional
//! behaviour decided here (not spelled out by the contract):
//!
//! * **Stop / superseded loads** end with
//!   `LoadFailed { error: Error::Cancelled }` and **no** error page (the
//!   shell keeps showing the last frame). Loads interrupted by `Shutdown` or
//!   by dropping the command sender emit nothing more.
//! * Commands are noticed between pipeline stages and while subresource
//!   fetches run (the tab thread polls its channel while helper threads
//!   fetch); in-flight requests finish but their results are ignored.
//! * `Resize`/`SetVisible` arriving mid-load take effect immediately; input
//!   arriving mid-load is processed once the load settles.
//! * A panic anywhere in the pipeline becomes `LoadFailed` (if a load was in
//!   flight) plus a "this tab crashed" frame built directly from the
//!   [`lumen_common::text::TextSystem`], so it works even when the style or
//!   layout engine is the thing that panicked. The tab thread survives.
//! * Before the first `Resize` the viewport is 1024×768 CSS px.
//!
//! Memory: after a frame the engine keeps only the `Document`, the author
//! stylesheet `Arc`s (needed to restyle on resize), the `StyleMap`, the
//! `LayoutTree` and the `ImageMap`. Response bodies are dropped right after
//! parsing/decoding, and the display list is handed to the shell without the
//! engine keeping a reference (it is rebuilt from the layout tree when
//! needed, e.g. on `SetVisible(true)`).

#![forbid(unsafe_code)]

mod docs;
mod engine;
mod input;
mod pipeline;

use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use lumen_common::EngineServices;
use lumen_common::msg::{EngineCommand, EventSink, TabId, TabSpawner};

/// Stack reserved for each tab thread. Parsing, styling and layout recurse
/// over the DOM, and a stack overflow aborts the whole process (it cannot be
/// caught like a panic), so reserve generously: this is address space, only
/// the pages actually touched are committed (RAM).
const TAB_STACK_SIZE: usize = 16 * 1024 * 1024;

/// Spawns one engine thread per live tab, all sharing `services`.
#[derive(Clone, Debug)]
pub struct PageSpawner {
    services: EngineServices,
}

impl PageSpawner {
    /// A spawner whose tabs share the given process-wide services.
    pub fn new(services: EngineServices) -> PageSpawner {
        PageSpawner { services }
    }
}

impl TabSpawner for PageSpawner {
    /// Starts thread `tab-<id>`. The thread ends after replying
    /// [`lumen_common::msg::EngineEvent::Exited`] to `Shutdown`, or silently
    /// when the returned sender is dropped.
    fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand> {
        let (tx, rx) = mpsc::channel::<EngineCommand>();
        let engine = engine::Engine::new(self.services.clone(), tab, sink, rx);
        std::thread::Builder::new()
            .name(format!("tab-{}", tab.0))
            .stack_size(TAB_STACK_SIZE)
            .spawn(move || engine.run())
            .expect("failed to spawn tab thread");
        tx
    }
}
