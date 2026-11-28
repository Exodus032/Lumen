//! # lumen-script (P2-Script) — JavaScript
//!
//! [`ScriptEngine`] implements [`lumen_common::script::ScriptService`]: one
//! instance per process, creating one QuickJS-NG runtime + context per
//! scripted document (see `PLAN.md` §8, P2-Script).
//!
//! Scaffold: contexts are inert until P2-Script lands (scripts are not run,
//! events are never prevented, nothing is scheduled).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use lumen_common::script::{DomEvent, EventTarget, ScriptContext, ScriptHost, ScriptService};
use lumen_common::{EngineServices, Url};

/// Process-wide JavaScript service (shared by all tabs).
#[derive(Debug, Default)]
pub struct ScriptEngine;

impl ScriptEngine {
    pub fn new() -> ScriptEngine {
        ScriptEngine
    }
}

impl ScriptService for ScriptEngine {
    fn create_context(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        _services: &EngineServices,
    ) -> Box<dyn ScriptContext> {
        Box::new(InertContext { _host: host })
    }
}

/// Scaffold context: runs nothing.
struct InertContext {
    _host: Rc<RefCell<dyn ScriptHost>>,
}

impl ScriptContext for InertContext {
    fn run_classic(
        &mut self,
        _source: &str,
        _url: &Url,
        _element: Option<lumen_common::dom::NodeId>,
    ) {
    }

    fn run_module(
        &mut self,
        _source: &str,
        _url: &Url,
        _element: Option<lumen_common::dom::NodeId>,
    ) {
    }

    fn run_javascript_url(&mut self, _url: &Url) {}

    fn dispatch_event(&mut self, _target: EventTarget, _event: &DomEvent) -> bool {
        false
    }

    fn run_pending(&mut self, _now: Instant) {}

    fn next_wakeup(&self) -> Option<Instant> {
        None
    }

    fn wants_animation_frame(&self) -> bool {
        false
    }

    fn run_animation_frame(&mut self, _timestamp_ms: f64) {}

    fn set_visible(&mut self, _visible: bool) {}

    fn collect_garbage(&mut self) {}

    fn heap_bytes(&self) -> usize {
        0
    }
}
