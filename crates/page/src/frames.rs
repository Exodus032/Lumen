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

use lumen_common::csp::{Csp, Directive};
use lumen_common::display::FrameContentRef;
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, EventSink, LoadKind, PostData, SessionEntry, TabId,
};
use lumen_common::net::{Initiator, ReferrerPolicy};
use lumen_common::script::{ChildRealms, DomEvent, EventTarget, PostedMessage, ScriptHost as _};
use lumen_common::security::{DocSecurity, FrameContainer, Sandbox, parse_origin};
use lumen_common::{Origin, Url};

use crate::engine::{Content, Engine, Waker};
use crate::targets::Place;

/// How far beyond the viewport a `loading=lazy` frame may sit before it is
/// allowed to load (the browser's lazy-load margin).
pub(crate) const LAZY_MARGIN: f32 = 3000.0;

/// A frame's current request, as read from its `<iframe>` element.
#[derive(Clone, Debug)]
pub(crate) struct FrameSpec {
    /// `src` resolved against the parent document (empty = about:blank).
    src: String,
    /// `srcdoc` present: its markup (empty string counts).
    srcdoc: Option<Arc<str>>,
    name: String,
    /// The restrictions of its own `sandbox` attribute.
    sandbox: Sandbox,
    /// The `allow` attribute.
    allow: Option<String>,
    /// Its own `referrerpolicy`.
    referrer: Option<ReferrerPolicy>,
    loading: String,
    /// An `<object>` or `<embed>`.
    plugin: bool,
}

impl PartialEq for FrameSpec {
    /// The `name` attribute does not reload the frame (it renames the
    /// browsing context), `allow` applies from the next load; everything
    /// else about the request does.
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
            && self.srcdoc == other.srcdoc
            && self.sandbox == other.sandbox
            && self.referrer == other.referrer
            && self.loading == other.loading
    }
}

impl Eq for FrameSpec {}

/// The frame elements of a document in tree order with their requests,
/// cached between rendering updates.
#[derive(Default)]
pub(crate) struct FrameSpecs {
    /// [`Document::tree_version`](lumen_common::dom::Document::tree_version)
    /// and the base URL they were read at.
    key: Option<(u64, Url)>,
    list: Vec<(NodeId, FrameSpec)>,
}

impl FrameSpecs {
    /// Read them again if the tree or the base URL changed.
    fn update(&mut self, doc: &lumen_common::dom::Document) {
        let key = (doc.tree_version(), doc.base_url());
        if self.key.as_ref() != Some(&key) {
            self.list.clear();
            self.list.extend(
                doc.shadow_including_descendants(NodeId::ROOT)
                    .filter_map(|id| Some((id, FrameSpec::read(doc, id)?))),
            );
            self.key = Some(key);
        }
    }
}

impl FrameSpec {
    /// The request of the HTML `<iframe>` `id` of `doc`; `None` for other
    /// nodes.
    fn read(doc: &lumen_common::dom::Document, id: NodeId) -> Option<FrameSpec> {
        let el = doc.element(id)?;
        if el.namespace != lumen_common::dom::Namespace::Html {
            return None;
        }
        if let Some(src) = embedded_pdf(doc, el) {
            let spec = FrameSpec {
                src,
                srcdoc: None,
                name: el.attr("name").unwrap_or("").to_owned(),
                sandbox: Sandbox::NONE,
                allow: None,
                referrer: None,
                loading: String::new(),
                plugin: true,
            };
            return Some(spec);
        }
        if !el.is("iframe") {
            return None;
        }
        let srcdoc = el.attr("srcdoc").map(Arc::from);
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
        Some(FrameSpec {
            src,
            srcdoc,
            name: el.attr("name").unwrap_or("").to_owned(),
            sandbox: el.attr("sandbox").map(Sandbox::parse).unwrap_or_default(),
            allow: el.attr("allow").map(str::to_owned),
            referrer: el.attr("referrerpolicy").and_then(ReferrerPolicy::parse),
            loading: el.attr("loading").unwrap_or("").trim().to_ascii_lowercase(),
            plugin: false,
        })
    }

    /// `about:blank`: no `src` (or `about:blank`) and no `srcdoc`.
    fn about_blank(&self) -> bool {
        self.srcdoc.is_none() && (self.src.is_empty() || self.src.starts_with("about:blank"))
    }

    /// What the frame's documents inherit in a document of `parent`.
    fn container(&self, parent: &DocSecurity, csp: Option<Arc<Csp>>) -> FrameContainer {
        let inherits = self.srcdoc.is_some() || self.about_blank();
        FrameContainer {
            sandbox: parent.sandbox | self.sandbox,
            allow: self.allow.clone(),
            csp,
            directive: if self.plugin {
                Directive::ObjectSrc
            } else {
                Directive::FrameSrc
            },
            src: if inherits {
                parent.origin.clone()
            } else {
                parse_origin(&self.src)
            },
            parent: parent.clone(),
        }
    }
}

/// The security facts of a loaded document.
pub(crate) fn doc_security(doc: &lumen_common::dom::Document) -> DocSecurity {
    match &doc.security {
        Some(security) => (**security).clone(),
        None => DocSecurity::of_url(&doc.url),
    }
}

/// Whether a message for `target` (`None`: any origin) may reach a document
/// of `origin`.
pub(crate) fn accepts(target: Option<&Origin>, origin: &Origin) -> bool {
    target.is_none_or(|t| t == origin)
}

/// The `targetOrigin` of a `postMessage` by a document of `sender` (`"*"`;
/// `""`/`"/"`: the sender's own origin; or a serialized origin).
fn post_target(target: &str, sender: &Origin) -> Option<Origin> {
    match target {
        "*" => None,
        "" | "/" => Some(sender.clone()),
        origin => Some(parse_origin(origin)),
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
    /// Deliver a `message` event with this cloned JSON data and origin, if
    /// the document then showing has the origin `target` (`None`: any).
    Post {
        message: PostedMessage,
        origin: String,
        target: Option<Origin>,
    },
    /// Navigate the frame (`contentWindow.location`).
    Navigate { url: Url, initiator: Initiator },
    /// Child → parent: the frame shows a document at `url` of `origin` now.
    Committed { url: Url, origin: Origin },
    /// Child → parent, from a frame sharing the parent's realm: it was
    /// navigated to a document with an address, which never loads there. The
    /// parent gives the frame an engine of its own for it.
    Leave {
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        entry: SessionEntry,
    },
    /// Child → parent: deliver `message` to the sibling frame `key` (its index
    /// in the parent's `frames` or its name) — `parent.frames[name]
    /// .postMessage(…)` between sibling frames (reCAPTCHA's anchor and
    /// challenge frames talk this way).
    Relay {
        key: String,
        message: PostedMessage,
        target: Option<Origin>,
        origin: String,
    },
    /// Parent → child: a relayed [`FrameMessage::Relay`] from the sibling
    /// frame named `name` (the event's `source`).
    SiblingPost {
        message: PostedMessage,
        origin: String,
        name: String,
        target: Option<Origin>,
    },
}

/// The parent side of a child realm: send messages up to the parent window.
#[derive(Clone)]
pub(crate) struct FrameParent {
    pub tx: Sender<FrameMessage>,
    pub wake: Waker,
    /// The parent document and the frame's place in it.
    pub container: FrameContainer,
}

impl FrameParent {
    /// Queue `message` for the parent and wake it.
    pub(crate) fn send(&self, message: FrameMessage) -> bool {
        let sent = self.tx.send(message).is_ok();
        self.wake.wake();
        sent
    }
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

    /// Forget the frame of `element`; whether there was one.
    pub fn remove_entry(&self, element: NodeId) -> bool {
        let mut entries = self.entries.borrow_mut();
        let before = entries.len();
        entries.retain(|(info, _, _)| info.element != element);
        entries.len() != before
    }

    pub fn list(&self) -> Vec<lumen_common::script::FrameInfo> {
        self.entries
            .borrow()
            .iter()
            .map(|(info, _, _)| info.clone())
            .collect()
    }

    /// Queue `message` for the frame; its engine compares the target origin
    /// with the document it shows on delivery.
    pub fn post_to_child(
        &self,
        element: NodeId,
        message: PostedMessage,
        target: &str,
        sender: &Origin,
    ) -> bool {
        let entries = self.entries.borrow();
        let Some((_, tx, wake)) = entries.iter().find(|(info, _, _)| info.element == element)
        else {
            return false;
        };
        let sent = tx.send(FrameMessage::Post {
            message,
            origin: sender.ascii_serialization(),
            target: post_target(target, sender),
        });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    pub fn navigate_child(&self, element: NodeId, url: Url, initiator: Initiator) -> bool {
        let entries = self.entries.borrow();
        let Some((_, tx, wake)) = entries.iter().find(|(info, _, _)| info.element == element)
        else {
            return false;
        };
        let sent = tx.send(FrameMessage::Navigate { url, initiator });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    /// `parent.frames[key].postMessage(json, target)` from a child realm:
    /// handed to the parent, which forwards it to that sibling.
    pub fn post_to_sibling(
        &self,
        key: &str,
        message: PostedMessage,
        target: &str,
        sender: &Origin,
    ) -> bool {
        let Some(parent) = &self.parent else {
            return false;
        };
        parent.send(FrameMessage::Relay {
            key: key.to_owned(),
            message,
            target: post_target(target, sender),
            origin: sender.ascii_serialization(),
        })
    }

    /// Forward a [`FrameMessage::Relay`] from child `from` to its sibling
    /// `key` (an index into the frame list or a name), which checks
    /// `target`.
    pub fn relay(
        &self,
        from: NodeId,
        key: &str,
        message: PostedMessage,
        target: Option<Origin>,
        origin: String,
    ) -> bool {
        let entries = self.entries.borrow();
        let index = key.parse::<usize>().ok().filter(|i| key == i.to_string());
        let to = match index {
            Some(i) => entries.get(i),
            None => entries.iter().find(|(info, _, _)| {
                info.element != from && !info.name.is_empty() && info.name == key
            }),
        };
        let Some((_, tx, wake)) = to else {
            return false;
        };
        let name = entries
            .iter()
            .find(|(info, _, _)| info.element == from)
            .map(|(info, _, _)| info.name.clone())
            .unwrap_or_default();
        let sent = tx.send(FrameMessage::SiblingPost {
            message,
            origin,
            name,
            target,
        });
        let _ = wake.send(EngineCommand::Wake);
        sent.is_ok()
    }

    pub fn post_to_parent(&self, message: PostedMessage, target: &str, sender: &Origin) -> bool {
        self.parent.as_ref().is_some_and(|parent| {
            parent.send(FrameMessage::Post {
                message,
                origin: sender.ascii_serialization(),
                target: post_target(target, sender),
            })
        })
    }
}

/// One `<iframe>` of the current document.
pub(crate) struct FrameSlot {
    pub element: NodeId,
    spec: FrameSpec,
    /// Its restrictions and this document's.
    sandbox: Sandbox,
    /// Child content box in the parent document (CSS px).
    pub rect: Rect,
    pub content: FrameContentRef,
    pub(crate) runtime: Option<FrameRuntime>,
    /// The child document's URL (final after redirects) and origin; until
    /// one committed, what the request makes them.
    pub url: Url,
    origin: Origin,
    /// `loading=lazy` frame not yet started.
    lazy: bool,
    /// The child's last document size (for scrollbars/metadata).
    pub doc_size: Size,
    /// `load` was already dispatched to the iframe element.
    loaded: bool,
    /// Last memory report of an isolated child engine.
    pub memory: lumen_common::msg::TabMemory,
}

impl FrameSlot {
    /// Its document is nobody's (sandboxed, `data:`, an error page).
    fn opaque_origin(&self) -> bool {
        !self.origin.is_tuple()
    }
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
    wake: Waker,
}

impl EventSink for FrameSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        let _ = self.events.send(event);
        self.wake.wake();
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
        let (specs, client, security) = {
            let mut st = state.borrow_mut();
            let st = &mut *st;
            st.frame_specs.update(&st.doc);
            let specs: Vec<(NodeId, FrameSpec, Rect)> = st
                .frame_specs
                .list
                .iter()
                .map(|(id, spec)| {
                    let id = *id;
                    let rect = st
                        .layout
                        .fragments
                        .iter()
                        .find(|f| f.node == Some(id) && !f.rect.is_empty())
                        .map(|f| f.content_box())
                        .unwrap_or_else(|| Rect::new(0.0, 0.0, 300.0, 150.0));
                    (id, spec.clone(), rect)
                })
                .collect();
            (specs, st.client(), doc_security(&st.doc))
        };
        // (Its creator's in an `about:blank` document.)
        let doc_url = client.url;
        let initiator = client.initiator;
        let page_scripting = state.borrow().scripting;
        if page_scripting && !specs.is_empty() {
            // Same-origin frames share this document's runtime; the parent
            // realm must exist before their contexts are created.
            self.ensure_context();
        }
        let parent_ctx = self.script_rc();
        let ancestors = ancestors_within(&initiator, &self.frame_ancestors);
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
        // (An element inserted again has a new frame.)
        let moved = std::mem::take(&mut state.borrow_mut().moved_frames);
        let discarded = std::mem::take(&mut state.borrow_mut().discarded_frames);
        let (mut old, gone): (Vec<FrameSlot>, Vec<FrameSlot>) = std::mem::take(&mut self.frames)
            .into_iter()
            .partition(|s| !moved.contains(&s.element));
        drop((gone, discarded));
        let mut kept: Vec<FrameSlot> = Vec::with_capacity(specs.len());
        let mut started_or_removed = false;
        for (element, spec, rect) in specs {
            // (Unless script already uses it.)
            if self.unreached(element) && !started.iter().any(|s| s.element == element) {
                continue;
            }
            let mut slot = match old
                .iter()
                .position(|s| s.element == element && s.spec == spec)
            {
                Some(pos) => {
                    let mut slot = old.swap_remove(pos);
                    slot.spec.allow.clone_from(&spec.allow);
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
                        sandbox: security.sandbox | spec.sandbox,
                        spec: spec.clone(),
                        rect,
                        content: FrameContentRef::new(),
                        // Its `load` was dispatched when script started it.
                        loaded: early.is_some(),
                        runtime: early,
                        url: Url::parse("about:blank").unwrap(),
                        origin: security.origin.clone(),
                        lazy: spec.loading == "lazy",
                        doc_size: Size::ZERO,
                        memory: lumen_common::msg::TabMemory::default(),
                    }
                }
            };
            slot.rect = rect;
            let near = !slot.lazy
                || (slot.rect.y <= scroll.y + viewport.height + LAZY_MARGIN
                    && slot.rect.max_y() >= scroll.y - LAZY_MARGIN);
            // `about:blank` (no src or `about:blank`, no srcdoc): until its realm starts here,
            // script sees a stand-in document in the parent realm; what it
            // wrote there becomes the frame's initial document. Without
            // script nothing could fill it.
            let about_blank = slot.spec.about_blank();
            if slot.runtime.is_none() && near && (!about_blank || parent_ctx.is_some()) {
                let url = frame_url(&slot.spec, &doc_url);
                let scripting = page_scripting && !slot.sandbox.contains(Sandbox::SCRIPTS);
                let inherits = slot.spec.srcdoc.is_some() || about_blank;
                let opaque = slot.sandbox.contains(Sandbox::ORIGIN);
                let srcdoc = match &slot.spec.srcdoc {
                    Some(html) => Some(html.clone()),
                    None if about_blank => Some(
                        parent_ctx
                            .as_ref()
                            .and_then(|ctx| ctx.borrow_mut().blank_frame_markup(slot.element))
                            .unwrap_or_default()
                            .into(),
                    ),
                    None => None,
                };
                // Only documents without an address share the parent's
                // thread and realm (`srcdoc`, `about:blank`), as long as
                // they have its origin: a local engine loads on the
                // parent's thread, so a `src` frame's fetches (document,
                // stylesheets) would freeze the parent page until they end.
                // Same-origin `src` frames run isolated like cross-origin
                // ones; a local frame that navigates away moves to an
                // engine of its own (`FrameMessage::Leave`).
                let factory = if inherits && !opaque {
                    child_realms.as_ref().map(|realms| {
                        context_factory(realms, slot.element, &security.origin, &slot.spec)
                    })
                } else {
                    None
                };
                let csp = state.borrow().doc.csp.clone();
                let container = slot.spec.container(&security, csp);
                let (commands, events, messages, from_child, local) = match factory {
                    Some(factory) => spawn_local(
                        services.clone(),
                        tab,
                        wake.clone(),
                        top.clone(),
                        doc_url.clone(),
                        ancestors.clone(),
                        scripting,
                        slot.rect.size(),
                        scale,
                        srcdoc,
                        container,
                        slot.spec.name.clone(),
                        &self.place,
                        factory,
                    ),
                    None => {
                        // (Script may still hold a realm of an earlier
                        // request of this element.)
                        if let Some(realms) = &child_realms {
                            realms.remove(slot.element);
                        }
                        let (c, e, m, f) = spawn_child(
                            services.clone(),
                            tab,
                            wake.clone(),
                            top.clone(),
                            doc_url.clone(),
                            ancestors.clone(),
                            scripting,
                            slot.rect.size(),
                            scale,
                            srcdoc,
                            container,
                            slot.spec.name.clone(),
                            &self.place,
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
                    url: url.clone(),
                    kind: LoadKind::Normal,
                    post: None,
                    initiator: {
                        let mut initiator = initiator.clone();
                        if let Some(policy) = spec.referrer {
                            initiator.refer_with(policy);
                        }
                        initiator
                    },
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
                slot.origin = if opaque {
                    Origin::new_opaque()
                } else if inherits {
                    security.origin.clone()
                } else {
                    url.origin()
                };
                slot.url = url;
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
            st.frame_bridge.set_entries(self.frame_entries());
            let changed = old_map.len() != st.frame_contents.len()
                || old_map.iter().any(|id| !st.frame_contents.contains_key(id));
            if changed || started_or_removed {
                st.apply_frame_fragments();
                st.repaint_all();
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
        self.frame_early.extend(inbox.try_iter());
        if !self.takes_messages() {
            return;
        }
        for message in std::mem::take(&mut self.frame_early) {
            match message {
                FrameMessage::Post {
                    message,
                    origin,
                    target,
                } => {
                    if self.accepts_message(target.as_ref()) {
                        self.with_script(|ctx| {
                            ctx.deliver_message(message, &origin, true, None);
                        });
                    }
                }
                FrameMessage::Navigate { url, initiator } => {
                    self.navigate(url, LoadKind::Normal, None, initiator);
                }
                FrameMessage::SiblingPost {
                    message,
                    origin,
                    name,
                    target,
                } => {
                    if self.accepts_message(target.as_ref()) {
                        self.with_script(|ctx| {
                            ctx.deliver_sibling_message(message, &origin, &name);
                        });
                    }
                }
                // Only ever sent child → parent.
                FrameMessage::Relay { .. }
                | FrameMessage::Committed { .. }
                | FrameMessage::Leave { .. } => {}
            }
        }
    }

    /// The queued parent messages can be processed: they wait for the
    /// document that is loading, unless one of them ends that load.
    fn takes_messages(&self) -> bool {
        !self.load_settling()
            || self
                .frame_early
                .iter()
                .any(|m| matches!(m, FrameMessage::Navigate { .. }))
    }

    /// Whether the current document may get a message for `target`. Asked on
    /// delivery: a message waits while the receiver may navigate.
    pub(crate) fn accepts_message(&self, target: Option<&Origin>) -> bool {
        self.state()
            .is_some_and(|s| accepts(target, &s.borrow().doc.origin()))
    }

    /// When [`Self::poll_frames`] next has work for a same-thread child.
    pub(crate) fn frames_due(&mut self) -> Option<Instant> {
        self.frames
            .iter_mut()
            .filter_map(|slot| slot.runtime.as_mut()?.local.as_mut())
            .filter_map(|local| local.due())
            .min()
    }

    /// When this same-thread child next has work for its parent to drive:
    /// now with a message or command queued, else its own deadline (its
    /// [`Waker`] wakes the parent too).
    fn due(&mut self) -> Option<Instant> {
        if let Some(inbox) = &self.frame_inbox {
            self.frame_early.extend(inbox.try_iter());
        }
        if (!self.frame_early.is_empty() && self.takes_messages()) || self.cmds.queued() {
            return Some(Instant::now());
        }
        self.deadline()
    }

    /// Let a frame of this origin act on what it was sent before this
    /// document goes on, as in a browser where both share the event loop.
    pub(crate) fn run_frame(&mut self, element: NodeId) {
        let local = self
            .frames
            .iter_mut()
            .find(|s| s.element == element)
            .and_then(|s| s.runtime.as_mut()?.local.as_mut());
        if let Some(local) = local {
            local.catch_up();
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
                    if !local.step() || local.due().is_none_or(|t| t > Instant::now()) {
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
                FrameMessage::Post {
                    message,
                    origin,
                    target,
                } => {
                    if self.accepts_message(target.as_ref()) {
                        self.with_script(|ctx| {
                            ctx.deliver_message(message, &origin, false, Some(element));
                        });
                    }
                }
                FrameMessage::Committed { url, origin } => {
                    if let Some(slot) = self.frames.iter_mut().find(|s| s.element == element) {
                        slot.url = url;
                        slot.origin = origin;
                    }
                    self.update_frame_entries();
                }
                FrameMessage::Leave {
                    url,
                    kind,
                    post,
                    initiator,
                    entry,
                } => self.isolate_frame(element, url, kind, post, initiator, entry),
                FrameMessage::Relay {
                    key,
                    message,
                    target,
                    origin,
                } => {
                    if let Some(state) = self.state() {
                        let bridge = Rc::clone(&state.borrow().frame_bridge);
                        bridge.relay(element, &key, message, target, origin);
                    }
                }
                // Only ever sent parent → child.
                FrameMessage::SiblingPost { .. } | FrameMessage::Navigate { .. } => {}
            }
        }
        for (element, event) in events {
            self.handle_frame_event(element, event);
        }
    }

    /// Move the frame `element` out of this document's realm for the
    /// navigation to `url`: a fresh engine on its own thread loads it, the
    /// realm that shared our runtime goes away and script here is left with
    /// the cross-realm window proxy.
    fn isolate_frame(
        &mut self,
        element: NodeId,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        entry: SessionEntry,
    ) {
        let Some(state) = self.state() else { return };
        let Some(i) = self.frames.iter().position(|s| s.element == element) else {
            return;
        };
        let (client, security, scripting, realms) = {
            let st = state.borrow();
            (
                st.client(),
                doc_security(&st.doc),
                st.scripting,
                st.child_realms.clone(),
            )
        };
        let slot = &self.frames[i];
        let size = slot.rect.size();
        let (commands, events, messages, from_child) = spawn_child(
            self.services.clone(),
            self.tab_id(),
            self.wake.clone(),
            self.frame_top.clone().unwrap_or_else(|| client.url.clone()),
            client.url,
            ancestors_within(&client.initiator, &self.frame_ancestors),
            scripting && !slot.sandbox.contains(Sandbox::SCRIPTS),
            size,
            self.scale,
            None,
            slot.spec
                .container(&security, state.borrow().doc.csp.clone()),
            slot.spec.name.clone(),
            &self.place,
        );
        for command in [
            EngineCommand::Resize {
                viewport: size,
                scale: self.scale,
            },
            EngineCommand::SetVisible(self.visible),
            EngineCommand::SetFocus(self.focused && self.focus_frame == Some(element)),
            EngineCommand::SetColorScheme(self.color_scheme),
            EngineCommand::SetSessionEntry(entry),
            EngineCommand::Navigate {
                url: url.clone(),
                kind,
                post,
                initiator,
            },
        ] {
            let _ = commands.send(command);
        }
        let scale = self.scale;
        let slot = &mut self.frames[i];
        slot.origin = url.origin();
        slot.url = url;
        slot.loaded = false;
        let left = slot.runtime.replace(FrameRuntime {
            commands,
            events,
            messages,
            from_child,
            viewport: size,
            scale,
            scroll: Point::ZERO,
            local: None,
        });
        if let Some(realms) = realms {
            realms.remove(element);
        }
        drop(left);
        self.update_frame_entries();
    }

    /// Hand script the current frame list.
    fn update_frame_entries(&self) {
        if let Some(state) = self.state() {
            let entries = self.frame_entries();
            state.borrow().frame_bridge.set_entries(entries);
        }
    }

    /// The frame list script sees (`FrameBridge`): each started frame with
    /// its current URL and origin.
    fn frame_entries(&self) -> Vec<FrameEntry> {
        self.frames
            .iter()
            .filter_map(|slot| {
                let runtime = slot.runtime.as_ref()?;
                Some((
                    lumen_common::script::FrameInfo {
                        element: slot.element,
                        name: slot.spec.name.clone(),
                        url: slot.url.clone(),
                        origin: slot.origin.ascii_serialization(),
                        // Script reaches a frame's document directly only
                        // when it runs in this realm's runtime.
                        same_origin: runtime.local.is_some(),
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
                // the parent's own load stops waiting for it. A refused
                // document does fire `load`, so that the page cannot tell
                // (whether the user is signed in, say).
                if let Some(i) = index(self)
                    && !std::mem::replace(&mut self.frames[i].loaded, true)
                    && matches!(error, lumen_common::Error::Blocked(_))
                {
                    self.dispatch(
                        EventTarget::Node(element),
                        DomEvent::simple("load", false, false),
                    );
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
                initiator,
            } => {
                // (A document runs its own `javascript:` URLs itself.)
                if url.scheme() == "javascript" {
                    return;
                }
                let Some(i) = index(self) else { return };
                let slot = &self.frames[i];
                let sandbox = slot.sandbox;
                match disposition {
                    Disposition::CurrentTab | Disposition::CurrentTabReplace => {
                        if let Some(rt) = &slot.runtime {
                            let _ = rt.commands.send(EngineCommand::Navigate {
                                url,
                                kind: LoadKind::Normal,
                                post,
                                initiator,
                            });
                        }
                    }
                    _ => self.open_from_frame(sandbox, url, disposition, post, initiator),
                }
            }
            // (From a sandboxed frame further down.)
            EngineEvent::OpenSandboxed {
                url,
                disposition,
                post,
                initiator,
                sandbox,
            } => self.open_from_frame(sandbox, url, disposition, post, initiator),
            // A frame's popup opens as a plain new tab (the frame realm is
            // not reachable through the shell's window routing).
            EngineEvent::OpenPopup {
                url,
                post,
                initiator,
                ..
            } => {
                let Some(i) = index(self) else { return };
                let sandbox = self.frames[i].sandbox;
                let disposition = Disposition::NewForegroundTab;
                self.open_from_frame(sandbox, url, disposition, post, initiator);
            }
            EngineEvent::WindowMessage { .. }
            | EngineEvent::CloseWindow(_)
            | EngineEvent::NavigatePopup { .. } => {}
            EngineEvent::LinkHovered(link) => self.emit(EngineEvent::LinkHovered(link)),
            EngineEvent::CursorChanged(cursor) => self.emit(EngineEvent::CursorChanged(cursor)),
            EngineEvent::Console(message) => self.emit(EngineEvent::Console(message)),
            EngineEvent::AudioPlaying(on) => self.emit(EngineEvent::AudioPlaying(on)),
            EngineEvent::PointerLock(wanted) => {
                if wanted.is_some() {
                    self.pointer.lock_frame = Some(element);
                }
                self.emit(EngineEvent::PointerLock(wanted));
            }
            EngineEvent::DragOperation(operation) => self.frame_drag_operation(element, operation),
            EngineEvent::KeyUnhandled(key) => {
                if self.focus_frame == Some(element) {
                    self.frame_key_unhandled(key);
                }
            }
            EngineEvent::TextInput(mut text) => {
                if self.focus_frame == Some(element) {
                    if let Some(t) = &mut text {
                        t.caret = self.frame_to_page(element, t.caret);
                        t.clip = self.frame_to_page(element, t.clip);
                    }
                    self.emit(EngineEvent::TextInput(text));
                }
            }
            // Their anchors move into this document's space.
            EngineEvent::SelectPopup(mut popup) => {
                if self.focus_frame == Some(element) {
                    if let Some(p) = &mut popup {
                        p.anchor = self.frame_to_page(element, p.anchor);
                    }
                    self.emit(EngineEvent::SelectPopup(popup));
                }
            }
            EngineEvent::Picker(mut picker) => {
                if self.focus_frame == Some(element) {
                    if let Some(p) = &mut picker {
                        p.anchor = self.frame_to_page(element, p.anchor);
                    }
                    self.emit(EngineEvent::Picker(picker));
                }
            }
            EngineEvent::Autofill(event) => {
                use lumen_common::autofill::AutofillEvent;
                // A sandboxed frame has an opaque origin, whatever its URL:
                // it neither gets nor saves credentials.
                let opaque = index(self).is_some_and(|i| self.frames[i].opaque_origin());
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
                        if opaque {
                            query.login = None;
                        }
                        self.emit(EngineEvent::Autofill(AutofillEvent::Query(query)));
                    }
                    AutofillEvent::Hide => {
                        if self.focus_frame == Some(element) {
                            self.emit(EngineEvent::Autofill(AutofillEvent::Hide));
                        }
                    }
                    // Chrome fills on load only in frames of this
                    // document's origin (never cross-origin iframes).
                    AutofillEvent::LoginForm { origin } => {
                        let same = self.state().is_some_and(|s| {
                            s.borrow().doc.url.origin().ascii_serialization() == origin
                        });
                        if same && !opaque {
                            self.emit(EngineEvent::Autofill(AutofillEvent::LoginForm { origin }));
                        }
                    }
                    // Keyed by the frame's own origin.
                    AutofillEvent::Submitted(mut form) => {
                        if opaque {
                            form.credential = None;
                        }
                        self.emit(EngineEvent::Autofill(AutofillEvent::Submitted(form)));
                    }
                    AutofillEvent::ScriptLogin { .. } if opaque => {}
                    AutofillEvent::ScriptLogin { .. } => self.emit(EngineEvent::Autofill(event)),
                }
            }
            EngineEvent::ValidationMessage(mut msg) => {
                if self.focus_frame == Some(element) {
                    if let Some(m) = &mut msg {
                        m.anchor = self.frame_to_page(element, m.anchor);
                    }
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
                self.chooser_frames.push((request.id, element));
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
            // The frame's URL changed within its document (new documents
            // report theirs with their origin: `FrameMessage::Committed`).
            EngineEvent::NavigationCommitted { url } | EngineEvent::HistoryUpdate { url, .. } => {
                let Some(i) = index(self) else { return };
                let slot = &mut self.frames[i];
                // (Messages overtake events: this may be about the document
                // before the current one.)
                if slot.url == url || url.origin() != slot.origin {
                    return;
                }
                slot.url = url;
                self.update_frame_entries();
            }
            // `location.reload()` in the frame. (Frames are not part of the
            // tab's session history: other traversals do nothing.)
            EngineEvent::HistoryTraverse(0) => {
                if let Some(i) = index(self)
                    && let Some(rt) = &self.frames[i].runtime
                {
                    let url = self.frames[i].url.clone();
                    let _ = rt.commands.send(EngineCommand::Navigate {
                        // (Of a document without an address its engine
                        // knows better: `Engine::document_initiator`.)
                        initiator: match url.scheme() {
                            "file" => Initiator::LocalFile,
                            _ => Initiator::Origin(self.frames[i].origin.clone().into()),
                        },
                        url,
                        kind: LoadKind::ScriptReload,
                        post: None,
                    });
                }
            }
            EngineEvent::HistoryTraverse(_)
            | EngineEvent::ScrollRestoration(_)
            | EngineEvent::TitleChanged(_)
            | EngineEvent::LoadStarted { .. }
            | EngineEvent::DocumentOrigin(_)
            | EngineEvent::NavigationEntry { .. }
            | EngineEvent::NavigationState { .. }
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
        self.chooser_frames.clear();
    }

    /// Translate and forward a pointer/key event into the frame under it.
    /// Returns `true` when the event was consumed by a frame.
    pub(crate) fn route_to_frame(&mut self, event: &lumen_common::msg::InputEvent) -> bool {
        use lumen_common::msg::{InputEvent, MouseButton};
        // A drag keeps the pointer and the keyboard (Escape).
        if self.pointer.drag.is_some() {
            return false;
        }
        match *event {
            InputEvent::MouseMove { pos }
            | InputEvent::MouseDown { pos, .. }
            | InputEvent::MouseUp { pos, .. } => {
                // Whoever got the press gets what follows until the release.
                if let InputEvent::MouseDown { button, .. } = event {
                    // (A new press of a button ends one whose release was
                    // lost.)
                    self.pointer.buttons &= !crate::input::button_bit(*button);
                    self.pointer.press_frame = None;
                }
                if self.pointer.buttons != 0 {
                    return false;
                }
                let pressed = self.pointer.press_frame.and_then(|f| {
                    let at = self.frames.iter().position(|s| s.element == f)?;
                    self.frames[at].runtime.is_some().then_some(at)
                });
                match event {
                    InputEvent::MouseUp {
                        button: MouseButton::Left,
                        ..
                    } => self.pointer.press_frame = None,
                    InputEvent::MouseDown {
                        button: MouseButton::Left,
                        ..
                    } => {
                        let frame = self.frame_at(pos).map(|i| self.frames[i].element);
                        self.pointer.press_frame = frame;
                    }
                    _ => {}
                }
                let Some(index) = pressed.or_else(|| self.frame_at(pos)) else {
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
                let element = slot.element;
                let _ = rt
                    .commands
                    .send(EngineCommand::Input(translate(event, local)));
                if matches!(event, InputEvent::MouseDown { .. }) {
                    self.enter_frame(element);
                }
                self.hover_frame = Some(element);
                true
            }
            InputEvent::LockedMove { .. } => false,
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
                let focused = self.state().and_then(|s| s.borrow().doc.focused());
                if self.focus_frame != focused {
                    // Script moved the focus out of the frame.
                    self.leave_frame();
                }
                if self.focus_frame.is_none()
                    && let Some(frame) = focused.filter(|&f| self.runtime_of(f).is_some())
                {
                    self.focus_frame = focused;
                    self.send_to_frame(frame, EngineCommand::SetFocus(self.focused));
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

    /// A frame restricted by `sandbox` opens `url` in a new tab: not at all
    /// without `allow-popups`, sandboxed like the frame without
    /// `allow-popups-to-escape-sandbox`.
    fn open_from_frame(
        &self,
        sandbox: Sandbox,
        url: Url,
        disposition: Disposition,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        if sandbox.contains(Sandbox::POPUPS) {
            return;
        }
        self.emit(if sandbox.contains(Sandbox::POPUPS_INHERIT) {
            EngineEvent::OpenSandboxed {
                url,
                disposition,
                post,
                initiator,
                sandbox,
            }
        } else {
            EngineEvent::OpenUrl {
                url,
                disposition,
                post,
                initiator,
            }
        });
    }

    /// Forward the shell's file chooser answer to the frame that asked
    /// (dropped when it is gone).
    pub(crate) fn files_to_frame(
        &self,
        element: NodeId,
        id: u64,
        files: Vec<lumen_common::forms::SelectedFile>,
    ) {
        if let Some(rt) = self
            .frames
            .iter()
            .find(|s| s.element == element)
            .and_then(|s| s.runtime.as_ref())
        {
            let _ = rt.commands.send(EngineCommand::FilesChosen(id, files));
        }
    }

    /// Route an autofill command into child frames: a chosen suggestion
    /// goes to the focused frame (`true`: consumed); a fill on load goes to
    /// the same-origin frames of a same-origin document and stays here too
    /// (`false`).
    pub(crate) fn autofill_frame(&mut self, cmd: &lumen_common::autofill::AutofillCommand) -> bool {
        use lumen_common::autofill::AutofillCommand;
        match cmd {
            AutofillCommand::Accept { .. } | AutofillCommand::Preview { .. } => {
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
            AutofillCommand::FillLogin { origin, .. } => {
                // Same-origin frames only (see the `LoginForm` forwarding).
                let same = self
                    .state()
                    .is_some_and(|s| s.borrow().doc.origin().ascii_serialization() == *origin);
                if same {
                    for slot in &self.frames {
                        if let Some(rt) = &slot.runtime
                            && !slot.opaque_origin()
                            && slot.origin.ascii_serialization() == *origin
                        {
                            let _ = rt.commands.send(EngineCommand::Autofill(cmd.clone()));
                        }
                    }
                }
                false
            }
        }
    }

    /// A rectangle of the frame's document in this one's space.
    fn frame_to_page(&self, element: NodeId, rect: Rect) -> Rect {
        let Some(slot) = self.frames.iter().find(|s| s.element == element) else {
            return rect;
        };
        let origin = self.frame_local_point(slot, Point::ZERO);
        Rect::new(
            rect.x - origin.x,
            rect.y - origin.y,
            rect.width,
            rect.height,
        )
    }

    /// `pos` of this document in the space of the frame's.
    pub(crate) fn to_frame(&self, element: NodeId, pos: Point) -> Point {
        self.frames
            .iter()
            .find(|s| s.element == element)
            .map_or(pos, |slot| self.frame_local_point(slot, pos))
    }

    /// The iframe element whose document is at `pos`.
    pub(crate) fn frame_element_at(&self, pos: Point) -> Option<NodeId> {
        self.frame_at(pos).map(|i| self.frames[i].element)
    }

    fn runtime_of(&self, element: NodeId) -> Option<&FrameRuntime> {
        self.frames
            .iter()
            .find(|s| s.element == element)?
            .runtime
            .as_ref()
    }

    /// Whether the frame `element` shows a document of its own.
    pub(crate) fn has_child_engine(&self, element: NodeId) -> bool {
        self.runtime_of(element).is_some()
    }

    pub(crate) fn send_to_frame(&self, element: NodeId, command: EngineCommand) {
        if let Some(rt) = self.runtime_of(element) {
            let _ = rt.commands.send(command);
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
    origin: &Origin,
    spec: &FrameSpec,
) -> ContextFactory {
    let realms = Rc::clone(realms);
    let origin = origin.ascii_serialization();
    let name = spec.name.clone();
    Rc::new(move |host, services| realms.create(element, &origin, &name, host, services))
}

/// What a frame started by script inherits from its parent's engine.
pub(crate) struct StartEnv {
    services: lumen_common::EngineServices,
    tab: TabId,
    wake: Waker,
    top: Option<Url>,
    ancestors: Vec<Origin>,
    scale: f32,
    visible: bool,
    color_scheme: lumen_common::style::ColorScheme,
    place: Place,
}

impl StartEnv {
    pub(crate) fn of(engine: &Engine) -> StartEnv {
        StartEnv {
            services: engine.services.clone(),
            tab: engine.tab_id(),
            wake: engine.wake.clone(),
            top: engine.frame_top.clone(),
            ancestors: engine.frame_ancestors.clone(),
            scale: engine.scale,
            visible: engine.visible,
            color_scheme: engine.color_scheme,
            place: engine.place.clone(),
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
        ancestors,
        scale,
        visible,
        color_scheme,
        place,
    } = env;
    let starter: Rc<dyn Fn(NodeId, bool) -> bool> = Rc::new(move |element, inserted| {
        let Some(state) = weak.upgrade() else {
            return false;
        };
        if inserted {
            let mut st = state.borrow_mut();
            let st = &mut *st;
            let listed = st.frame_bridge.remove_entry(element);
            match st.started_frames.iter().position(|s| s.element == element) {
                Some(i) => st.discarded_frames.push(st.started_frames.swap_remove(i)),
                None if listed => st.moved_frames.push(element),
                None => {}
            }
            if listed {
                realms.remove(element);
            }
        }
        let (spec, client, security) = {
            let st = state.borrow();
            let known = st.frame_bridge.list().iter().any(|f| f.element == element)
                || st.started_frames.iter().any(|s| s.element == element);
            if known || !st.doc.is_connected(element) {
                return false;
            }
            let Some(spec) = FrameSpec::read(&st.doc, element) else {
                return false;
            };
            // Reachable from here: same origin.
            let security = doc_security(&st.doc);
            if !spec.about_blank() || (security.sandbox | spec.sandbox).contains(Sandbox::ORIGIN) {
                return false;
            }
            (spec, st.client(), security)
        };
        let scripting = !(security.sandbox | spec.sandbox).contains(Sandbox::SCRIPTS);
        let doc_url = client.url;
        let initiator = client.initiator;
        let factory = context_factory(&realms, element, &security.origin, &spec);
        let size = Size::new(300.0, 150.0);
        let (commands, events, messages, from_child, local) = spawn_local(
            services.clone(),
            tab,
            wake.clone(),
            top.clone().unwrap_or_else(|| doc_url.clone()),
            doc_url.clone(),
            ancestors_within(&initiator, &ancestors),
            scripting,
            size,
            scale,
            Some(Arc::from("")),
            spec.container(&security, state.borrow().doc.csp.clone()),
            spec.name.clone(),
            &place,
            factory,
        );
        let Some(mut local) = local else {
            return false;
        };
        local.visible = visible;
        local.color_scheme = color_scheme;
        let url = Url::parse("about:blank").expect("valid URL");
        // The whole load of an empty document runs here (no fetch).
        local.navigate(url.clone(), LoadKind::Normal, None, initiator);
        if !local.ensure_context() {
            return false;
        }
        let info = lumen_common::script::FrameInfo {
            element,
            name: spec.name.clone(),
            url,
            origin: security.origin.ascii_serialization(),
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

/// `Engine::frame_ancestors` of a frame in the document `parent`, itself
/// in `ancestors`.
fn ancestors_within(parent: &Initiator, ancestors: &[Origin]) -> Vec<Origin> {
    let parent = match parent {
        Initiator::Origin(source) => source.origin.clone(),
        Initiator::Browser | Initiator::LocalFile => Origin::new_opaque(),
    };
    std::iter::once(parent)
        .chain(ancestors.iter().cloned())
        .collect()
}

/// The URL the frame first navigates to.
fn frame_url(spec: &FrameSpec, doc_url: &Url) -> Url {
    if spec.srcdoc.is_some() {
        return Url::parse("about:srcdoc").expect("valid URL");
    }
    if spec.about_blank() {
        return Url::parse("about:blank").expect("valid URL");
    }
    Url::parse(&spec.src).unwrap_or_else(|_| doc_url.clone())
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::type_complexity)]
fn spawn_local(
    services: lumen_common::EngineServices,
    tab: TabId,
    parent_wake: Waker,
    top: Url,
    referrer: Url,
    ancestors: Vec<Origin>,
    scripting: bool,
    viewport: Size,
    scale: f32,
    srcdoc: Option<Arc<str>>,
    container: FrameContainer,
    frame_name: String,
    place: &Place,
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
        wake: parent_wake.clone(),
    });
    let port = crate::engine::CommandPort {
        rx,
        wake: Waker::new(commands.clone(), Some(parent_wake.clone())),
        // Same thread: the parent owns both `commands` and the engine.
        gone: None,
    };
    let place = place.of_frame(&frame_name, container.src.clone(), port.wake.clone());
    let mut engine = Engine::new(services, tab, sink, port);
    engine.place = place;
    engine.frame_top = Some(top);
    engine.frame_referrer = Some(referrer);
    engine.frame_ancestors = ancestors;
    engine.frame_scripting = Some(scripting);
    engine.frame_srcdoc = srcdoc;
    engine.frame_parent = Some(FrameParent {
        tx: parent_tx,
        wake: parent_wake,
        container,
    });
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
    wake: Waker,
    top: Url,
    referrer: Url,
    ancestors: Vec<Origin>,
    scripting: bool,
    viewport: Size,
    scale: f32,
    srcdoc: Option<Arc<str>>,
    container: FrameContainer,
    frame_name: String,
    place: &Place,
) -> (
    Sender<EngineCommand>,
    Receiver<EngineEvent>,
    Sender<FrameMessage>,
    Receiver<FrameMessage>,
) {
    let (commands, port) = crate::engine::command_channel("lumen-frame");
    let place = place.of_frame(&frame_name, container.src.clone(), port.wake.clone());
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
        .stack_size(crate::TAB_STACK_SIZE)
        .spawn(move || {
            let mut engine = Engine::new(services, tab, sink, port);
            engine.place = place;
            engine.frame_top = Some(child_top);
            engine.frame_referrer = Some(child_referrer);
            engine.frame_ancestors = ancestors;
            engine.frame_scripting = Some(scripting);
            engine.frame_srcdoc = srcdoc;
            engine.frame_parent = Some(FrameParent {
                tx: parent_tx,
                wake,
                container,
            });
            engine.frame_inbox = Some(frame_inbox);
            engine.viewport = viewport;
            engine.scale = scale;
            engine.focused = false;
            engine.run();
        })
        .expect("failed to spawn frame thread");
    (commands, event_rx, messages, from_child)
}
