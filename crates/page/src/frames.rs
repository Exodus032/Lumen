//! Nested browsing contexts (`<iframe>`).
//!
//! Each frame is a real nested document loaded through the same pipeline as a
//! tab: the page spawns a child [`Engine`] on its own thread (its own DOM,
//! styles, layout, paint list and script realm), feeds it commands
//! (`Navigate`, `Input`, `Resize`, `SetVisible`, …) and receives its events
//! through a private channel. The child's last `FrameReady` list is placed in
//! the parent's display list as a live [`DisplayItem::Frame`]; its scroll is
//! the child's own. Nothing is rebuilt in the parent when the child repaints:
//! the shared [`FrameContentRef`] is updated in place and the shell damages
//! the frame rect by comparing serials (mirroring video surfaces).
//!
//! Browser facts owned here: `src`/`srcdoc`/`about:blank` selection, referrer
//! and top-level URL, `sandbox` basics (`allow-scripts`, `allow-same-origin`,
//! `allow-forms`, `allow-popups`), `loading=lazy`, the iframe `load` event,
//! frame navigation (link clicks, `location.href`, `src` changes) and
//! teardown with the element/document.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use lumen_common::Url;
use lumen_common::display::FrameContentRef;
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::msg::{Disposition, EngineCommand, EngineEvent, EventSink, LoadKind, TabId};
use lumen_common::script::{ChildRealms, DomEvent, EventTarget};

use crate::engine::{Content, Engine};

/// How far beyond the viewport a `loading=lazy` frame may sit before it is
/// allowed to load (the browser's lazy-load margin).
pub(crate) const LAZY_MARGIN: f32 = 3000.0;

/// Stack reserved for a frame's engine thread (same reasoning as a tab:
/// layout recursion; address space, not committed RAM).
const FRAME_STACK_SIZE: usize = 16 * 1024 * 1024;

/// A frame's current request, as read from its `<iframe>` element.
#[derive(Clone, Debug)]
pub(crate) struct FrameSpec {
    /// `src` resolved against the parent document (empty = about:blank).
    src: String,
    /// `srcdoc` present: its markup (empty string counts).
    srcdoc: Option<String>,
    name: String,
    /// `sandbox` token list (empty when the attribute is absent).
    sandbox: Vec<String>,
    loading: String,
}

impl PartialEq for FrameSpec {
    /// The `name` attribute does not reload the frame (it renames the
    /// browsing context); everything else about the request does.
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
            && self.srcdoc == other.srcdoc
            && self.sandbox == other.sandbox
            && self.loading == other.loading
    }
}

impl Eq for FrameSpec {}

impl FrameSpec {
    fn allows(&self, token: &str) -> bool {
        self.sandbox.iter().any(|t| t == token)
    }

    /// The request of the HTML `<iframe>` `id` of `doc` and whether it has
    /// a `sandbox` attribute; `None` for other nodes.
    fn read(doc: &lumen_common::dom::Document, id: NodeId) -> Option<(FrameSpec, bool)> {
        let el = doc.element(id)?;
        if el.namespace != lumen_common::dom::Namespace::Html {
            return None;
        }
        if let Some(src) = embedded_pdf(doc, el) {
            let spec = FrameSpec {
                src,
                srcdoc: None,
                name: el.attr("name").unwrap_or("").to_owned(),
                sandbox: Vec::new(),
                loading: String::new(),
            };
            return Some((spec, false));
        }
        if !el.is("iframe") {
            return None;
        }
        let srcdoc = el.attr("srcdoc").map(str::to_owned);
        // A `javascript:` src (`javascript:void(0)`, Boomerang's loader)
        // leaves the initial about:blank document, same-origin with the
        // parent.
        let src = match el.attr("src") {
            Some(src) if !src.trim().is_empty() => match doc.resolve_url(src) {
                Some(u) if u.scheme() == "javascript" => String::new(),
                Some(u) => u.as_str().to_owned(),
                None => src.trim().to_owned(),
            },
            _ => String::new(),
        };
        let sandboxed = el.has_attr("sandbox");
        let sandbox = el
            .attr("sandbox")
            .map(|s| {
                s.split_ascii_whitespace()
                    .map(|t| t.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let spec = FrameSpec {
            src,
            srcdoc,
            name: el.attr("name").unwrap_or("").to_owned(),
            sandbox,
            loading: el.attr("loading").unwrap_or("").trim().to_ascii_lowercase(),
        };
        Some((spec, sandboxed))
    }

    /// `about:blank`: no `src` (or `about:blank`) and no `srcdoc`.
    fn about_blank(&self) -> bool {
        self.srcdoc.is_none() && (self.src.is_empty() || self.src.starts_with("about:blank"))
    }
}

/// The resolved URL of a PDF an `<embed>` (`src`) or `<object>` (`data`)
/// shows: its `type` is `application/pdf`, or it has none and the URL's
/// path ends in `.pdf`. Such elements host a frame running the PDF viewer,
/// as Chrome's plugin placeholder does.
pub(crate) fn embedded_pdf(
    doc: &lumen_common::dom::Document,
    el: &lumen_common::dom::ElementData,
) -> Option<String> {
    let attr = if el.is("embed") {
        "src"
    } else if el.is("object") {
        "data"
    } else {
        return None;
    };
    let url = doc.resolve_url(el.attr(attr)?.trim())?;
    let pdf = match el.attr("type").map(str::trim) {
        Some(t) if !t.is_empty() => t.eq_ignore_ascii_case("application/pdf"),
        _ => url.path().to_ascii_lowercase().ends_with(".pdf"),
    };
    (pdf && matches!(url.scheme(), "http" | "https" | "file" | "data" | "blob"))
        .then(|| url.as_str().to_owned())
}

/// A same-origin `about:blank` frame its parent's script started
/// synchronously ([`Engine::install_frame_starter`]), waiting for the next
/// [`Engine::sync_frames`] to take it into the frame list.
pub(crate) struct StartedFrame {
    element: NodeId,
    spec: FrameSpec,
    runtime: FrameRuntime,
}

/// Messages between a parent document and one child frame (same-origin
/// realms share a runtime but not a host, so `postMessage` and frame
/// navigation are routed by the page).
pub(crate) enum FrameMessage {
    /// Deliver a `message` event with this cloned JSON data and origin.
    Post { json: String, origin: String },
    /// Navigate the frame (`contentWindow.location`, `src` change).
    Navigate { url: Url },
    /// Child → parent: deliver `json` to the sibling frame `key` (its index
    /// in the parent's `frames` or its name) — `parent.frames[name]
    /// .postMessage(…)` between sibling frames (reCAPTCHA's anchor and
    /// challenge frames talk this way).
    Relay {
        key: String,
        json: String,
        target: String,
        origin: String,
    },
    /// Parent → child: a relayed [`FrameMessage::Relay`] from the sibling
    /// frame named `name` (the event's `source`).
    SiblingPost {
        json: String,
        origin: String,
        name: String,
    },
}

/// The parent side of a child realm: send messages up to the parent window.
#[derive(Clone)]
pub(crate) struct FrameParent {
    pub tx: Sender<FrameMessage>,
    pub origin: String,
}

/// Script's view of this document's child frames: `frame_list`,
/// `postMessage` into a frame and frame navigation. Implemented by the page
/// host (`DocState`) and updated by the engine as frames load/navigate.
/// Creates the script realm of a same-origin child frame in its parent's
/// QuickJS runtime.
pub(crate) type ContextFactory = Rc<
    dyn Fn(
        Rc<std::cell::RefCell<dyn lumen_common::script::ScriptHost>>,
        &lumen_common::EngineServices,
    ) -> Option<Box<dyn lumen_common::script::ScriptContext>>,
>;

/// One child frame as script sees it, with its message and command senders.
pub(crate) type FrameEntry = (
    lumen_common::script::FrameInfo,
    Sender<FrameMessage>,
    Sender<EngineCommand>,
);

pub(crate) struct FrameBridge {
    entries: RefCell<Vec<FrameEntry>>,
    parent: Option<FrameParent>,
}

impl FrameBridge {
    pub fn new(parent: Option<FrameParent>) -> FrameBridge {
        FrameBridge {
            entries: RefCell::new(Vec::new()),
            parent,
        }
    }

    /// This document is shown in a frame.
    pub fn is_frame(&self) -> bool {
        self.parent.is_some()
    }

    pub fn set_entries(&self, entries: Vec<FrameEntry>) {
        *self.entries.borrow_mut() = entries;
    }

    /// A frame started by script before the next [`Engine::sync_frames`].
    pub fn push_entry(&self, entry: FrameEntry) {
        self.entries.borrow_mut().push(entry);
    }

    pub fn list(&self) -> Vec<lumen_common::script::FrameInfo> {
        self.entries
            .borrow()
            .iter()
            .map(|(info, _, _)| info.clone())
            .collect()
    }

    /// Queue `json` for the frame if `target` matches its origin (`*`
    /// always; `""`/`/` means same origin as the sender).
    pub fn post_to_child(
        &self,
        element: NodeId,
        json: &str,
        target: &str,
        sender_origin: &str,
    ) -> bool {
        let entries = self.entries.borrow();
        let Some((info, tx, wake)) = entries.iter().find(|(info, _, _)| info.element == element)
        else {
            return false;
        };
        let target = if target.is_empty() || target == "/" {
            sender_origin
        } else {
            target
        };
        if target != "*" && target != info.origin {
            return false;
        }
        let sent = tx.send(FrameMessage::Post {
            json: json.to_owned(),
            origin: sender_origin.to_owned(),
        });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    pub fn navigate_child(&self, element: NodeId, url: Url) -> bool {
        let entries = self.entries.borrow();
        let Some((_, tx, wake)) = entries.iter().find(|(info, _, _)| info.element == element)
        else {
            return false;
        };
        let sent = tx.send(FrameMessage::Navigate { url });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    /// `parent.frames[key].postMessage(json, target)` from a child realm:
    /// handed to the parent, which forwards it to that sibling.
    pub fn post_to_sibling(&self, key: &str, json: &str, target: &str, child_origin: &str) -> bool {
        let Some(parent) = &self.parent else {
            return false;
        };
        parent
            .tx
            .send(FrameMessage::Relay {
                key: key.to_owned(),
                json: json.to_owned(),
                target: target.to_owned(),
                origin: child_origin.to_owned(),
            })
            .is_ok()
    }

    /// Forward a [`FrameMessage::Relay`] from child `from` to its sibling
    /// `key` (an index into the frame list or a name) when `target` matches
    /// the sibling's origin (`""`/`/`: the sender's own origin).
    pub fn relay(&self, from: NodeId, key: &str, json: &str, target: &str, origin: &str) -> bool {
        let entries = self.entries.borrow();
        let index = key.parse::<usize>().ok().filter(|i| key == i.to_string());
        let to = match index {
            Some(i) => entries.get(i),
            None => entries.iter().find(|(info, _, _)| {
                info.element != from && !info.name.is_empty() && info.name == key
            }),
        };
        let Some((info, tx, wake)) = to else {
            return false;
        };
        let target = if target.is_empty() || target == "/" {
            origin
        } else {
            target
        };
        if target != "*" && target != info.origin {
            return false;
        }
        let name = entries
            .iter()
            .find(|(info, _, _)| info.element == from)
            .map(|(info, _, _)| info.name.clone())
            .unwrap_or_default();
        let sent = tx.send(FrameMessage::SiblingPost {
            json: json.to_owned(),
            origin: origin.to_owned(),
            name,
        });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    pub fn post_to_parent(&self, json: &str, target: &str, child_origin: &str) -> bool {
        let Some(parent) = &self.parent else {
            return false;
        };
        let target = if target.is_empty() || target == "/" {
            parent.origin.as_str()
        } else {
            target
        };
        if target != "*" && target != parent.origin {
            return false;
        }
        parent
            .tx
            .send(FrameMessage::Post {
                json: json.to_owned(),
                origin: child_origin.to_owned(),
            })
            .is_ok()
    }
}

/// One `<iframe>` of the current document.
pub(crate) struct FrameSlot {
    pub element: NodeId,
    spec: FrameSpec,
    /// `sandbox` attribute was present (even empty).
    sandboxed: bool,
    /// Child content box in the parent document (CSS px).
    pub rect: Rect,
    pub content: FrameContentRef,
    pub(crate) runtime: Option<FrameRuntime>,
    /// The child URL (final after redirects) and whether it is same-origin
    /// with the top document.
    pub url: Url,
    pub same_origin: bool,
    /// `loading=lazy` frame not yet started.
    lazy: bool,
    /// The child's last document size (for scrollbars/metadata).
    pub doc_size: Size,
    /// `load` was already dispatched to the iframe element.
    loaded: bool,
    /// Last memory report of an isolated child engine.
    pub memory: lumen_common::msg::TabMemory,
}

pub(crate) struct FrameRuntime {
    pub(crate) commands: Sender<EngineCommand>,
    events: Receiver<EngineEvent>,
    /// Parent → child messages (`postMessage`, frame navigation).
    pub(crate) messages: Sender<FrameMessage>,
    /// Child → parent messages.
    from_child: Receiver<FrameMessage>,
    /// Send the child the parent's current viewport size.
    viewport: Size,
    scale: f32,
    /// The child's scroll offset (the parent forwards `ScrollPosition`).
    scroll: Point,
    /// A same-origin frame's engine runs on this (the parent's) thread, in
    /// the parent's QuickJS runtime; the parent steps it each turn.
    pub(crate) local: Option<Box<Engine>>,
}

/// The sink handed to a frame's child engine: every event is queued and the
/// parent tab thread is woken (a `Wake` command makes its `recv_timeout`
/// return, exactly like script's own waker).
struct FrameSink {
    events: Sender<EngineEvent>,
    wake: Sender<EngineCommand>,
}

impl EventSink for FrameSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        let _ = self.events.send(event);
        let _ = self.wake.send(EngineCommand::Wake);
    }
}

impl Engine {
    /// Load/refresh/remove child frames for the current document. Called
    /// every rendering update and for commands that may reveal lazy frames.
    pub(crate) fn sync_frames(&mut self) {
        let Some(state) = self.state() else {
            self.frames.clear();
            return;
        };
        if !matches!(self.content, Content::Page(_)) {
            return;
        }
        let (specs, doc_url) = {
            let st = state.borrow();
            let doc = &st.doc;
            let doc_url = doc.url.clone();
            let specs: Vec<(NodeId, FrameSpec, bool, Rect)> = doc
                .shadow_including_descendants(NodeId::ROOT)
                .filter_map(|id| {
                    let (spec, sandboxed) = FrameSpec::read(doc, id)?;
                    let rect = st
                        .layout
                        .fragments
                        .iter()
                        .find(|f| f.node == Some(id) && !f.rect.is_empty())
                        .map(|f| f.content_box())
                        .unwrap_or_else(|| Rect::new(0.0, 0.0, 300.0, 150.0));
                    Some((id, spec, sandboxed, rect))
                })
                .collect();
            (specs, doc_url)
        };
        let page_scripting = self.scripting_for(&doc_url);
        if page_scripting && !specs.is_empty() {
            // Same-origin frames share this document's runtime; the parent
            // realm must exist before their contexts are created.
            self.ensure_context();
        }
        let parent_ctx = self.script_rc();
        let parent_origin = doc_url.origin().ascii_serialization();
        let top = self.frame_top.clone().unwrap_or_else(|| doc_url.clone());
        let viewport = self.viewport;
        let scroll = self.scroll;
        let visible = self.visible;
        let scale = self.scale;
        let color_scheme = self.color_scheme;
        let tab = self.tab_id();
        let services = self.services.clone();
        let wake = self.wake.clone();
        // Frames the page's script started since the last sync (dropped
        // here when their element is gone or its request changed).
        let mut started = std::mem::take(&mut state.borrow_mut().started_frames);
        let child_realms = state.borrow().child_realms.clone();
        let mut old: Vec<FrameSlot> = std::mem::take(&mut self.frames);
        let mut kept: Vec<FrameSlot> = Vec::with_capacity(specs.len());
        let mut started_or_removed = false;
        for (element, spec, sandboxed, rect) in specs {
            let mut slot = match old
                .iter()
                .position(|s| s.element == element && s.spec == spec)
            {
                Some(pos) => {
                    let mut slot = old.swap_remove(pos);
                    if slot.spec.name != spec.name {
                        slot.spec.name = spec.name.clone();
                        if let Some(rt) = &slot.runtime {
                            let _ = rt
                                .commands
                                .send(EngineCommand::SetWindowName(spec.name.clone()));
                        }
                    }
                    slot
                }
                None => {
                    started_or_removed = true;
                    let early = started
                        .iter()
                        .position(|s| s.element == element && s.spec == spec)
                        .map(|i| started.swap_remove(i).runtime);
                    if let Some(rt) = &early {
                        let _ = rt.commands.send(EngineCommand::SetVisible(visible));
                        let _ = rt
                            .commands
                            .send(EngineCommand::SetColorScheme(color_scheme));
                    }
                    FrameSlot {
                        element,
                        spec: spec.clone(),
                        sandboxed,
                        rect,
                        content: FrameContentRef::new(),
                        // Its `load` was dispatched when script started it.
                        loaded: early.is_some(),
                        runtime: early,
                        url: Url::parse("about:blank").unwrap(),
                        same_origin: true,
                        lazy: spec.loading == "lazy",
                        doc_size: Size::ZERO,
                        memory: lumen_common::msg::TabMemory::default(),
                    }
                }
            };
            slot.sandboxed = sandboxed;
            slot.rect = rect;
            let near = !slot.lazy
                || (slot.rect.y <= scroll.y + viewport.height + LAZY_MARGIN
                    && slot.rect.max_y() >= scroll.y - LAZY_MARGIN);
            // `about:blank` (no src or `about:blank`, no srcdoc): until its realm starts here,
            // script sees a stand-in document in the parent realm; what it
            // wrote there becomes the frame's initial document. Without a
            // reachable realm (JS off, opaque sandbox) nothing could fill it.
            let about_blank = slot.spec.about_blank();
            let blank_reachable =
                parent_ctx.is_some() && (!sandboxed || slot.spec.allows("allow-same-origin"));
            if slot.runtime.is_none() && near && (!about_blank || blank_reachable) {
                let (url, same_origin) = frame_url_and_origin(&slot.spec, &doc_url);
                let scripting = if sandboxed {
                    slot.spec.allows("allow-scripts")
                } else {
                    page_scripting
                };
                let same_origin =
                    same_origin && (!sandboxed || slot.spec.allows("allow-same-origin"));
                let nav = match &slot.spec.srcdoc {
                    Some(_) => Url::parse("about:srcdoc").unwrap_or_else(|_| doc_url.clone()),
                    None => url.clone(),
                };
                let srcdoc = match &slot.spec.srcdoc {
                    Some(html) => Some(html.clone()),
                    None if about_blank => Some(
                        parent_ctx
                            .as_ref()
                            .and_then(|ctx| ctx.borrow_mut().blank_frame_markup(slot.element))
                            .unwrap_or_default(),
                    ),
                    None => None,
                };
                let origin = doc_url.origin().ascii_serialization();
                // Only documents without a network load share the parent's
                // thread and realm (`srcdoc`): a local engine loads on the
                // parent's thread, so a `src` frame's fetches (document,
                // stylesheets) would freeze the parent page until they end.
                // Same-origin `src` frames run isolated like cross-origin ones.
                let factory = if same_origin && (slot.spec.srcdoc.is_some() || about_blank) {
                    child_realms
                        .as_ref()
                        .map(|realms| context_factory(realms, slot.element, &origin, &slot.spec))
                } else {
                    None
                };
                let (commands, events, messages, from_child, local) = match factory {
                    Some(factory) => spawn_local(
                        services.clone(),
                        tab,
                        wake.clone(),
                        top.clone(),
                        doc_url.clone(),
                        scripting,
                        slot.rect.size(),
                        scale,
                        srcdoc,
                        parent_origin.clone(),
                        slot.spec.name.clone(),
                        factory,
                    ),
                    None => {
                        let (c, e, m, f) = spawn_child(
                            services.clone(),
                            tab,
                            wake.clone(),
                            top.clone(),
                            doc_url.clone(),
                            scripting,
                            slot.rect.size(),
                            scale,
                            srcdoc,
                            parent_origin.clone(),
                            slot.spec.name.clone(),
                        );
                        (c, e, m, f, None)
                    }
                };
                let _ = commands.send(EngineCommand::Resize {
                    viewport: slot.rect.size(),
                    scale,
                });
                let _ = commands.send(EngineCommand::SetVisible(visible));
                let _ = commands.send(EngineCommand::SetFocus(false));
                let _ = commands.send(EngineCommand::SetColorScheme(color_scheme));
                let _ = commands.send(EngineCommand::Navigate {
                    url: nav,
                    kind: LoadKind::Normal,
                    post: None,
                });
                slot.runtime = Some(FrameRuntime {
                    commands,
                    events,
                    messages,
                    from_child,
                    viewport: slot.rect.size(),
                    scale,
                    scroll: Point::ZERO,
                    local,
                });
                slot.url = url;
                slot.same_origin = same_origin;
                slot.lazy = false;
                slot.loaded = false;
                started_or_removed = true;
            }
            if let Some(rt) = &mut slot.runtime {
                let size = slot.rect.size();
                if rt.viewport != size && !size.is_empty() {
                    rt.viewport = size;
                    let _ = rt.commands.send(EngineCommand::Resize {
                        viewport: size,
                        scale: rt.scale,
                    });
                }
            }
            kept.push(slot);
        }
        self.frames = kept;
        // The old slots are dropped here: their command senders die and the
        // child engine threads exit, freeing their DOM and JS heap.
        drop(old);
        let map_changed = {
            let mut st = state.borrow_mut();
            let old_map: Vec<NodeId> = st.frame_contents.keys().copied().collect();
            st.frame_contents.clear();
            for slot in &self.frames {
                st.frame_contents.insert(slot.element, slot.content.clone());
            }
            st.frame_bridge.set_entries(self.frame_entries(&doc_url));
            let changed = old_map.len() != st.frame_contents.len()
                || old_map.iter().any(|id| !st.frame_contents.contains_key(id));
            if changed || started_or_removed {
                st.apply_frame_fragments();
                st.paint_dirty = true;
            }
            changed
        };
        if map_changed {
            self.frame_dirty = self.frame_dirty || false;
        }
    }

    /// Drain messages from the parent realm (isolated/cross-origin frame
    /// engines receive `postMessage` and frame navigations here).
    pub(crate) fn poll_frame_inbox(&mut self) {
        let Some(inbox) = self.frame_inbox.as_ref() else {
            return;
        };
        let mut messages = Vec::new();
        loop {
            match inbox.try_recv() {
                Ok(message) => messages.push(message),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        for message in messages {
            match message {
                FrameMessage::Post { json, origin } => {
                    self.with_script(|ctx| {
                        ctx.deliver_message(&json, &origin, true, None);
                    });
                }
                FrameMessage::Navigate { url } => {
                    self.navigate(url, LoadKind::Normal, None);
                }
                FrameMessage::SiblingPost { json, origin, name } => {
                    self.with_script(|ctx| {
                        ctx.deliver_sibling_message(&json, &origin, &name);
                    });
                }
                // Only ever sent child → parent.
                FrameMessage::Relay { .. } => {}
            }
        }
    }

    /// Drain child events. Run at the start of every loop turn.
    pub(crate) fn poll_frames(&mut self) {
        if self.frames.is_empty() {
            return;
        }
        // Same-origin child engines run on this thread: give each queued
        // command/timer/render a chance before draining their events.
        for slot in &mut self.frames {
            if let Some(local) = slot.runtime.as_mut().and_then(|r| r.local.as_mut()) {
                for _ in 0..8 {
                    if !local.step() {
                        break;
                    }
                }
                local.ensure_context();
            }
        }
        let mut events: Vec<(NodeId, EngineEvent)> = Vec::new();
        let mut messages: Vec<(NodeId, FrameMessage)> = Vec::new();
        for slot in &self.frames {
            let element = slot.element;
            let Some(rt) = &slot.runtime else { continue };
            loop {
                match rt.events.try_recv() {
                    Ok(event) => events.push((element, event)),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
            loop {
                match rt.from_child.try_recv() {
                    Ok(message) => messages.push((element, message)),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }
        for (element, message) in messages {
            match message {
                FrameMessage::Post { json, origin } => {
                    self.with_script(|ctx| {
                        ctx.deliver_message(&json, &origin, false, Some(element));
                    });
                }
                FrameMessage::Navigate { url } => {
                    self.navigate_frame(element, url);
                }
                FrameMessage::Relay {
                    key,
                    json,
                    target,
                    origin,
                } => {
                    if let Some(state) = self.state() {
                        let bridge = Rc::clone(&state.borrow().frame_bridge);
                        bridge.relay(element, &key, &json, &target, &origin);
                    }
                }
                // Only ever sent parent → child.
                FrameMessage::SiblingPost { .. } => {}
            }
        }
        for (element, event) in events {
            self.handle_frame_event(element, event);
        }
    }

    /// The frame list script sees (`FrameBridge`): each started frame with
    /// its current URL and origin.
    fn frame_entries(&self, doc_url: &Url) -> Vec<FrameEntry> {
        self.frames
            .iter()
            .filter_map(|slot| {
                let runtime = slot.runtime.as_ref()?;
                let opaque = slot.sandboxed && !slot.spec.allows("allow-same-origin");
                Some((
                    lumen_common::script::FrameInfo {
                        element: slot.element,
                        name: slot.spec.name.clone(),
                        url: slot.url.clone(),
                        origin: if opaque {
                            "null".to_owned()
                        } else if slot.url.scheme() == "about" {
                            // `about:blank`/`about:srcdoc` inherit the
                            // parent's origin.
                            doc_url.origin().ascii_serialization()
                        } else {
                            slot.url.origin().ascii_serialization()
                        },
                        // Script reaches a frame's document directly only
                        // when it runs in this realm's runtime.
                        same_origin: slot.same_origin && runtime.local.is_some(),
                        loaded: slot.loaded,
                    },
                    runtime.messages.clone(),
                    runtime.commands.clone(),
                ))
            })
            .collect()
    }

    fn handle_frame_event(&mut self, element: NodeId, event: EngineEvent) {
        let index = |engine: &Self| engine.frames.iter().position(|s| s.element == element);
        match event {
            EngineEvent::FrameReady(frame) => {
                let Some(i) = index(self) else { return };
                let slot = &mut self.frames[i];
                let scroll = slot.runtime.as_ref().map_or(Point::ZERO, |r| r.scroll);
                slot.content
                    .set(Some(frame.display_list), scroll, frame.document_size);
                slot.doc_size = frame.document_size;
                // The parent list itself is unchanged: re-emit it so the
                // shell damages only the frame rect (serial compare).
                self.repaint_existing_frame();
            }
            EngineEvent::LoadFinished => {
                let Some(i) = index(self) else { return };
                if self.frames[i].loaded {
                    return;
                }
                self.frames[i].loaded = true;
                self.dispatch(
                    EventTarget::Node(element),
                    DomEvent::simple("load", false, false),
                );
                self.repaint_existing_frame();
            }
            EngineEvent::LoadFailed { error, .. } => {
                // The child shows its own error page; no parent `load`, and
                // the parent's own load stops waiting for it.
                let _ = error;
                if let Some(i) = index(self) {
                    self.frames[i].loaded = true;
                }
            }
            EngineEvent::ScrollTo(point) => {
                let Some(i) = index(self) else { return };
                let slot = &mut self.frames[i];
                if let Some(rt) = &mut slot.runtime {
                    rt.scroll = point;
                    let _ = rt.commands.send(EngineCommand::ScrollPosition(point));
                }
                slot.content.set_scroll(point);
                self.repaint_existing_frame();
            }
            EngineEvent::OpenUrl {
                url,
                disposition,
                post,
            } => {
                let Some(i) = index(self) else { return };
                let slot = &self.frames[i];
                let frames_forms = !slot.sandboxed || slot.spec.allows("allow-forms");
                let popups = !slot.sandboxed || slot.spec.allows("allow-popups");
                match disposition {
                    Disposition::CurrentTab | Disposition::CurrentTabReplace => {
                        if post.is_some() && !frames_forms {
                            return;
                        }
                        if let Some(rt) = &slot.runtime {
                            let _ = rt.commands.send(EngineCommand::Navigate {
                                url,
                                kind: LoadKind::Normal,
                                post,
                            });
                        }
                    }
                    _ if popups => self.emit(EngineEvent::OpenUrl {
                        url,
                        disposition,
                        post,
                    }),
                    _ => {}
                }
            }
            // A frame's popup opens as a plain new tab (the frame realm is
            // not reachable through the shell's window routing).
            EngineEvent::OpenPopup { url, .. } => {
                let Some(i) = index(self) else { return };
                let slot = &self.frames[i];
                if !slot.sandboxed || slot.spec.allows("allow-popups") {
                    self.emit(EngineEvent::OpenUrl {
                        url,
                        disposition: Disposition::NewForegroundTab,
                        post: None,
                    });
                }
            }
            EngineEvent::WindowMessage { .. }
            | EngineEvent::CloseWindow(_)
            | EngineEvent::NavigatePopup { .. } => {}
            EngineEvent::LinkHovered(link) => self.emit(EngineEvent::LinkHovered(link)),
            EngineEvent::CursorChanged(cursor) => self.emit(EngineEvent::CursorChanged(cursor)),
            EngineEvent::Console(message) => self.emit(EngineEvent::Console(message)),
            EngineEvent::AudioPlaying(on) => self.emit(EngineEvent::AudioPlaying(on)),
            EngineEvent::KeyUnhandled(key) => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::KeyUnhandled(key));
                }
            }
            EngineEvent::TextInput(text) => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::TextInput(text));
                }
            }
            EngineEvent::SelectPopup(popup) => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::SelectPopup(popup));
                }
            }
            EngineEvent::Picker(picker) => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::Picker(picker));
                }
            }
            EngineEvent::Autofill(event) => {
                use lumen_common::autofill::AutofillEvent;
                match event {
                    // The list belongs to the focused frame; its anchor
                    // moves into this document's space.
                    AutofillEvent::Query(mut query) => {
                        if self.focus_frame != Some(element) {
                            return;
                        }
                        let Some(i) = index(self) else { return };
                        let slot = &self.frames[i];
                        let origin = self.frame_local_point(slot, Point::ZERO);
                        query.anchor.x -= origin.x;
                        query.anchor.y -= origin.y;
                        self.emit(EngineEvent::Autofill(AutofillEvent::Query(query)));
                    }
                    AutofillEvent::Hide => {
                        if self.focus_frame == Some(element) {
                            self.emit(EngineEvent::Autofill(AutofillEvent::Hide));
                        }
                    }
                    // Keyed by the frame's own origin.
                    other => self.emit(EngineEvent::Autofill(other)),
                }
            }
            EngineEvent::ValidationMessage(msg) => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::ValidationMessage(msg));
                }
            }
            EngineEvent::SetClipboard(text) => self.emit(EngineEvent::SetClipboard(text)),
            EngineEvent::ContextMenu(request) => self.emit(EngineEvent::ContextMenu(request)),
            // Find runs in the top document only.
            EngineEvent::FindReply { .. } => {}
            // Ctrl+wheel zooms the top-level viewer only.
            EngineEvent::PdfViewer => {}
            // Frames do not print on their own (`print_begin` refuses).
            EngineEvent::PrintRequest | EngineEvent::PrintJob(_) => {}
            EngineEvent::Download(request) => self.emit(EngineEvent::Download(request)),
            EngineEvent::RequestPaste => {
                if self.focus_frame == Some(element) {
                    self.emit(EngineEvent::RequestPaste);
                }
            }
            // The answer (`FilesChosen`) goes back to this frame.
            EngineEvent::FileChooser(request) => {
                self.chooser_frame = Some(element);
                self.emit(EngineEvent::FileChooser(request));
            }
            // Answered through the profile's permission store, which
            // reaches the frame's realm directly.
            EngineEvent::PermissionPrompt(prompt) => {
                self.emit(EngineEvent::PermissionPrompt(prompt))
            }
            EngineEvent::Notification(action) => self.emit(EngineEvent::Notification(action)),
            EngineEvent::Dialog(request) => {
                // Answer inside the child: a frame alert must not block the
                // tab's UI thread protocol. `confirm` is cancelled, `prompt`
                // returns "".
                if let Some(i) = index(self)
                    && let Some(rt) = self.frames[i].runtime.as_ref()
                {
                    let _ = rt.commands.send(EngineCommand::DialogReply(
                        lumen_common::msg::DialogReply::default(),
                    ));
                }
                let _ = request;
            }
            EngineEvent::Memory(memory) => {
                if let Some(i) = index(self) {
                    self.frames[i].memory = memory;
                }
            }
            // The frame's current URL (redirects, its own navigations): an
            // OAuth `authorize` frame redirected back to this origin becomes
            // readable (ASOS' silent sign-in polls its `location.href`).
            EngineEvent::NavigationCommitted { url } => {
                let Some(i) = index(self) else { return };
                if self.frames[i].url == url {
                    return;
                }
                self.frames[i].url = url;
                if let Content::Page(page) = &self.content {
                    let st = page.state.borrow();
                    let doc_url = st.doc.url.clone();
                    st.frame_bridge.set_entries(self.frame_entries(&doc_url));
                }
            }
            EngineEvent::HistoryUpdate { .. }
            | EngineEvent::HistoryTraverse(_)
            | EngineEvent::TitleChanged(_)
            | EngineEvent::LoadStarted { .. }
            | EngineEvent::Exited => {}
            // Only produced for an automation `@frame` eval.
            EngineEvent::EvalResult(result) => self.emit(EngineEvent::EvalResult(result)),
        }
    }

    /// Re-emit the parent's current list so the shell re-rasterizes a frame
    /// rect whose live content serial changed, without rebuilding the list.
    pub(crate) fn repaint_existing_frame(&mut self) {
        if !self.visible {
            return;
        }
        let (Some(list), size) = (self.last_list.as_ref(), self.last_doc_size) else {
            self.frame_dirty = true;
            return;
        };
        self.generation += 1;
        self.last_frame = Some(Instant::now());
        let frame = lumen_common::msg::Frame {
            display_list: Arc::clone(list),
            document_size: size,
            generation: self.generation,
        };
        self.emit(EngineEvent::FrameReady(frame));
    }

    /// Drop child engines whose thread ended.
    /// Some started child frame has not finished (or failed) its load.
    pub(crate) fn frames_loading(&self) -> bool {
        self.frames.iter().any(|s| s.runtime.is_some() && !s.loaded)
    }

    /// Drop every child frame (navigation, tab shutdown, crash).
    pub(crate) fn drop_frames(&mut self) {
        self.frames.clear();
        self.focus_frame = None;
        self.hover_frame = None;
        self.chooser_frame = None;
    }

    /// Translate and forward a pointer/key event into the frame under it.
    /// Returns `true` when the event was consumed by a frame.
    pub(crate) fn route_to_frame(&mut self, event: &lumen_common::msg::InputEvent) -> bool {
        use lumen_common::msg::InputEvent;
        match *event {
            InputEvent::MouseMove { pos }
            | InputEvent::MouseDown { pos, .. }
            | InputEvent::MouseUp { pos, .. } => {
                let Some(index) = self.frame_at(pos) else {
                    if matches!(event, InputEvent::MouseMove { .. })
                        && let Some(previous) = self.hover_frame.take()
                        && let Some(slot) = self.frames.iter().find(|s| s.element == previous)
                        && let Some(rt) = &slot.runtime
                    {
                        let _ = rt
                            .commands
                            .send(EngineCommand::Input(InputEvent::MouseLeave));
                    }
                    return false;
                };
                let slot = &self.frames[index];
                let local = self.frame_local_point(slot, pos);
                let Some(rt) = slot.runtime.as_ref() else {
                    return false;
                };
                let _ = rt
                    .commands
                    .send(EngineCommand::Input(translate(event, local)));
                if matches!(event, InputEvent::MouseDown { .. }) {
                    self.focus_frame = Some(slot.element);
                }
                self.hover_frame = Some(slot.element);
                true
            }
            InputEvent::MouseLeave => {
                for slot in &self.frames {
                    if let Some(rt) = &slot.runtime {
                        let _ = rt
                            .commands
                            .send(EngineCommand::Input(InputEvent::MouseLeave));
                    }
                }
                self.hover_frame = None;
                false
            }
            InputEvent::Wheel { pos, dx, dy } => {
                let Some(index) = self.frame_at(pos) else {
                    return false;
                };
                let slot = &self.frames[index];
                let local = self.frame_local_point(slot, pos);
                if let Some(rt) = &slot.runtime {
                    let _ = rt.commands.send(EngineCommand::Input(InputEvent::Wheel {
                        pos: local,
                        dx,
                        dy,
                    }));
                }
                true
            }
            InputEvent::KeyDown(_)
            | InputEvent::KeyUp(_)
            | InputEvent::Text(_)
            | InputEvent::Composition { .. }
            | InputEvent::CompositionEnd { .. } => {
                if self.focus_frame.is_none()
                    && let Some(state) = self.state()
                {
                    let focused = state.borrow().doc.focused();
                    if focused.is_some_and(|f| {
                        self.frames
                            .iter()
                            .any(|s| s.element == f && s.runtime.is_some())
                    }) {
                        self.focus_frame = focused;
                    }
                }
                let Some(element) = self.focus_frame else {
                    return false;
                };
                let Some(slot) = self.frames.iter().find(|s| s.element == element) else {
                    self.focus_frame = None;
                    return false;
                };
                let Some(rt) = &slot.runtime else {
                    return false;
                };
                let _ = rt.commands.send(EngineCommand::Input(event.clone()));
                true
            }
        }
    }

    /// The frame at `pos` (document px), if the iframe element is what the
    /// document's paint-order hit test finds there. A frame behind other
    /// content (a masthead button, a dialog) or outside its clip — or one
    /// with `pointer-events: none` — does not swallow pointer input.
    fn frame_at(&self, pos: Point) -> Option<usize> {
        if self.frames.is_empty() {
            return None;
        }
        let state = self.state()?;
        let target = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let node = st.layout.hit_test_at(pos, self.scroll)?;
            crate::input::event_path(&st.doc, node).find(|&n| {
                self.frames
                    .iter()
                    .any(|s| s.element == n && s.runtime.is_some())
            })?
        };
        self.frames
            .iter()
            .position(|s| s.element == target && s.runtime.is_some())
    }

    fn frame_local_point(&self, slot: &FrameSlot, pos: Point) -> Point {
        let scroll = slot.runtime.as_ref().map_or(Point::ZERO, |r| r.scroll);
        Point::new(
            pos.x - slot.rect.x + scroll.x,
            pos.y - slot.rect.y + scroll.y,
        )
    }

    pub(crate) fn tab_id(&self) -> TabId {
        self.out.tab_id()
    }

    /// Navigate the frame owning `element` (script `location.href`, a link
    /// inside it handled here, form target by name).
    pub(crate) fn navigate_frame(&mut self, element: NodeId, url: Url) -> bool {
        let Some(slot) = self.frames.iter().find(|s| s.element == element) else {
            return false;
        };
        let Some(rt) = &slot.runtime else {
            return false;
        };
        rt.commands
            .send(EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post: None,
            })
            .is_ok()
    }

    /// Forward the shell's file chooser answer to the frame that asked
    /// (dropped when it is gone).
    pub(crate) fn files_to_frame(&mut self, files: Vec<lumen_common::forms::SelectedFile>) {
        let Some(element) = self.chooser_frame.take() else {
            return;
        };
        if let Some(rt) = self
            .frames
            .iter()
            .find(|s| s.element == element)
            .and_then(|s| s.runtime.as_ref())
        {
            let _ = rt.commands.send(EngineCommand::FilesChosen(files));
        }
    }

    /// Route an autofill command into child frames: a chosen suggestion
    /// goes to the focused frame (`true`: consumed); a fill on load goes to
    /// every frame (each fills only documents of its origin) and stays
    /// here too (`false`).
    pub(crate) fn autofill_frame(&mut self, cmd: &lumen_common::autofill::AutofillCommand) -> bool {
        use lumen_common::autofill::AutofillCommand;
        match cmd {
            AutofillCommand::Accept { .. } => {
                let Some(element) = self.focus_frame else {
                    return false;
                };
                self.frames
                    .iter()
                    .find(|s| s.element == element)
                    .and_then(|s| s.runtime.as_ref())
                    .is_some_and(|rt| {
                        rt.commands
                            .send(EngineCommand::Autofill(cmd.clone()))
                            .is_ok()
                    })
            }
            AutofillCommand::FillLogin { .. } => {
                for rt in self.frames.iter().filter_map(|s| s.runtime.as_ref()) {
                    let _ = rt.commands.send(EngineCommand::Autofill(cmd.clone()));
                }
                false
            }
        }
    }

    /// Forward `paste` text to the focused frame.
    pub(crate) fn paste_frame(&mut self, text: &str) -> bool {
        let Some(element) = self.focus_frame else {
            return false;
        };
        let Some(slot) = self.frames.iter().find(|s| s.element == element) else {
            return false;
        };
        let Some(rt) = &slot.runtime else {
            return false;
        };
        rt.commands
            .send(EngineCommand::Paste(text.to_owned()))
            .is_ok()
    }
}

/// Accumulate a child frame's footprint into the tab total.
pub(crate) fn add_memory(
    total: &mut lumen_common::msg::TabMemory,
    child: &lumen_common::msg::TabMemory,
) {
    total.dom += child.dom;
    total.style += child.style;
    total.layout += child.layout;
    total.display += child.display;
    total.images += child.images;
    total.script += child.script;
    total.nodes = total.nodes.saturating_add(child.nodes);
}

fn translate(event: &lumen_common::msg::InputEvent, local: Point) -> lumen_common::msg::InputEvent {
    use lumen_common::msg::InputEvent;
    match *event {
        InputEvent::MouseMove { .. } => InputEvent::MouseMove { pos: local },
        InputEvent::MouseDown {
            button, modifiers, ..
        } => InputEvent::MouseDown {
            pos: local,
            button,
            modifiers,
        },
        InputEvent::MouseUp {
            button, modifiers, ..
        } => InputEvent::MouseUp {
            pos: local,
            button,
            modifiers,
        },
        ref other => other.clone(),
    }
}

/// The realm factory of a same-origin child frame engine: a realm of the
/// parent's runtime, linked to the parent's.
fn context_factory(
    realms: &Rc<dyn ChildRealms>,
    element: NodeId,
    origin: &str,
    spec: &FrameSpec,
) -> ContextFactory {
    let realms = Rc::clone(realms);
    let origin = origin.to_owned();
    let name = spec.name.clone();
    Rc::new(move |host, services| realms.create(element, &origin, &name, host, services))
}

/// What a frame started by script inherits from its parent's engine.
pub(crate) struct StartEnv {
    services: lumen_common::EngineServices,
    tab: TabId,
    wake: Sender<EngineCommand>,
    top: Option<Url>,
    scale: f32,
    visible: bool,
    color_scheme: lumen_common::style::ColorScheme,
}

impl StartEnv {
    pub(crate) fn of(engine: &Engine) -> StartEnv {
        StartEnv {
            services: engine.services.clone(),
            tab: engine.tab_id(),
            wake: engine.wake.clone(),
            top: engine.frame_top.clone(),
            scale: engine.scale,
            visible: engine.visible,
            color_scheme: engine.color_scheme,
        }
    }
}

/// Let the document's script start its same-origin `about:blank` frames
/// synchronously ([`lumen_common::script::ScriptHost::frame_starter`]):
/// browsers create an inserted iframe's browsing context, window and
/// initial document during the insertion, so `contentWindow`, a
/// `document.write` into it and the scripts written there run at once (ad
/// loaders read what those scripts set on the next line). The frame joins
/// the frame list at the next [`Engine::sync_frames`].
pub(crate) fn install_frame_starter(
    env: StartEnv,
    state: &Rc<RefCell<crate::state::DocState>>,
    realms: Rc<dyn ChildRealms>,
) {
    let weak = Rc::downgrade(state);
    let StartEnv {
        services,
        tab,
        wake,
        top,
        scale,
        visible,
        color_scheme,
    } = env;
    let starter: Rc<dyn Fn(NodeId) -> bool> = Rc::new(move |element| {
        let Some(state) = weak.upgrade() else {
            return false;
        };
        let (spec, doc_url) = {
            let st = state.borrow();
            let known = st.frame_bridge.list().iter().any(|f| f.element == element)
                || st.started_frames.iter().any(|s| s.element == element);
            if known || !st.doc.is_connected(element) {
                return false;
            }
            let Some((spec, sandboxed)) = FrameSpec::read(&st.doc, element) else {
                return false;
            };
            // Reachable from here: same origin, and script runs in it.
            let reachable =
                !sandboxed || (spec.allows("allow-same-origin") && spec.allows("allow-scripts"));
            if !spec.about_blank() || !reachable {
                return false;
            }
            (spec, st.doc.url.clone())
        };
        let origin = doc_url.origin().ascii_serialization();
        let factory = context_factory(&realms, element, &origin, &spec);
        let size = Size::new(300.0, 150.0);
        let (commands, events, messages, from_child, local) = spawn_local(
            services.clone(),
            tab,
            wake.clone(),
            top.clone().unwrap_or_else(|| doc_url.clone()),
            doc_url.clone(),
            true,
            size,
            scale,
            Some(String::new()),
            origin.clone(),
            spec.name.clone(),
            factory,
        );
        let Some(mut local) = local else {
            return false;
        };
        local.visible = visible;
        local.color_scheme = color_scheme;
        let url = Url::parse("about:blank").expect("valid URL");
        // The whole load of an empty document runs here (no fetch).
        local.navigate(url.clone(), LoadKind::Normal, None);
        if !local.ensure_context() {
            return false;
        }
        let info = lumen_common::script::FrameInfo {
            element,
            name: spec.name.clone(),
            url,
            origin,
            same_origin: true,
            loaded: true,
        };
        let mut st = state.borrow_mut();
        st.frame_bridge
            .push_entry((info, messages.clone(), commands.clone()));
        st.started_frames.push(StartedFrame {
            element,
            spec,
            runtime: FrameRuntime {
                commands,
                events,
                messages,
                from_child,
                viewport: size,
                scale,
                scroll: Point::ZERO,
                local: Some(local),
            },
        });
        true
    });
    state.borrow_mut().frame_starter = Some(starter);
}

fn frame_url_and_origin(spec: &FrameSpec, doc_url: &Url) -> (Url, bool) {
    if spec.srcdoc.is_some() {
        return (
            Url::parse("about:srcdoc").unwrap_or_else(|_| doc_url.clone()),
            true,
        );
    }
    if spec.src.is_empty() || spec.src.starts_with("about:blank") {
        return (Url::parse("about:blank").unwrap(), true);
    }
    let url = Url::parse(&spec.src).unwrap_or_else(|_| doc_url.clone());
    let same = url.origin() == doc_url.origin();
    (url, same)
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::type_complexity)]
fn spawn_local(
    services: lumen_common::EngineServices,
    tab: TabId,
    parent_wake: Sender<EngineCommand>,
    top: Url,
    referrer: Url,
    scripting: bool,
    viewport: Size,
    scale: f32,
    srcdoc: Option<String>,
    parent_origin: String,
    frame_name: String,
    factory: ContextFactory,
) -> (
    Sender<EngineCommand>,
    Receiver<EngineEvent>,
    Sender<FrameMessage>,
    Receiver<FrameMessage>,
    Option<Box<Engine>>,
) {
    let (commands, rx) = mpsc::channel::<EngineCommand>();
    let (events, event_rx) = mpsc::channel::<EngineEvent>();
    let (messages, frame_inbox) = mpsc::channel::<FrameMessage>();
    let (parent_tx, from_child) = mpsc::channel::<FrameMessage>();
    let sink = Arc::new(FrameSink {
        events,
        wake: parent_wake,
    });
    let port = crate::engine::CommandPort {
        rx,
        wake: commands.clone(),
        // Same thread: the parent owns both `commands` and the engine.
        gone: None,
    };
    let mut engine = Engine::new(services, tab, sink, port);
    engine.frame_top = Some(top);
    engine.frame_referrer = Some(referrer);
    engine.frame_scripting = Some(scripting);
    engine.frame_srcdoc = srcdoc;
    engine.frame_parent = Some(FrameParent {
        tx: parent_tx,
        origin: parent_origin,
    });
    engine.frame_name = Some(frame_name);
    engine.frame_inbox = Some(frame_inbox);
    engine.context_factory = Some(factory);
    engine.viewport = viewport;
    engine.scale = scale;
    engine.focused = false;
    (
        commands,
        event_rx,
        messages,
        from_child,
        Some(Box::new(engine)),
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_child(
    services: lumen_common::EngineServices,
    tab: TabId,
    wake: Sender<EngineCommand>,
    top: Url,
    referrer: Url,
    scripting: bool,
    viewport: Size,
    scale: f32,
    srcdoc: Option<String>,
    parent_origin: String,
    frame_name: String,
) -> (
    Sender<EngineCommand>,
    Receiver<EngineEvent>,
    Sender<FrameMessage>,
    Receiver<FrameMessage>,
) {
    let (commands, port) = crate::engine::command_channel("lumen-frame");
    let (events, event_rx) = mpsc::channel::<EngineEvent>();
    let (messages, frame_inbox) = mpsc::channel::<FrameMessage>();
    let (parent_tx, from_child) = mpsc::channel::<FrameMessage>();
    let sink = Arc::new(FrameSink {
        events,
        wake: wake.clone(),
    });
    let child_top = top.clone();
    let child_referrer = referrer.clone();
    std::thread::Builder::new()
        .name("lumen-frame".to_owned())
        .stack_size(FRAME_STACK_SIZE)
        .spawn(move || {
            let mut engine = Engine::new(services, tab, sink, port);
            engine.frame_top = Some(child_top);
            engine.frame_referrer = Some(child_referrer);
            engine.frame_scripting = Some(scripting);
            engine.frame_srcdoc = srcdoc;
            engine.frame_parent = Some(FrameParent {
                tx: parent_tx,
                origin: parent_origin,
            });
            engine.frame_name = Some(frame_name);
            engine.frame_inbox = Some(frame_inbox);
            engine.viewport = viewport;
            engine.scale = scale;
            engine.focused = false;
            engine.run();
        })
        .expect("failed to spawn frame thread");
    (commands, event_rx, messages, from_child)
}
