//! What answers the developer tools ([`lumen_common::inspect`]).
//!
//! The engines of a tab share a [`Line`]; each has an [`Inspector`] while the
//! tools look, a session of its own. Commands about script go to the
//! document's realm (`lumen-script`), those about the document to its
//! [`DocState`].

mod css;
mod dom;
mod line;
mod network;
mod overlay;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use lumen_common::display::DisplayList;
use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::inspect::{self, InspectCommand, TAB};
use lumen_common::json::Json;
use lumen_common::msg::{EngineCommand, InputEvent, Key, MouseButton, NamedKey};
use lumen_common::obj;

pub(crate) use css::TOOLS_SHEET;
pub(crate) use line::Line;
pub(crate) use network::Watched;

use crate::engine::{Content, Engine};
use crate::state::DocState;

/// Whoever gets the message is meant.
const HERE: u32 = u32::MAX;

/// One engine's end of the line.
pub(crate) struct Inspector {
    id: u32,
    line: Arc<Line>,
    dom: dom::Dom,
    pub(crate) styles: css::Styles,
    pub(crate) overlay: overlay::Overlay,
    /// The frames of the document: element and browsing context.
    frames: Vec<(NodeId, u32)>,
    /// The sheets and the layout last told of.
    looks: (u64, u64),
}

impl Inspector {
    fn event(&self, method: &str, params: Json) {
        self.line.event(self.id, method, params);
    }
}

fn unknown(domain: &str, what: &str) -> String {
    format!("'{domain}.{what}' wasn't found")
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let n = part.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b)) << (8 * (3 - part.len()));
        for i in 0..4 {
            out.push(if i <= part.len() {
                DIGITS[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Whether script answers it.
fn is_for_script(domain: &str, what: &str) -> bool {
    domain == "Runtime" || (domain, what) == ("CSS", "getComputedStyleForNode")
}

impl DocState {
    /// Answer a command about the document. `Ok((_, true))`: it looks
    /// different now.
    fn inspect_command(
        &mut self,
        tools: &mut Inspector,
        domain: &str,
        what: &str,
        params: &Json,
    ) -> Result<(Json, bool), String> {
        match domain {
            "DOM" => {
                let done = self.inspect_dom(tools, what, params)?;
                tools.dom_news(self);
                Ok((done, false))
            }
            "CSS" => self
                .inspect_css(tools, what, params)
                .map(|done| (done, false)),
            "Overlay" => self.inspect_overlay(tools, what, params),
            _ => Err(unknown(domain, what)),
        }
    }
}

fn network_command(line: &Line, what: &str, params: &Json) -> Result<Json, String> {
    let n = |k: &str| params.num(k).unwrap_or(0.0);
    match what {
        "enable" => line.settings().network = true,
        "setCacheDisabled" => line.settings().no_cache = params.bool("cacheDisabled"),
        "emulateNetworkConditions" => {
            let mut s = line.settings();
            s.offline = params.bool("offline");
            s.latency =
                std::time::Duration::from_secs_f64((n("latency") / 1000.0).clamp(0.0, 60.0));
            s.download = n("downloadThroughput").max(0.0);
            s.upload = n("uploadThroughput").max(0.0);
        }
        "getResponseBody" => {
            let id = params.str("requestId").unwrap_or_default();
            let kept = line
                .bodies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id);
            let (body, text) = kept.ok_or("No data found for resource with given identifier")?;
            return Ok(if text {
                obj! { "body": &*String::from_utf8_lossy(&body), "base64Encoded": false }
            } else {
                obj! { "body": base64(&body), "base64Encoded": true }
            });
        }
        _ => return Err(unknown("Network", what)),
    }
    Ok(obj! {})
}

impl Engine {
    pub(crate) fn inspect(&mut self, cmd: InspectCommand) {
        let own = self.place.id();
        match cmd {
            InspectCommand::Attach => {
                let line = self.place.line();
                if !line.on() {
                    line.set(true);
                    self.place
                        .tell_all(&EngineCommand::Inspect(InspectCommand::Attach));
                }
                self.begin_inspection();
            }
            InspectCommand::Detach => {
                let line = self.place.line();
                if line.on() {
                    line.set(false);
                    self.place
                        .tell_all(&EngineCommand::Inspect(InspectCommand::Detach));
                }
                self.end_inspection();
            }
            InspectCommand::Message { to, ref json } => {
                if to == own || to == HERE || (to == TAB && !self.place.is_frame()) {
                    self.inspect_message(json);
                } else {
                    self.place.send(to, EngineCommand::Inspect(cmd));
                }
            }
        }
    }

    /// The tools look at the tab: this engine answers them from now on.
    pub(crate) fn begin_inspection(&mut self) {
        if self.inspector.is_some() || !self.place.line().on() {
            return;
        }
        self.inspector = Some(Rc::new(RefCell::new(Inspector {
            id: self.place.id(),
            line: self.place.line(),
            dom: Default::default(),
            styles: Default::default(),
            overlay: Default::default(),
            frames: Vec::new(),
            looks: (0, 0),
        })));
        let id = self.place.id();
        self.place.line().event(
            id,
            "Target.attachedToTarget",
            obj! {
                "sessionId": id,
                "parentId": self.place.parent(),
                "url": self.shown_url(),
            },
        );
        self.inspect_document(false);
    }

    fn shown_url(&self) -> String {
        let state = self.state();
        state.map_or_else(
            || "about:blank".to_owned(),
            |s| s.borrow().doc.url.to_string(),
        )
    }

    /// Hand the document there is now to the tools (`new`: it replaced one).
    pub(crate) fn inspect_document(&mut self, new: bool) {
        let Some(tools) = &self.inspector else { return };
        if let Some(state) = self.state() {
            state.borrow_mut().inspector = Some(Rc::clone(tools));
        }
        if new {
            tools.borrow_mut().document_changed();
        }
        self.place.line().event(
            self.place.id(),
            "Page.frameNavigated",
            obj! {
                "url": self.shown_url(),
                "parentId": self.place.parent(),
                "new": new,
            },
        );
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().inspect_start();
        }
    }

    fn end_inspection(&mut self) {
        if self.inspector.take().is_none() {
            return;
        }
        if let Some(state) = self.state() {
            state.borrow_mut().inspector = None;
        }
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().inspect_stop();
        }
        self.frame_dirty = true;
    }

    fn inspect_message(&mut self, json: &str) {
        self.begin_inspection();
        let Some(tools) = self.inspector.clone() else {
            return;
        };
        let Some(msg) = Json::parse(json) else { return };
        let method = msg.str("method").unwrap_or_default();
        let none = Json::Obj(Vec::new());
        let params = msg.get("params").unwrap_or(&none);
        let (domain, what) = method.split_once('.').unwrap_or((method, ""));
        let (id, line) = (self.place.id(), self.place.line());
        if method == "Overlay.inspectClicked" {
            self.inspect_clicked();
            return;
        }
        if is_for_script(domain, what) {
            if self.with_script(|script| script.inspect(json)).is_none() {
                let why = "JavaScript is off for this document".to_owned();
                line.send(id, inspect::answer(msg.num("id"), Err(why)));
            }
            return;
        }
        let result = match (domain, self.state()) {
            ("DOM" | "CSS" | "Overlay", Some(state)) => {
                let tools = &mut tools.borrow_mut();
                let done = (state.borrow_mut()).inspect_command(tools, domain, what, params);
                done.map(|(done, changed)| {
                    self.frame_dirty |= changed;
                    done
                })
            }
            ("Network", _) => network_command(&line, what, params),
            (_, None) => Err("There is no document".to_owned()),
            _ => Err(unknown(domain, what)),
        };
        line.send(id, inspect::answer(msg.num("id"), result));
    }

    /// At the end of a turn: what the tools want to hear of.
    pub(crate) fn inspect_step(&mut self) {
        let Some(tools) = self.inspector.clone() else {
            // (The tab is looked at since this engine is there.)
            self.begin_inspection();
            return;
        };
        let Some(state) = self.state() else { return };
        let mut tools = tools.borrow_mut();
        let frames: Vec<(NodeId, u32)> = self
            .frames
            .iter()
            .filter_map(|s| Some((s.element, s.runtime.as_ref()?.context)))
            .collect();
        if frames != tools.frames {
            for (_, id) in tools.frames.iter().filter(|f| !frames.contains(f)) {
                tools.event("Target.detachedFromTarget", obj! { "sessionId": *id });
            }
            for (element, id) in frames.iter().filter(|f| !tools.frames.contains(f)) {
                let params = obj! { "nodeId": dom::id_of(*element), "frameId": *id };
                tools.event("DOM.frameOwner", params);
            }
            tools.frames = frames;
        }
        let mut st = state.borrow_mut();
        st.hold_states(&tools);
        tools.dom_news(&st);
        let looks = (st.sheets_epoch, st.layout_epoch);
        if tools.looks != looks {
            tools.looks = looks;
            tools.badge_news(&st);
            tools.event("CSS.changed", obj! {});
        }
    }

    /// Whether the picture has the tools' drawing over it.
    pub(crate) fn has_overlay(&self) -> bool {
        self.inspector
            .as_ref()
            .is_some_and(|t| t.borrow().overlay.is_shown())
    }

    pub(crate) fn paint_overlay(&self, st: &mut DocState, list: &mut DisplayList) {
        if let Some(tools) = &self.inspector {
            let tools = tools.borrow();
            let view = Rect::from_origin_size(self.scroll, self.viewport);
            st.paint_overlay(&tools, list, view);
        }
    }

    /// The pointer picks an element for the tools: the page gets nothing of
    /// it. Whether that is so.
    pub(crate) fn picks(&mut self, event: &InputEvent) -> bool {
        let Some(tools) = self.inspector.clone() else {
            return false;
        };
        let line = self.place.line();
        if let InputEvent::MouseUp { .. } = event
            && std::mem::take(&mut tools.borrow_mut().overlay.swallow)
        {
            return true;
        }
        if !line.picking() {
            return false;
        }
        let within = match event {
            InputEvent::MouseMove { pos }
            | InputEvent::MouseDown { pos, .. }
            | InputEvent::MouseUp { pos, .. } => self.frame_element_at(*pos),
            _ => None,
        };
        // (The document in the frame is the one to pick in.)
        if within.is_some_and(|f| self.has_child_engine(f)) {
            self.frame_dirty |= tools.borrow_mut().overlay.show(None);
            return false;
        }
        let Some(state) = self.state() else {
            return false;
        };
        match event {
            InputEvent::MouseMove { pos } => {
                let node = state.borrow_mut().pickable(*pos);
                self.frame_dirty |= tools.borrow_mut().overlay.show(node);
                true
            }
            InputEvent::MouseDown { pos, button, .. } => {
                if *button == MouseButton::Left {
                    let node = state.borrow_mut().pickable(*pos);
                    let mut tools = tools.borrow_mut();
                    tools.overlay.swallow = true;
                    self.frame_dirty |= tools.overlay.show(None);
                    if let Some(node) = node {
                        tools.picked(node);
                    }
                }
                true
            }
            InputEvent::MouseUp { .. } => true,
            InputEvent::MouseLeave => {
                self.frame_dirty |= tools.borrow_mut().overlay.show(None);
                false
            }
            InputEvent::KeyDown(key) if key.key == Key::Named(NamedKey::Escape) => {
                line.pick(false);
                self.frame_dirty |= tools.borrow_mut().overlay.show(None);
                tools.borrow().event("Overlay.inspectModeCanceled", obj! {});
                true
            }
            _ => false,
        }
    }

    /// "Inspect" in the page's menu: the element last clicked.
    pub(crate) fn inspect_clicked(&mut self) {
        self.begin_inspection();
        let Some(tools) = self.inspector.clone() else {
            return;
        };
        if let Some(frame) = self.frame_element_at(self.pointer.pos)
            && self.has_child_engine(frame)
        {
            self.send_to_frame(
                frame,
                EngineCommand::Inspect(InspectCommand::Message {
                    to: HERE,
                    json: r#"{"method":"Overlay.inspectClicked"}"#.into(),
                }),
            );
            return;
        }
        let Some(state) = self.state() else { return };
        let node = state.borrow_mut().pickable(self.pointer.pos);
        if let Some(node) = node {
            tools.borrow().picked(node);
        }
    }
}
