//! # lumen-page (WP7, P2-Page) — the per-tab engine
//!
//! [`PageSpawner`] implements [`lumen_common::msg::TabSpawner`]: every live
//! tab gets one named thread (`tab-<id>`) that owns that tab's document state
//! and runs the whole pipeline (see `PLAN.md` §1.1, WP7 and §8):
//!
//! ```text
//! Navigate ─▶ fetch ─▶ parse (by MIME) ─▶ stylesheets + nested @import (≤6 parallel)
//!          ─▶ style ─▶ scripts (blocking, defer/module) ─▶ DOMContentLoaded
//!          ─▶ layout ─▶ display list ─▶ FrameReady ─▶ async scripts
//!          ─▶ <img> fetch + decode in the background ─▶ FrameReady ─▶ load ─▶ GC ─▶ LoadFinished
//!          (The engine never waits for a fetch: `load.rs` goes on when it is done, and
//!          input, timers and frames come in between. Frames start once the scripts in
//!          `<head>` ran; until the commit the old page goes on.)
//!          (CSS images — `background-image`/`mask-image` of displayed elements and
//!          their pseudo-elements — are fetched once per URL after each restyle;
//!          they repaint on arrival and do not delay `load`)
//! ```
//!
//! **Event loop.** The tab thread waits on its command channel with
//! `recv_timeout` until the earliest deadline: script timers
//! (`ScriptContext::next_wakeup`), the next animation frame (16 ms, visible
//! tabs only), a pending rendering update (≤ 1 frame per 16 ms) and
//! background fetch completions (polled every 10 ms while in flight).
//!
//! **Rendering update.** DOM mutations are recorded in the document's
//! change log (tracking is on after the first style). Each turn drains it,
//! runs page-side effects (inserted scripts/sheets/images, `<title>`,
//! `:visited`), hands it to `StyleEngine::restyle`, relayouts or repaints by
//! damage, and emits one coalesced `FrameReady` (none while hidden).
//!
//! **JavaScript** (`EngineServices.script`): the document state lives in an
//! `Rc<RefCell<…>>` implementing `ScriptHost`; the `ScriptContext` is
//! created lazily — only for documents with an executable script, an inline
//! `on*` handler about to see an event, or a `javascript:` URL — and dropped
//! with the document, freeing the whole JS heap at once.
//!
//! **Forms** (PLAN.md §9): the page owns HTML's form semantics so they
//! work with JavaScript off — `forms` (owners, validity, entry lists,
//! encodings, the flag sync run before the first style, in every rendering
//! update and for `ScriptHost::form_sync`), `editing` (text primitives and
//! the focused control's undo history), `fields` (page-private state, caret
//! protocol, host form methods) and `controls` (keys, pointer, activation,
//! submission, popup and clipboard round trips). Trusted-click activation
//! runs here; script only activates for `el.click()`.
//!
//! Events follow the order documented on `EngineEvent`. Additional
//! behaviour decided here (not spelled out by the contract):
//!
//! * **Stop / superseded loads** end with
//!   `LoadFailed { error: Error::Cancelled }` and **no** error page (the
//!   shell keeps showing the last frame). Loads interrupted by `Shutdown` or
//!   by dropping the command sender emit nothing more.
//! * During the synchronous part of a load (up to the first frame and the
//!   async scripts) commands are noticed between stages and while fetches
//!   run; `Resize`/`SetVisible`/`ScrollPosition`/`SetColorScheme` apply
//!   immediately, other commands are processed once that part settles.
//! * While script shows a dialog every command is queued; `Stop`,
//!   `Navigate` and `Shutdown` dismiss it as cancelled.
//! * Popups (`OpenUrl` to a new tab) from script are only forwarded during a
//!   trusted `click`/`keydown` dispatch.
//! * Tab past the last focusable element clears focus and answers
//!   `KeyUnhandled`, so the shell can move focus to its chrome.
//! * A panic anywhere in the pipeline becomes `LoadFailed` (if a load was in
//!   flight) plus a "this tab crashed" frame built directly from the
//!   [`lumen_common::text::TextSystem`], so it works even when the style or
//!   layout engine is the thing that panicked. The tab thread survives.
//! * Before the first `Resize` the viewport is 1024×768 CSS px.
//!
//! Memory: the engine keeps the `Document`, the author stylesheet `Arc`s,
//! the `StyleMap`, the `LayoutTree`, the `ImageMap` and the decoded CSS
//! images (plus the JS realm of scripted documents, garbage-collected after
//! `load` and when the tab is hidden). Response bodies are dropped right
//! after parsing/decoding, the change log is bounded (`MAX_TRACKED_CHANGES`),
//! at most 6 fetch helpers run per tab, a full restyle or relayout frees the
//! old styles/tree before building new ones (one generation at a time), and
//! the display list is handed to the shell without the engine keeping a
//! reference (it is rebuilt from the layout tree when needed, e.g. on
//! `SetVisible(true)`). Inline scripts run padded with newlines up to their
//! line in the HTML source, so errors report file lines.

#![forbid(unsafe_code)]

mod a11y;
pub mod abroad;
mod address;
mod anchoring;
mod autofill;
mod boxes;
mod canvas;
mod consent;
mod controls;
mod css;
mod cues;
mod datetime;
mod dnd;
mod docs;
mod downloads;
mod editing;
pub mod elsewhere;
mod engine;
mod error_page;
mod fields;
mod files;
mod find;
mod focus;
mod forms;
mod frames;
mod framing;
mod group;
mod hide;
mod host;
mod icons;
mod images;
mod ime;
mod input;
mod inspect;
mod lazy_images;
mod leaving;
mod load;
mod loader;
mod media_controls;
mod memory;
mod motion;
mod observe;
mod pdf;
mod pictures;
mod pipeline;
mod policy;
mod print;
mod refresh;
mod reveal;
mod richtext;
mod scripts;
mod selection;
mod selects;
mod session;
mod snap;
mod spelling;
mod state;
mod svg;
mod targets;
mod text_fragment;
mod timelines;
mod tools;
mod transition;
mod view_source;
mod viewer;
mod vitals;
mod windows;

use std::sync::Arc;
use std::sync::mpsc::Sender;

use lumen_common::EngineServices;
use lumen_common::farewell::Hold;
use lumen_common::msg::{EngineCommand, EventSink, SleepingWindow, TabId, TabSpawner};

/// Stack reserved for the thread of a tab or frame. Layout and painting
/// recurse over the boxes, as deep as styles go (`MAX_DEPTH` in lumen-css; up
/// to 40 KiB per nested table in debug builds), also when script asks for a
/// size at the end of its own 10 MiB. A stack overflow aborts the whole
/// process (it cannot be caught like a panic), so reserve generously: this is
/// address space, only the pages actually touched are committed (RAM).
pub(crate) const TAB_STACK_SIZE: usize = 64 * 1024 * 1024;

/// Spawns an engine thread per live tab, all sharing `services`. (Windows that
/// pages open come from their engines, `windows.rs`.)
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
        self.start(tab, sink, None)
    }

    fn wake(
        &self,
        window: &SleepingWindow,
        tab: TabId,
        sink: Arc<dyn EventSink>,
    ) -> Sender<EngineCommand> {
        self.start(tab, sink, Some(window.clone()))
    }
}

impl PageSpawner {
    fn start(
        &self,
        tab: TabId,
        sink: Arc<dyn EventSink>,
        window: Option<SleepingWindow>,
    ) -> Sender<EngineCommand> {
        let name = format!("tab-{}", tab.0);
        let thread = host::HostLink::fresh();
        let (tx, port) = engine::command_channel(&name, thread.link().clone());
        // (The browser lets the page say goodbye as it quits.)
        let hold = Hold::new();
        let services = self.services.clone();
        thread.take(&name, move |host| {
            let own = std::rc::Rc::clone(host);
            let engine = engine::Engine::new(services, tab, sink, port, own, |out, wake, host| {
                let link = host.link().clone();
                let sleeper = window
                    .as_ref()
                    .and_then(|w| w.0.downcast_ref::<group::Sleeper>());
                match sleeper {
                    Some(sleeper) => sleeper.wake(out.clone(), wake.clone(), link),
                    None => group::Place::of_tab(out.clone(), wake.clone(), link),
                }
            });
            (engine, hold)
        });
        tx
    }
}
