//! What answers the developer tools ([`lumen_common::inspect`]).
//!
//! The engines of a tab share a [`Line`]; each has an [`Inspector`] while the
//! tools look, a session of its own. Commands about script go to the
//! document's realm (`lumen-script`), those about the document to its
//! [`DocState`], the rest is here. While script is stopped in the debugger the
//! realm takes the commands ([`DocState::inspect_wait`]): what needs the
//! engine itself waits.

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
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Key, MouseButton, NamedKey};
use lumen_common::net::SameSite;
use lumen_common::style::ColorScheme;
use lumen_common::{Url, obj};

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
    /// The sheets and the layout last looked at.
    sheets_seen: u64,
    layout_seen: u64,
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
        let n = part
            .iter()
            .fold(0u32, |n, b| (n << 8) | u32::from(*b))
            << (8 * (3 - part.len()));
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

/// Whether script answers `method`.
pub(crate) fn is_for_script(domain: &str, what: &str) -> bool {
    matches!(
        domain,
        "Runtime"
            | "Debugger"
            | "DOMDebugger"
            | "Profiler"
            | "HeapProfiler"
            | "DOMStorage"
            | "IndexedDB"
            | "CacheStorage"
            | "ServiceWorker"
            | "Animation"
    ) || matches!(
        (domain, what),
        ("DOM", "resolveNode" | "requestNode" | "setInspectedNode")
            | ("CSS", "getComputedStyleForNode")
    )
}

/// What a command sets for all realms, those to come too: under which name it
/// is kept, and whether it takes that back.
fn kept_as(method: &str, params: &Json) -> Option<(String, bool)> {
    let text = |k: &str| params.str(k).unwrap_or_default().to_owned();
    let breakpoint = |p: &Json| {
        let n = |k: &str| p.num(k).unwrap_or(0.0);
        let at = p.str("url").or(p.str("urlRegex")).unwrap_or_default();
        format!("b:{}:{}:{at}", n("lineNumber"), n("columnNumber"))
    };
    Some(match method {
        "Runtime.enable"
        | "Debugger.enable"
        | "Debugger.setPauseOnExceptions"
        | "Debugger.setBreakpointsActive"
        | "Debugger.setBlackboxPatterns"
        | "Debugger.setAsyncCallStackDepth" => (method.to_owned(), false),
        "Runtime.disable" => ("Runtime.enable".to_owned(), true),
        "Debugger.disable" => ("Debugger.enable".to_owned(), true),
        "Debugger.setBreakpointByUrl" => (breakpoint(params), false),
        "Debugger.removeBreakpoint" => (text("breakpointId"), true),
        "DOMDebugger.setXHRBreakpoint" => (format!("x:{}", text("url")), false),
        "DOMDebugger.removeXHRBreakpoint" => (format!("x:{}", text("url")), true),
        "DOMDebugger.setEventListenerBreakpoint" => (format!("e:{}", text("eventName")), false),
        "DOMDebugger.removeEventListenerBreakpoint" => (format!("e:{}", text("eventName")), true),
        _ => return None,
    })
}

impl DocState {
    /// Answer a command about the document. `Ok(true)`: it looks different
    /// now.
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

    /// A command that comes while script is stopped.
    pub(crate) fn inspect_stopped(&mut self, json: &str) {
        let Some(tools) = self.inspector.clone() else {
            return;
        };
        let mut tools = tools.borrow_mut();
        let Some(msg) = Json::parse(json) else { return };
        let method = msg.str("method").unwrap_or_default();
        let none = Json::Obj(Vec::new());
        let params = msg.get("params").unwrap_or(&none);
        let (domain, what) = method.split_once('.').unwrap_or((method, ""));
        let result = match domain {
            "DOM" | "CSS" | "Overlay" => self
                .inspect_command(&mut tools, domain, what, params)
                .map(|(done, _)| done),
            "Network" | "Storage" => network_command(self, &tools, what, params),
            _ => Err("Not while the page is paused in the debugger".to_owned()),
        };
        tools
            .line
            .send(tools.id, inspect::answer(msg.num("id"), result));
    }

    /// Script is stopped: wait for the next command for this document. `None`:
    /// it must go on.
    pub(crate) fn inspect_wait(&mut self) -> Option<Arc<str>> {
        let own = self.place.id();
        let cmds = Rc::clone(&self.dialogs.1);
        loop {
            let cmd = cmds.wait_inspect(&self.place.line())?;
            match cmd {
                InspectCommand::Message { to, json }
                    if to == own || to == HERE || (to == TAB && !self.place.is_frame()) =>
                {
                    return Some(json);
                }
                InspectCommand::Message { to, .. } => {
                    self.place.send(to, EngineCommand::Inspect(cmd));
                }
                InspectCommand::Detach => {
                    self.place.line().set(false);
                    self.place.tell_all(&EngineCommand::Inspect(InspectCommand::Detach));
                    return None;
                }
                InspectCommand::Attach => {}
            }
        }
    }
}

/// The network's commands that need no engine.
fn network_command(st: &DocState, tools: &Inspector, what: &str, params: &Json) -> Result<Json, String> {
    let line = &tools.line;
    let fetcher = || {
        let f = &st.services.fetcher;
        f.plain().unwrap_or_else(|| Arc::clone(f))
    };
    let n = |k: &str| params.num(k).unwrap_or(0.0);
    match what {
        "enable" => line.settings().network = true,
        "disable" => line.settings().network = false,
        "setCacheDisabled" => line.settings().no_cache = params.bool("cacheDisabled"),
        "setBlockedURLs" => {
            let urls = params.array("urls").iter().filter_map(Json::as_str);
            line.settings().blocked = urls.map(str::to_owned).collect();
        }
        "emulateNetworkConditions" => {
            let mut s = line.settings();
            s.offline = params.bool("offline");
            s.latency = std::time::Duration::from_secs_f64((n("latency") / 1000.0).clamp(0.0, 60.0));
            s.download = n("downloadThroughput").max(0.0);
            s.upload = n("uploadThroughput").max(0.0);
        }
        "getResponseBody" => {
            let id = params.str("requestId").unwrap_or_default();
            let bodies = line.bodies.lock().unwrap_or_else(|e| e.into_inner());
            let (body, text) = bodies
                .get(id)
                .ok_or("No data found for resource with given identifier")?;
            drop(bodies);
            return Ok(match std::str::from_utf8(&body) {
                Ok(s) if text => obj! { "body": s, "base64Encoded": false },
                _ if text => {
                    obj! { "body": &*String::from_utf8_lossy(&body), "base64Encoded": false }
                }
                _ => obj! { "body": base64(&body), "base64Encoded": true },
            });
        }
        "getCookies" => {
            let mut urls: Vec<Url> = params
                .array("urls")
                .iter()
                .filter_map(|u| Url::parse(u.as_str()?).ok())
                .collect();
            if urls.is_empty() {
                urls.push(st.doc.url.clone());
            }
            let mut all = Vec::new();
            for url in urls {
                for c in fetcher().cookies(&url) {
                    if !all.contains(&c) {
                        all.push(c);
                    }
                }
            }
            let cookies: Json = all
                .into_iter()
                .map(|c| {
                    let size = c.name.len() + c.value.len();
                    obj! {
                        "name": c.name,
                        "value": c.value,
                        "domain": c.domain,
                        "path": c.path,
                        "expires": c.expires.map_or(-1.0, |t| t as f64),
                        "session": c.expires.is_none(),
                        "size": size,
                        "httpOnly": c.http_only,
                        "secure": c.secure,
                        "sameSite": match c.same_site {
                            SameSite::None => "None",
                            SameSite::Lax => "Lax",
                            SameSite::Strict => "Strict",
                            SameSite::Unspecified => "",
                        },
                    }
                })
                .collect();
            return Ok(obj! { "cookies": cookies });
        }
        "setCookie" => {
            let url = params.str("url").and_then(|u| Url::parse(u).ok());
            let url = url.unwrap_or_else(|| st.doc.url.clone());
            let text = params.str("cookie").unwrap_or_default();
            fetcher().put_cookie(&url, text);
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
            sheets_seen: u64::MAX,
            layout_seen: 0,
        })));
        let (url, parent) = (self.shown_url(), self.place.parent());
        let id = self.place.id();
        self.place.line().event(
            id,
            "Target.attachedToTarget",
            obj! {
                "sessionId": id.to_string(),
                "targetInfo": obj! {
                    "targetId": id.to_string(),
                    "type": if parent.is_some() { "iframe" } else { "page" },
                    "title": "",
                    "url": url.as_str(),
                    "attached": true,
                },
                "parentId": parent,
                "waitingForDebugger": false,
            },
        );
        self.inspect_document(false);
    }

    fn shown_url(&self) -> String {
        let state = self.state();
        state.map_or_else(|| "about:blank".to_owned(), |s| s.borrow().doc.url.to_string())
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
        let id = self.place.id();
        let line = self.place.line();
        if new {
            line.event(id, "Runtime.executionContextsCleared", obj! {});
        }
        line.event(
            id,
            "Page.frameNavigated",
            obj! {
                "frame": obj! {
                    "id": id.to_string(),
                    "parentId": self.place.parent().map(|p| p.to_string()),
                    "url": self.shown_url(),
                    "name": self.place.name(),
                },
            },
        );
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            let kept = self.kept_for_script();
            script.borrow_mut().inspect_start(&kept);
        }
    }

    /// What the tools have set for every realm.
    pub(crate) fn kept_for_script(&self) -> Vec<String> {
        let line = self.place.line();
        let settings = line.settings();
        settings.script.iter().map(|(_, m)| m.to_string()).collect()
    }

    fn end_inspection(&mut self) {
        self.inspector = None;
        if let Some(state) = self.state() {
            state.borrow_mut().inspector = None;
        }
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().inspect_stop();
        }
        self.push_viewport();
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
        if let Some((name, gone)) = kept_as(method, params) {
            let mut quiet = obj! { "method": method };
            quiet.set("params", params.clone());
            // (What comes back from another realm has no number: it is here
            // already.)
            if msg.num("id").is_some() {
                {
                    let mut settings = line.settings();
                    settings.script.retain(|(n, _)| *n != name);
                    if !gone {
                        settings.script.push((name, quiet.clone()));
                    }
                }
                self.place
                    .tell_all(&EngineCommand::Inspect(InspectCommand::Message {
                        to: HERE,
                        json: quiet.to_string().into(),
                    }));
            }
        }
        if is_for_script(domain, what) {
            let known = self.with_script(|script| script.inspect(json)).is_some();
            if !known {
                let why = if matches!(self.content, Content::Page(_)) {
                    "JavaScript is off for this document"
                } else {
                    "There is no document"
                };
                let answer = inspect::answer(msg.num("id"), Err(why.to_owned()));
                line.send(id, answer);
            }
            return;
        }
        let result = match (domain, self.state()) {
            ("DOM" | "CSS" | "Overlay", Some(state)) => {
                let done = state.borrow_mut().inspect_command(
                    &mut tools.borrow_mut(),
                    domain,
                    what,
                    params,
                );
                done.map(|(done, changed)| {
                    self.frame_dirty |= changed;
                    done
                })
            }
            ("Network" | "Storage", Some(state)) => {
                network_command(&state.borrow(), &tools.borrow(), what, params)
            }
            ("Page", _) => self.inspect_page(what, params),
            ("Emulation", _) => self.inspect_emulation(what, params),
            ("Memory" | "Performance", _) => self.inspect_numbers(what),
            ("Target" | "Log" | "Inspector" | "Schema", _) => Ok(obj! {}),
            (_, None) => Err("There is no document".to_owned()),
            _ => Err(unknown(domain, what)),
        };
        if msg.num("id").is_some() {
            line.send(id, inspect::answer(msg.num("id"), result));
        }
    }

    fn inspect_page(&mut self, what: &str, params: &Json) -> Result<Json, String> {
        match what {
            "enable" | "disable" | "setLifecycleEventsEnabled" | "bringToFront" => {}
            "stopLoading" => self.abort_load(),
            "navigate" => {
                let url = params.str("url").and_then(|u| Url::parse(u).ok());
                let url = url.ok_or("Cannot navigate to invalid URL")?;
                self.emit(EngineEvent::OpenUrl {
                    url,
                    disposition: lumen_common::msg::Disposition::CurrentTab,
                    post: None,
                    initiator: lumen_common::net::Initiator::Browser,
                });
            }
            "addScriptToEvaluateOnNewDocument" => {
                let line = self.place.line();
                let id = line.number() as u32;
                let source = params.str("source").unwrap_or_default().to_owned();
                line.settings().first_scripts.push((id, source));
                return Ok(obj! { "identifier": id.to_string() });
            }
            "removeScriptToEvaluateOnNewDocument" => {
                let id = params.str("identifier").and_then(|i| i.parse::<u32>().ok());
                let line = self.place.line();
                line.settings().first_scripts.retain(|(i, _)| Some(*i) != id);
            }
            "getLayoutMetrics" => {
                let view = |r: Rect| {
                    obj! { "x": r.x, "y": r.y, "width": r.width, "height": r.height }
                };
                return Ok(obj! {
                    "cssContentSize": view(Rect::from_origin_size(Default::default(), self.last_doc_size)),
                    "cssVisualViewport": view(Rect::from_origin_size(self.scroll, self.viewport)),
                });
            }
            "getFrameTree" => {
                let id = self.place.id();
                return Ok(obj! {
                    "frameTree": obj! {
                        "frame": obj! { "id": id.to_string(), "url": self.shown_url() },
                    },
                });
            }
            _ => return Err(unknown("Page", what)),
        }
        Ok(obj! {})
    }

    fn inspect_emulation(&mut self, what: &str, params: &Json) -> Result<Json, String> {
        let line = self.place.line();
        match what {
            "setEmulatedMedia" => {
                let feature = |name: &str| {
                    params
                        .array("features")
                        .iter()
                        .find(|f| f.str("name") == Some(name))
                        .and_then(|f| f.str("value"))
                        .unwrap_or_default()
                        .to_owned()
                };
                let mut s = line.settings();
                s.print = params.str("media") == Some("print");
                s.color_scheme = match feature("prefers-color-scheme").as_str() {
                    "dark" => Some(ColorScheme::Dark),
                    "light" => Some(ColorScheme::Light),
                    _ => None,
                };
            }
            "setUserAgentOverride" => {
                let agent = params.str("userAgent").unwrap_or_default();
                line.settings().user_agent = (!agent.is_empty()).then(|| agent.to_owned());
            }
            "setTouchEmulationEnabled" => line.settings().touch = params.bool("enabled"),
            _ => return Err(unknown("Emulation", what)),
        }
        self.place.tell_all(&EngineCommand::Wake);
        self.push_viewport();
        self.frame_dirty = true;
        Ok(obj! {})
    }

    fn inspect_numbers(&mut self, what: &str) -> Result<Json, String> {
        let m = self.memory_estimate();
        let documents = 1 + self.frames.len();
        let listeners = self
            .with_script(|s| s.inspect_numbers())
            .unwrap_or_default();
        match what {
            "enable" | "disable" => Ok(obj! {}),
            "getDOMCounters" | "getMetrics" => {
                let metric = |name: &str, value: f64| obj! { "name": name, "value": value };
                Ok(obj! {
                    "documents": documents,
                    "nodes": m.nodes,
                    "jsEventListeners": listeners,
                    "metrics": vec![
                        metric("Documents", documents as f64),
                        metric("Nodes", f64::from(m.nodes)),
                        metric("JSEventListeners", f64::from(listeners)),
                        metric("JSHeapUsedSize", m.script as f64),
                        metric("DOMBytes", m.dom as f64),
                        metric("StyleBytes", m.style as f64),
                        metric("LayoutBytes", m.layout as f64),
                        metric("DisplayBytes", m.display as f64),
                        metric("ImageBytes", m.images as f64),
                        metric("Timestamp", line::seconds(std::time::Instant::now())),
                    ],
                })
            }
            _ => Err(unknown("Memory", what)),
        }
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
                let id = id.to_string();
                tools.event("Target.detachedFromTarget", obj! { "sessionId": id });
            }
            for (element, id) in frames.iter().filter(|f| !tools.frames.contains(f)) {
                let params = obj! {
                    "nodeId": dom::id_of(*element),
                    "frameId": id.to_string(),
                };
                tools.event("DOM.frameOwner", params);
            }
            tools.frames = frames;
        }
        let mut st = state.borrow_mut();
        st.hold_states(&tools);
        tools.dom_news(&st);
        if tools.sheets_seen != st.sheets_epoch {
            tools.sheets_seen = st.sheets_epoch;
            st.inspect_sheets(&mut tools);
        }
        if tools.layout_seen != st.layout_epoch {
            tools.layout_seen = st.layout_epoch;
            tools.badge_news(&st);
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
                        tools.push_path(&state.borrow(), node);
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
            self.send_to_frame(frame, EngineCommand::Inspect(InspectCommand::Message {
                to: HERE,
                json: r#"{"method":"Overlay.inspectClicked"}"#.into(),
            }));
            return;
        }
        let Some(state) = self.state() else { return };
        let node = state.borrow_mut().pickable(self.pointer.pos);
        if let Some(node) = node {
            let mut tools = tools.borrow_mut();
            tools.push_path(&state.borrow(), node);
            tools.picked(node);
        }
    }
}
