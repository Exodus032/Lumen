//! What the engines of one tab share while the developer tools look at it:
//! whether they do, their settings, and the way to them.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::inspect::{self, InspectEvent};
use lumen_common::json::Json;
use lumen_common::msg::EngineEvent;

use super::network::Bodies;
use crate::engine::Outbox;

/// A tab's line to the tools. Without them only [`Self::on`] is ever read.
pub(crate) struct Line {
    on: AtomicBool,
    /// Moves pick an element instead of reaching the page.
    picking: AtomicBool,
    out: Outbox,
    settings: Mutex<Settings>,
    pub(super) bodies: Mutex<Bodies>,
    next: AtomicU64,
}

/// What the tools set for every document of the tab, those to come too.
#[derive(Default)]
pub(crate) struct Settings {
    /// Messages for script (breakpoints and the like), by what they are
    /// about: the last of each counts.
    pub script: Vec<(String, Json)>,
    pub network: bool,
    pub no_cache: bool,
    pub offline: bool,
    /// Added to every request, and bytes per second (0: as fast as it goes).
    pub latency: Duration,
    pub download: f64,
    pub upload: f64,
    pub blocked: Vec<String>,
    pub user_agent: Option<String>,
    pub color_scheme: Option<lumen_common::style::ColorScheme>,
    pub print: bool,
    pub touch: bool,
    /// Scripts to run before any of a new document.
    pub first_scripts: Vec<(u32, String)>,
    pub sessions: HashSet<u32>,
}

impl Line {
    pub fn new(out: Outbox) -> Arc<Line> {
        Arc::new(Line {
            on: AtomicBool::new(false),
            picking: AtomicBool::new(false),
            out,
            settings: Mutex::default(),
            bodies: Mutex::default(),
            next: AtomicU64::new(1),
        })
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    pub fn set(&self, on: bool) {
        self.on.store(on, Ordering::Release);
        if !on {
            self.pick(false);
            *self.settings() = Settings::default();
            *self.bodies.lock().unwrap_or_else(PoisonError::into_inner) = Bodies::default();
        }
    }

    pub fn picking(&self) -> bool {
        self.picking.load(Ordering::Relaxed)
    }

    pub fn pick(&self, on: bool) {
        self.picking.store(on, Ordering::Relaxed);
    }

    pub fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A number no other thing of this tab has.
    pub fn number(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn event(&self, from: u32, method: &str, params: Json) {
        self.send(from, inspect::event(method, params));
    }

    pub fn send(&self, from: u32, json: String) {
        self.out
            .emit(EngineEvent::Inspect(InspectEvent { from, json }));
    }
}

/// Seconds on the clock all events of the tools are timed by.
pub(crate) fn seconds(at: Instant) -> f64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    let start = *START;
    match at.checked_duration_since(start) {
        Some(after) => after.as_secs_f64() + 1000.0,
        None => 1000.0 - start.duration_since(at).as_secs_f64(),
    }
}

/// Seconds since 1970.
pub(crate) fn wall() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}
