//! Nested browsing contexts (`<iframe>`).
//!
//! Each frame is a real nested document loaded through the same pipeline as a
//! tab, by a child [`Engine`] (its own DOM, styles, layout, paint list and
//! script realm). One whose document has this document's origin is run by this
//! engine and its realm is in this document's JS runtime, so that script on
//! either side reaches the other's objects; any other stands on its own, on
//! the thread its origin has among the documents that can reach each other
//! ([`crate::host`]). The origin is known for certain when the response is
//! there: if it belongs elsewhere, the response goes to another engine there
//! ([`Arrival`]).
//!
//! The parent feeds a child commands (`Navigate`, `Input`, `Resize`,
//! `SetVisible`, …) and receives its events through a private channel. The
//! child's last `FrameReady` list is placed in the parent's display list as a
//! live [`DisplayItem::Frame`]; its scroll is the child's own. Nothing is
//! rebuilt in the parent when the child repaints: the shared
//! [`FrameContentRef`] is updated in place and the shell damages the frame
//! rect by comparing serials (mirroring video surfaces).
//!
//! Browser facts owned here: `src`/`srcdoc`/`about:blank` selection, referrer
//! and top-level URL, `sandbox` basics (`allow-scripts`, `allow-same-origin`,
//! `allow-forms`, `allow-popups`), `loading=lazy`, the iframe `load` event,
//! frame navigation (link clicks, `location.href`, `src` changes) and
//! teardown with the element/document.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use lumen_common::csp::{Csp, Directive};
use lumen_common::display::{DisplayList, FrameContentRef, Gap};
use lumen_common::dom::NodeId;
use lumen_common::embed::Embedded;
use lumen_common::farewell::Hold;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::msg::{
    DialogKind, Disposition, EngineCommand, EngineEvent, EventSink, LoadKind, PostData, TabId,
};
use lumen_common::net::{Initiator, ReferrerPolicy};
use lumen_common::script::{
    ChildRealms, DomEvent, EventDetail, EventTarget, Leave, ScriptHost as _,
};
use lumen_common::security::{DocSecurity, FrameContainer, Sandbox, parse_origin};
use lumen_common::style::Color;
use lumen_common::{Origin, Url};

use crate::abroad::{FrameStart, Journey};
use crate::engine::{CommandPort, Commands, Content, Engine, Outbox, Waker};
use crate::group::Place;
use crate::host::{Host, HostLink, Reservation};
use crate::pipeline::Arrival;

/// How far beyond the viewport a `loading=lazy` frame may sit, along either
/// axis, before it is allowed to load: Chrome's distance on a fast
/// connection.
const LAZY_MARGIN: f32 = 2500.0;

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
        // (`srcdoc` goes first: what `src` is does not matter then.)
        (self.src == other.src || self.srcdoc.is_some())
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
                doc.frame_elements()
                    .into_iter()
                    .filter_map(|id| Some((id, FrameSpec::read(doc, id)?))),
            );
            self.key = Some(key);
        }
    }
}

impl FrameSpec {
    /// Whether `other` is another document for the same frame.
    fn same_frame(&self, other: &FrameSpec) -> bool {
        self.sandbox == other.sandbox && self.plugin == other.plugin
    }

    /// The request of the HTML `<iframe>` or `<frame>` `id` of `doc`; `None` for other
    /// nodes.
    fn read(doc: &lumen_common::dom::Document, id: NodeId) -> Option<FrameSpec> {
        let el = doc.element(id)?;
        if el.namespace != lumen_common::dom::Namespace::Html {
            return None;
        }
        if let Some(Embedded::Frame(src) | Embedded::Svg(src)) = doc.embedded(id) {
            let spec = FrameSpec {
                src: src.as_str().to_owned(),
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
        if !el.is_frame() {
            return None;
        }
        // (A `<frame>` has only a `src` and a name.)
        let attr = |name: &str| el.attr(name).filter(|_| el.is("iframe"));
        let srcdoc = attr("srcdoc").map(Arc::from);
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
            sandbox: attr("sandbox").map(Sandbox::parse).unwrap_or_default(),
            allow: match attr("allowfullscreen").or(attr("webkitallowfullscreen")) {
                // (Listed last: `allow` knows better.)
                Some(_) => Some(format!("{}; fullscreen *", attr("allow").unwrap_or(""))),
                None => attr("allow").map(str::to_owned),
            },
            referrer: attr("referrerpolicy").and_then(ReferrerPolicy::parse),
            loading: attr("loading").unwrap_or("").trim().to_ascii_lowercase(),
            plugin: false,
        })
    }

    /// `about:blank`: no `src` (or `about:blank`) and no `srcdoc`.
    fn about_blank(&self) -> bool {
        self.srcdoc.is_none() && (self.src.is_empty() || self.src.starts_with("about:blank"))
    }

    /// Whether its first document will have the origin of its parent
    /// document of `parent`, as far as the URL tells.
    fn shares(&self, parent: &DocSecurity) -> bool {
        !(parent.sandbox | self.sandbox).contains(Sandbox::ORIGIN)
            && (self.srcdoc.is_some()
                || self.about_blank()
                || Url::parse(&self.src).is_ok_and(|url| url.origin() == parent.origin))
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

/// A same-origin frame its parent's script started synchronously
/// ([`install_frame_starter`]), waiting for the next
/// [`Engine::sync_frames`] to take it into the frame list.
pub(crate) struct StartedFrame {
    element: NodeId,
    spec: FrameSpec,
    runtime: FrameRuntime,
    /// Its `load` was dispatched.
    loaded: bool,
}

/// Messages between a parent document's engine and that of one child frame.
pub(crate) enum FrameMessage {
    /// Parent → child: fire `beforeunload` and answer whether the document or
    /// one in it objects. The threads `askers` wait for that.
    Ask {
        answer: Sender<bool>,
        askers: Vec<HostLink>,
    },
    /// Parent → child: the element asks for something else now, which the
    /// next `Navigate` command loads.
    Renewed {
        srcdoc: Option<Arc<str>>,
        container: Box<FrameContainer>,
    },
    /// Parent → child: whether anyone can see the frame.
    InView(InView),
    /// Parent → child: something outside has the focus, nothing here.
    Unfocused,
    /// Child → parent: the frame shows a document at `url` of `origin` now.
    Committed { url: Url, origin: Origin },
    /// The document the frame navigated to is here, and it belongs in
    /// another engine. Child → parent: the parent gives the frame that one;
    /// parent → child: this is its document.
    Arrived(Box<Arrival>),
    /// Child → parent: a frame that ran in another process goes on here, at
    /// this address.
    Home(Url, Box<Journey>),
}

/// Whether anyone can see a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InView {
    /// Its box is in the viewport, and so are the frames around it.
    pub shown: bool,
    /// It is not, and its document is of another origin than the one around
    /// it: as in Chromium it gets no rendering updates (animation frames,
    /// style, layout, paint). Its timers and messages go on.
    pub throttled: bool,
}

impl InView {
    pub const SHOWN: InView = InView {
        shown: true,
        throttled: false,
    };
}

/// The parent side of a child realm: send messages up to the parent window.
#[derive(Clone)]
pub(crate) struct FrameParent {
    pub tx: Sender<FrameMessage>,
    pub(crate) place: Arc<crate::observe::FramePlace>,
    pub wake: Waker,
    /// The parent document and the frame's place in it.
    pub container: FrameContainer,
    /// Who made the frame: the parent document as the initiator of its
    /// first navigation.
    pub creator: Initiator,
    /// The parent runs script: a document of its origin belongs in its
    /// runtime.
    pub scripted: bool,
}

impl FrameParent {
    /// Queue `message` for the parent and wake it.
    pub(crate) fn send(&self, message: FrameMessage) -> bool {
        let sent = self.tx.send(message).is_ok();
        self.wake.wake();
        sent
    }
}

/// Creates the script realm of a same-origin child frame in its parent's
/// QuickJS runtime.
pub(crate) type ContextFactory = Rc<
    dyn Fn(
        Rc<std::cell::RefCell<dyn lumen_common::script::ScriptHost>>,
        &lumen_common::EngineServices,
    ) -> Option<Box<dyn lumen_common::script::ScriptContext>>,
>;

/// One child frame as script sees it, with its message and command senders.
pub(crate) struct FrameEntry {
    info: lumen_common::script::FrameInfo,
    messages: Sender<FrameMessage>,
    commands: Sender<EngineCommand>,
    /// Its engine, if this document's runs it.
    local: Option<Weak<RefCell<Engine>>>,
}

/// Script's view of this document's child frames (`frame_list`), updated by
/// the engine as frames load and navigate.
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

    /// What reaches the frames this document's engine does not run, with their
    /// browsing contexts.
    pub fn elsewhere(&self) -> Vec<(u32, Sender<FrameMessage>, Sender<EngineCommand>)> {
        let entries = self.entries.borrow();
        let elsewhere = entries.iter().filter(|e| e.local.is_none());
        elsewhere
            .filter_map(|e| Some((e.info.context?, e.messages.clone(), e.commands.clone())))
            .collect()
    }

    /// Nothing in the frame of `element` has the focus any more.
    pub fn unfocus(&self, element: NodeId) {
        let entries = self.entries.borrow();
        if let Some(entry) = entries.iter().find(|e| e.info.element == element) {
            let _ = entry.messages.send(FrameMessage::Unfocused);
        }
    }

    /// Forget the frame of `element`, if there was one.
    pub fn remove_entry(&self, element: NodeId) -> Option<lumen_common::script::FrameInfo> {
        let mut entries = self.entries.borrow_mut();
        let at = entries.iter().position(|e| e.info.element == element)?;
        Some(entries.remove(at).info)
    }

    /// The frame of `element`, if there is one, and its engine, if that runs
    /// on this thread.
    fn local(&self, element: NodeId) -> Option<Option<Rc<RefCell<Engine>>>> {
        let entries = self.entries.borrow();
        let entry = entries.iter().find(|e| e.info.element == element)?;
        Some(entry.local.as_ref().and_then(Weak::upgrade))
    }

    pub fn list(&self) -> Vec<lumen_common::script::FrameInfo> {
        self.entries
            .borrow()
            .iter()
            .map(|e| e.info.clone())
            .collect()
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
    /// `loading=lazy`: it waits until it comes near the viewport.
    lazy: bool,
    /// Its first navigation began.
    requested: bool,
    /// The child's last document size (for scrollbars/metadata).
    pub doc_size: Size,
    /// What assistive technology gets to know of it.
    pub(crate) a11y: Option<Arc<lumen_common::a11y::Tree>>,
    /// The document it shows or was asked for has loaded, or failed to.
    loaded: bool,
    /// It shows a document, and its element asks for another.
    renewed: bool,
    /// The next document takes the entry of the one there.
    replaces: bool,
    /// Leaving its document asks it first.
    pub(crate) guarded: bool,
    /// What the child knows of its visibility.
    in_view: InView,
    /// Its place was looked at.
    watched: bool,
    /// What [`Engine::place_frames`] last told it is of these places, wishes
    /// and this frame.
    pub(crate) placed: Option<(u64, u8, u64)>,
    /// Last memory report of an isolated child engine.
    pub memory: lumen_common::msg::TabMemory,
}

impl FrameSlot {
    /// Whether `spec` is another document for this frame, rather than another
    /// frame.
    fn navigates_to(&self, spec: &FrameSpec) -> bool {
        self.requested && self.runtime.is_some() && self.spec.same_frame(spec)
    }

    /// Its document is one of `origin`.
    pub(crate) fn shows(&self, origin: &Origin) -> bool {
        self.runtime.as_ref().is_some_and(|r| r.local.is_some()) || self.origin == *origin
    }

    /// Its document is nobody's (sandboxed, `data:`, an error page).
    fn opaque_origin(&self) -> bool {
        !self.origin.is_tuple()
    }
}

pub(crate) struct FrameRuntime {
    /// Its browsing context.
    pub(crate) context: u32,
    pub(crate) commands: Sender<EngineCommand>,
    events: Receiver<EngineEvent>,
    /// Parent → child messages.
    pub(crate) messages: Sender<FrameMessage>,
    /// Child → parent messages.
    from_child: Receiver<FrameMessage>,
    pub(crate) place: Arc<crate::observe::FramePlace>,
    /// What it was last told ([`EngineCommand::Mute`]).
    muted: Cell<bool>,
    /// … and [`EngineCommand::Accessibility`].
    pub(crate) listened: Cell<bool>,
    /// Send the child the parent's current viewport size.
    viewport: Size,
    scale: f32,
    /// The child's scroll offset (the parent forwards `ScrollPosition`).
    pub(crate) scroll: Point,
    /// The engine of a frame of this origin, which has its realm in this
    /// document's QuickJS runtime: this one steps it each turn. (Script may
    /// ask for its document meanwhile: [`install_frame_starter`].)
    pub(crate) local: Option<Rc<RefCell<Engine>>>,
}

impl FrameRuntime {
    /// The frame is gone, or shows a document elsewhere: the one here goes.
    /// (An engine with its own thread sees to that itself.)
    fn close(self) {
        if let Some(Ok(mut engine)) = self.local.as_ref().map(|e| e.try_borrow_mut()) {
            engine.leave();
            engine.pass_on();
        }
    }
}

/// The sink handed to a frame's child engine: every event is queued and the
/// parent tab thread is woken (a `Wake` command makes its `recv_timeout`
/// return, exactly like script's own waker). The console goes straight to the
/// tab: what a frame says as it goes has no parent left to pass it on.
struct FrameSink {
    out: Outbox,
    events: Sender<EngineEvent>,
    wake: Waker,
}

impl EventSink for FrameSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        if matches!(event, EngineEvent::Console(_) | EngineEvent::Inspect(_)) {
            return self.out.emit(event);
        }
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
                    let rect =
                        frame_box(st, id).unwrap_or_else(|| Rect::new(0.0, 0.0, 300.0, 150.0));
                    (id, spec.clone(), rect)
                })
                .collect();
            (specs, st.client(), doc_security(&st.doc))
        };
        // (Its creator's in an `about:blank` document.)
        let doc_url = client.url;
        if state.borrow().scripting && !specs.is_empty() {
            // Same-origin frames share this document's runtime; the parent
            // realm must exist before their contexts are created.
            self.ensure_context();
        }
        let scripted = self.script_rc().is_some();
        let env = StartEnv::of(self);
        let viewport = self.viewport;
        let scroll = self.scroll;
        // Frames the page's script started since the last sync (dropped
        // here when their element is gone or its request changed).
        let mut started = std::mem::take(&mut state.borrow_mut().started_frames);
        let child_realms = state.borrow().child_realms.clone();
        // (An element inserted again has a new frame.)
        let moved = std::mem::take(&mut state.borrow_mut().moved_frames);
        let discarded = std::mem::take(&mut state.borrow_mut().discarded_frames);
        let sent = std::mem::take(&mut state.borrow_mut().sent_frames);
        let (mut old, gone): (Vec<FrameSlot>, Vec<FrameSlot>) = std::mem::take(&mut self.frames)
            .into_iter()
            .partition(|s| !moved.contains(&s.element));
        let gone = gone.into_iter().filter_map(|slot| slot.runtime);
        gone.chain(discarded.into_iter().map(|started| started.runtime))
            .for_each(FrameRuntime::close);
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
                    // Setting `src` navigates, wherever it was before.
                    if slot.requested
                        && slot.spec.srcdoc.is_none()
                        && !slot.spec.src.is_empty()
                        && sent.contains(&element)
                    {
                        slot.requested = false;
                        slot.renewed = true;
                    }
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
                // It asks for another document: its frame goes there.
                None if old
                    .iter()
                    .any(|s| s.element == element && s.navigates_to(&spec)) =>
                {
                    let pos = old.iter().position(|s| s.element == element);
                    let mut slot = old.swap_remove(pos.expect("found above"));
                    if let Some(rt) = &slot.runtime {
                        let _ = rt.messages.send(FrameMessage::Renewed {
                            srcdoc: spec.srcdoc.clone(),
                            container: Box::new(
                                spec.container(&security, state.borrow().doc.csp.clone()),
                            ),
                        });
                    }
                    slot.lazy = spec.loading == "lazy";
                    slot.spec = spec.clone();
                    slot.requested = false;
                    slot.renewed = true;
                    slot
                }
                None => {
                    started_or_removed = true;
                    let early = started
                        .iter()
                        .position(|s| {
                            s.element == element && (s.spec == spec || s.spec.same_frame(&spec))
                        })
                        .map(|i| started.swap_remove(i));
                    // Script used its empty document and then asked for
                    // another one.
                    let renewed = early.as_ref().is_some_and(|s| s.spec != spec);
                    if let Some(started) = &early {
                        if renewed {
                            let _ = started.runtime.messages.send(FrameMessage::Renewed {
                                srcdoc: spec.srcdoc.clone(),
                                container: Box::new(
                                    spec.container(&security, state.borrow().doc.csp.clone()),
                                ),
                            });
                        }
                        let to = &started.runtime.commands;
                        let _ = to.send(EngineCommand::SetVisible(env.visible));
                        let _ = to.send(EngineCommand::SetColorScheme(env.color_scheme));
                    }
                    FrameSlot {
                        element,
                        sandbox: security.sandbox | spec.sandbox,
                        spec: spec.clone(),
                        rect,
                        content: FrameContentRef::new(),
                        // (The empty document it has is all it asks for.)
                        requested: early.is_some() && spec.about_blank(),
                        loaded: early.as_ref().is_some_and(|s| s.loaded),
                        runtime: early.map(|s| s.runtime),
                        url: Url::parse("about:blank").unwrap(),
                        origin: security.origin.clone(),
                        lazy: spec.loading == "lazy",
                        doc_size: Size::ZERO,
                        a11y: None,
                        renewed,
                        replaces: false,
                        guarded: false,
                        in_view: InView::SHOWN,
                        watched: false,
                        placed: None,
                        memory: lumen_common::msg::TabMemory::default(),
                    }
                }
            };
            slot.rect = rect;
            // (A lazy frame without a box is nowhere near.)
            let displayed = has_box(&state.borrow(), element);
            let near = !slot.lazy
                || (slot.rect.y <= scroll.y + viewport.height + LAZY_MARGIN
                    && slot.rect.max_y() >= scroll.y - LAZY_MARGIN
                    && slot.rect.x <= scroll.x + viewport.width + LAZY_MARGIN
                    && slot.rect.max_x() >= scroll.x - LAZY_MARGIN
                    && displayed);
            // (Without script nothing could fill a blank one.)
            if !slot.requested && near && (!slot.spec.about_blank() || scripted) {
                if slot.runtime.is_none() {
                    let shares = slot.spec.shares(&security);
                    let (setup, local) = {
                        let st = state.borrow();
                        let local = shares.then(|| env.local(&state, element, &slot.spec));
                        (
                            env.setup(&st, &slot.spec, slot.rect.size()),
                            local.flatten(),
                        )
                    };
                    let seat = local.map_or_else(|| Seat::On(HostLink::fresh()), Seat::Here);
                    slot.runtime = Some(setup.start(seat, None));
                }
                let url = frame_url(&slot.spec, &doc_url);
                let origin = if slot.spec.shares(&security) {
                    security.origin.clone()
                } else if slot.sandbox.contains(Sandbox::ORIGIN) {
                    Origin::new_opaque()
                } else {
                    url.origin()
                };
                if let Some(rt) = &slot.runtime {
                    let mut initiator = client.initiator.clone();
                    if let Some(policy) = slot.spec.referrer {
                        initiator.refer_with(policy);
                    }
                    if std::mem::take(&mut slot.replaces) {
                        let _ = rt.commands.send(EngineCommand::ReplaceEntry);
                    }
                    let _ = rt.commands.send(EngineCommand::Navigate {
                        url: url.clone(),
                        kind: LoadKind::Normal,
                        post: None,
                        initiator,
                    });
                }
                // (Until the new document is there, the old one is.)
                if !std::mem::take(&mut slot.renewed) {
                    (slot.url, slot.origin) = (url, origin);
                }
                slot.requested = true;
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
        if let Some(realms) = &child_realms {
            for gone in old.iter().filter_map(|s| s.runtime.as_ref()) {
                self.place.detach(gone.context);
                realms.remove(gone.context);
            }
        }
        if self.frames.len() > 1 {
            let runtimes = self.frames.iter().filter_map(|s| s.runtime.as_ref());
            let contexts: Vec<u32> = runtimes.map(|r| r.context).collect();
            self.place.order_frames(&contexts);
        }
        // The old slots are dropped here: their command senders die and the
        // child engine threads exit, freeing their DOM and JS heap.
        for runtime in old.into_iter().filter_map(|slot| slot.runtime) {
            runtime.close();
        }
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
        self.mute_frames();
        self.watch_frames();
    }

    /// Tell the frames whether they are heard.
    pub(crate) fn mute_frames(&self) {
        for rt in self.frames.iter().filter_map(|s| s.runtime.as_ref()) {
            if rt.muted.replace(self.muted) != self.muted {
                let _ = rt.commands.send(EngineCommand::Mute(self.muted));
            }
        }
    }

    /// Tell the frames whether they can be seen.
    fn watch_frames(&mut self) {
        let Some(state) = self.state().filter(|_| !self.frames.is_empty()) else {
            return;
        };
        let key = (
            self.generation,
            self.scroll,
            self.viewport,
            self.in_view.shown,
        );
        let moved = self.frames_seen.replace(key) != Some(key);
        let mut st = state.borrow_mut();
        // (Nothing has a place before the first layout.)
        if !self.painted || st.needs_update() {
            self.frames_seen = None;
            return;
        }
        let view = Rect::new(
            self.scroll.x,
            self.scroll.y,
            self.viewport.width,
            self.viewport.height,
        );
        let own = st.doc.origin();
        for slot in &mut self.frames {
            let Some(rt) = &slot.runtime else { continue };
            let foreign = !slot.shows(&own);
            let shown = if moved || !slot.watched {
                slot.watched = true;
                self.in_view.shown && st.frame_shows(slot.element, view)
            } else {
                slot.in_view.shown
            };
            let in_view = InView {
                shown,
                throttled: !shown && (foreign || self.in_view.throttled),
            };
            if slot.in_view != in_view {
                slot.in_view = in_view;
                let _ = rt.messages.send(FrameMessage::InView(in_view));
                let _ = rt.commands.send(EngineCommand::Wake);
            }
        }
    }

    /// Whether anybody can see the document.
    pub(crate) fn seen(&self) -> bool {
        self.visible && self.in_view.shown
    }

    /// Whether the document gets rendering updates.
    pub(crate) fn renders(&self) -> bool {
        // (The first one has to be there when it scrolls into view.)
        self.visible && !(self.in_view.throttled && self.painted)
    }

    /// Take in what the parent sent; some of it does not wait for anything.
    pub(crate) fn receive_inbox(&mut self) {
        let Some(inbox) = self.frame_inbox.as_ref() else {
            return;
        };
        let messages: Vec<FrameMessage> = inbox.try_iter().collect();
        for message in messages {
            match message {
                FrameMessage::Ask { answer, askers } => {
                    if let Some(state) = self.state() {
                        state.borrow_mut().askers = askers;
                    }
                    let objects = self.ask_to_leave(false, false) == Leave::Objects;
                    if let Some(state) = self.state() {
                        state.borrow_mut().askers.clear();
                    }
                    let _ = answer.send(objects);
                }
                FrameMessage::Renewed { srcdoc, container } => {
                    self.frame_srcdoc = srcdoc;
                    if let Some(parent) = &mut self.frame_parent {
                        parent.container = *container;
                    }
                }
                // (The turn that follows brings what it missed.)
                FrameMessage::InView(in_view) => self.in_view = in_view,
                message => self.frame_early.push_back(message),
            }
        }
    }

    /// Go on with what the parent sent.
    pub(crate) fn poll_frame_inbox(&mut self) {
        self.receive_inbox();
        for message in std::mem::take(&mut self.frame_early) {
            match message {
                FrameMessage::Arrived(arrival) => self.continue_load(*arrival),
                FrameMessage::Unfocused => {
                    self.leave_frame();
                    self.move_focus(None, false);
                }
                // (Dealt with on receipt.)
                FrameMessage::Ask { .. }
                | FrameMessage::Renewed { .. }
                | FrameMessage::InView(_) => {}
                // Only ever sent child → parent.
                FrameMessage::Committed { .. } | FrameMessage::Home(..) => {}
            }
        }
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
            .iter()
            .filter_map(|slot| slot.runtime.as_ref()?.local.as_ref())
            .filter_map(|local| local.borrow_mut().due())
            .min()
    }

    /// When this same-thread child next has work for its parent to drive:
    /// now with a message or command queued, else its own deadline (its
    /// [`Waker`] wakes the parent too).
    fn due(&mut self) -> Option<Instant> {
        self.receive_inbox();
        if !self.frame_early.is_empty() || self.cmds.queued() {
            return Some(Instant::now());
        }
        self.deadline()
    }

    /// Let a frame of this origin act on what it was sent before this
    /// document goes on, as in a browser where both share the event loop.
    pub(crate) fn run_frame(&mut self, element: NodeId) {
        let local = self
            .frames
            .iter()
            .find(|s| s.element == element)
            .and_then(|s| s.runtime.as_ref()?.local.as_ref());
        if let Some(local) = local {
            local.borrow_mut().catch_up();
        }
    }

    /// Drain child events. Run at the start of every loop turn.
    pub(crate) fn poll_frames(&mut self) {
        if self.frames.is_empty() {
            return;
        }
        // Same-origin child engines run on this thread: give each queued
        // command/timer/render a chance before draining their events.
        for slot in &self.frames {
            if let Some(local) = slot.runtime.as_ref().and_then(|r| r.local.as_ref()) {
                let mut local = local.borrow_mut();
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
                FrameMessage::Committed { url, origin } => {
                    if let Some(slot) = self.frames.iter_mut().find(|s| s.element == element) {
                        slot.url = url;
                        slot.origin = origin;
                        slot.loaded = false;
                    }
                    self.update_frame_entries();
                }
                FrameMessage::Arrived(arrival) => self.move_frame(element, Some(*arrival), None),
                FrameMessage::Home(url, journey) => {
                    self.move_frame(element, None, Some((url, *journey)));
                }
                // Only ever sent parent → child.
                FrameMessage::Ask { .. }
                | FrameMessage::Unfocused
                | FrameMessage::Renewed { .. }
                | FrameMessage::InView(_) => {}
            }
        }
        for (element, event) in events {
            self.handle_frame_event(element, event);
        }
    }

    /// The document that arrived for the frame `element` does not belong in
    /// the frame's engine: another one takes over with it.
    /// (`home`: it comes from another process, for the document there.)
    fn move_frame(
        &mut self,
        element: NodeId,
        mut arrival: Option<Arrival>,
        mut home: Option<(Url, Journey)>,
    ) {
        let Some(state) = self.state() else { return };
        let Some(i) = self.frames.iter().position(|s| s.element == element) else {
            return;
        };
        let env = StartEnv::of(self);
        let slot = &mut self.frames[i];
        let was_local = slot.runtime.as_ref().is_some_and(|r| r.local.is_some());
        let place = match &arrival {
            Some(arrival) => arrival.place.clone(),
            None => {
                let context = slot.runtime.as_ref().map(|r| r.context);
                match context.and_then(|id| self.place.of(id)) {
                    Some(place) => place,
                    None => return,
                }
            }
        };
        let abroad = arrival
            .as_mut()
            .and_then(|a| Some((a.abroad.take()?, a.journey())));
        let (mut setup, seat, realms) = {
            let st = state.borrow();
            let local = || {
                let here = home.is_none() && abroad.is_none();
                here.then(|| env.local(&state, element, &slot.spec))?
                    .map(Seat::Here)
            };
            let there = arrival.as_mut().and_then(|a| a.there.take());
            (
                env.setup(&st, &slot.spec, slot.rect.size()),
                (there.map(Seat::On).or_else(local)).unwrap_or_else(|| Seat::On(HostLink::fresh())),
                st.child_realms.clone(),
            )
        };
        setup.from = home.as_mut().and_then(|(_, j)| j.from.take());
        let runtime = match abroad {
            None => setup.start(seat, Some(&place)),
            Some((document, journey)) => match setup.send_away(document, journey, &place) {
                Some((runtime, page)) => {
                    // (What it shows is not this process's to know.)
                    arrival = None;
                    slot.content.set(Some(page), Point::ZERO, slot.rect.size());
                    slot.a11y = None;
                    runtime
                }
                None => return,
            },
        };
        let context = runtime.context;
        let focused = self.focused && self.focus_frame == Some(element);
        let _ = runtime.commands.send(EngineCommand::SetFocus(focused));
        let engine = runtime.local.clone();
        let messages = runtime.messages.clone();
        let commands = runtime.commands.clone();
        slot.loaded = false;
        // (The new one takes itself for seen until it is told.)
        slot.in_view = InView::SHOWN;
        slot.watched = false;
        let left = slot.runtime.replace(runtime);
        if was_local && let Some(realms) = realms {
            realms.leave(context);
        }
        if let Some(left) = left {
            left.close();
        }
        self.update_frame_entries();
        match (engine, arrival) {
            (Some(engine), Some(arrival)) => engine.borrow_mut().continue_load(arrival),
            (None, Some(arrival)) => {
                let _ = messages.send(FrameMessage::Arrived(Box::new(arrival)));
                let _ = commands.send(EngineCommand::Wake);
            }
            (_, None) => {}
        }
        if let Some((url, journey)) = home {
            let _ = commands.send(EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post: None,
                initiator: journey.initiator,
            });
        }
        self.wake.wake();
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
                Some(FrameEntry {
                    info: lumen_common::script::FrameInfo {
                        element: slot.element,
                        name: slot.spec.name.clone(),
                        url: slot.url.clone(),
                        origin: slot.origin.ascii_serialization(),
                        // Script reaches a frame's document directly only
                        // when it runs in this realm's runtime.
                        same_origin: runtime.local.is_some(),
                        loaded: slot.loaded,
                        context: Some(runtime.context),
                    },
                    messages: runtime.messages.clone(),
                    commands: runtime.commands.clone(),
                    local: runtime.local.as_ref().map(Rc::downgrade),
                })
            })
            .collect()
    }

    /// The page's `load` handler for the frame `element` ran: a document it
    /// asks for there takes the place of the one that has just loaded.
    fn note_sent_on(&mut self, element: NodeId) {
        let (Some(state), Some(slot)) = (
            self.state(),
            self.frames.iter_mut().find(|s| s.element == element),
        ) else {
            return;
        };
        let mut st = state.borrow_mut();
        let st = &mut *st;
        st.frame_specs.update(&st.doc);
        let asked = st.frame_specs.list.iter().find(|(id, _)| *id == element);
        slot.replaces =
            st.sent_frames.contains(&element) || asked.is_some_and(|(_, spec)| *spec != slot.spec);
    }

    /// The blocker stopped the document of the frame `element`: it takes no
    /// room, until it has another one.
    fn collapse_frame(&mut self, element: NodeId, on: bool) {
        if let Some(state) = self.state() {
            crate::hide::collapse(&mut state.borrow_mut().doc, element, on);
        }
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
            EngineEvent::Accessibility(tree) => {
                if let Some(i) = index(self) {
                    self.frames[i].a11y = Some(tree);
                }
            }
            EngineEvent::LoadFinished => {
                let Some(i) = index(self) else { return };
                self.frames[i].loaded = true;
                self.collapse_frame(element, false);
                self.cookie_window_frame_loaded(element);
                self.dispatch(
                    EventTarget::Node(element),
                    DomEvent::simple("load", false, false),
                );
                self.note_sent_on(element);
                self.repaint_existing_frame();
            }
            EngineEvent::LoadFailed { error, .. } => {
                let blocked = matches!(&error, lumen_common::Error::Blocked(why)
                    if why == lumen_common::blocking::REFUSAL);
                self.collapse_frame(element, blocked);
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
                            if disposition == Disposition::CurrentTabReplace {
                                let _ = rt.commands.send(EngineCommand::ReplaceEntry);
                            }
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
            // The document it has stays: there is nothing to wait for.
            EngineEvent::Stayed => {
                if let Some(i) = index(self) {
                    self.frames[i].loaded = true;
                }
            }
            EngineEvent::Guarded(guarded) => {
                if let Some(i) = index(self) {
                    self.frames[i].guarded = guarded;
                }
            }
            EngineEvent::External { url, initiator } => {
                self.emit(EngineEvent::External { url, initiator });
            }
            // (The frame has seen to its restrictions.)
            EngineEvent::CopiedSession(_)
            | EngineEvent::NextWindow { .. }
            | EngineEvent::OpenPopup { .. } => self.emit(event),
            EngineEvent::Entered => self.note_entry(),
            // Only of windows.
            EngineEvent::CloseWindow
            | EngineEvent::FocusWindow
            | EngineEvent::WindowsCut
            | EngineEvent::PlaceWindow(_)
            | EngineEvent::OutOfMemory
            | EngineEvent::Asleep(_) => {}
            EngineEvent::LinkHovered(link) => self.emit(EngineEvent::LinkHovered(link)),
            EngineEvent::CursorChanged(cursor) => self.emit(EngineEvent::CursorChanged(cursor)),
            // (See `FrameSink`.)
            EngineEvent::Console(_) | EngineEvent::Inspect(_) => {}
            // (No frame is the tools' page.)
            EngineEvent::Tools(_) => {}
            EngineEvent::AudioPlaying(on) => self.emit(EngineEvent::AudioPlaying(on)),
            EngineEvent::PointerLock(wanted) => {
                if wanted.is_some() {
                    self.pointer.lock_frame = Some(element);
                }
                self.emit(EngineEvent::PointerLock(wanted));
            }
            EngineEvent::Fullscreen(true) => {
                self.pointer.full_frame = Some(element);
                if let Some(state) = self.state() {
                    state.borrow_mut().fill_screen(element);
                }
                self.emit(EngineEvent::Fullscreen(true));
            }
            EngineEvent::Fullscreen(false) => {
                if self.pointer.full_frame == Some(element) {
                    self.emit(EngineEvent::Fullscreen(false));
                }
            }
            EngineEvent::PictureInPicture(wanted) => {
                if wanted.is_some() {
                    // (The video that had the window till now.)
                    let own = self.state().is_some_and(|s| s.borrow().picture.is_some());
                    let other = self.pointer.picture_frame.is_some_and(|f| f != element);
                    if own || other {
                        self.picture_in_picture(lumen_common::msg::PictureInPictureNews::Closed {
                            pause: false,
                        });
                    }
                    self.pointer.picture_frame = Some(element);
                }
                self.emit(EngineEvent::PictureInPicture(wanted));
            }
            EngineEvent::FrameFocused => {
                // (What takes the focus back whenever it loses it would ask
                // for ever.)
                let takes = self.state().is_some_and(|s| {
                    use lumen_common::script::ScriptHost;
                    s.borrow_mut().frame_takes_focus(element)
                });
                if !takes {
                    return;
                }
                self.enter_frame(element);
                if self.frame_parent.is_some() {
                    self.emit(EngineEvent::FrameFocused);
                }
            }
            EngineEvent::WheelPassed { dx, dy } => self.wheel_scroll(Some(element), dx, dy),
            EngineEvent::CookieWindow(_) => self.cookie_window_in_frame(element),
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
            // The warning is answered where its address is in sight.
            EngineEvent::AllowCertificate { .. } | EngineEvent::BackToSafety => {}
            // (Only a tab's own engine asks.)
            EngineEvent::Unresponsive(_) | EngineEvent::Pong | EngineEvent::PageLost => {}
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
            EngineEvent::InsecureContent => self.emit(EngineEvent::InsecureContent),
            EngineEvent::DisplayCapture(request) => {
                self.emit(EngineEvent::DisplayCapture(request));
            }
            EngineEvent::PermissionPrompt(prompt) => {
                self.emit(EngineEvent::PermissionPrompt(prompt))
            }
            EngineEvent::Notification(action) => self.emit(EngineEvent::Notification(action)),
            EngineEvent::Dialog(request) if matches!(request.kind, DialogKind::Leave { .. }) => {
                self.frame_asks(element, request);
            }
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
            // `location.reload()` in the frame. (Other traversals
            // are the tab's.)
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
            EngineEvent::HistoryTraverse(delta) => self.emit(EngineEvent::HistoryTraverse(delta)),
            EngineEvent::ScrollRestoration(_)
            | EngineEvent::TitleChanged(_)
            | EngineEvent::SiteIcon(_)
            | EngineEvent::LoadStarted { .. }
            | EngineEvent::DocumentOrigin(_)
            | EngineEvent::NavigationEntry { .. }
            | EngineEvent::NavigationState { .. }
            | EngineEvent::CloseAnswer(_)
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
        self.frames.iter().any(|s| s.requested && !s.loaded)
    }

    /// The user acted in a frame: that activates the documents around it too.
    fn used_within(&self) {
        if let Some(state) = self.state() {
            state.borrow_mut().user_activated = true;
            self.place.set_used(true);
        }
    }

    /// The user acts in the document of `origin` around: that counts for its
    /// frames of the same origin (they are on this thread), which script
    /// navigates as if they did it themselves.
    pub(crate) fn activate_frames(&self, origin: &Origin) {
        for runtime in self.frames.iter().filter_map(|slot| slot.runtime.as_ref()) {
            let Some(Ok(frame)) = runtime.local.as_ref().map(|f| f.try_borrow()) else {
                continue;
            };
            if let Some(state) = frame.state()
                && state.borrow().doc.origin() == *origin
            {
                state.borrow_mut().activated_at = Some(Instant::now());
            }
            frame.activate_frames(origin);
        }
    }

    /// The tab goes to save memory: the frames on other threads end without
    /// a word, too.
    pub(crate) fn discard_frames(&mut self) {
        for runtime in self.frames.iter().filter_map(|slot| slot.runtime.as_ref()) {
            match &runtime.local {
                Some(local) => local.borrow_mut().discard_frames(),
                None => {
                    let _ = runtime.commands.send(EngineCommand::Discard);
                }
            }
        }
    }

    /// Drop every child frame (navigation, tab shutdown, crash). Those script
    /// started since the last [`Self::sync_frames`] go too: the document holds
    /// them, their realms its runtime, and that the document.
    pub(crate) fn drop_frames(&mut self) {
        self.frames.clear();
        if let Some(state) = self.state() {
            let unlisted = state.borrow_mut().close_frames();
            // (Their engines ask the document as they go.)
            drop(unlisted);
        }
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
                self.tell_corner(slot, rt);
                let element = slot.element;
                let _ = rt
                    .commands
                    .send(EngineCommand::Input(translate(event, local)));
                if matches!(event, InputEvent::MouseDown { .. }) {
                    self.enter_frame(element);
                    self.used_within();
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
                    self.tell_corner(slot, rt);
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
                self.sync_focus_frame();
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
                if let InputEvent::KeyDown(key) = event {
                    let keydown = DomEvent {
                        detail: EventDetail::Key(*key),
                        ..DomEvent::simple("keydown", true, true)
                    };
                    if keydown.is_gesture() {
                        self.used_within();
                    }
                }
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

    /// The frame's document is about to say where on the screen a pointer is.
    fn tell_corner(&self, slot: &FrameSlot, rt: &FrameRuntime) {
        let (at, scroll) = (slot.rect, self.scroll);
        let corner = Point::new(at.x - scroll.x, at.y - scroll.y);
        self.place.set_corner(rt.context, corner);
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

    pub(crate) fn tell_corner_of(&self, element: NodeId) {
        let slot = self.frames.iter().find(|s| s.element == element);
        if let Some((slot, rt)) = slot.and_then(|s| Some((s, s.runtime.as_ref()?))) {
            self.tell_corner(slot, rt);
        }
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

    /// Script moved the focus into a frame or out of one.
    pub(crate) fn sync_focus_frame(&mut self) {
        let focused = self.state().and_then(|s| s.borrow().doc.focused());
        if self.focus_frame == focused {
            return;
        }
        self.leave_frame();
        if let Some(frame) = focused.filter(|&f| self.runtime_of(f).is_some()) {
            self.enter_frame(frame);
        }
    }

    /// The frame `element` no longer has the focus, nor what is in it.
    pub(crate) fn unfocus_frame(&mut self, element: NodeId) {
        self.send_to_frame(element, EngineCommand::SetFocus(false));
        if let Some(rt) = self.runtime_of(element) {
            let _ = rt.messages.send(FrameMessage::Unfocused);
        }
        self.run_frame(element);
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

/// Where the engine of a frame runs.
enum Seat {
    /// The parent's runs it.
    Here(LocalFrame),
    On(Reservation),
}

/// The realm factory of a same-origin child frame engine: a realm of the
/// parent's runtime, linked to the parent's.
fn context_factory(
    realms: &Rc<dyn ChildRealms>,
    element: NodeId,
    spec: &FrameSpec,
) -> ContextFactory {
    let realms = Rc::clone(realms);
    let name = spec.name.clone();
    Rc::new(move |host, services| realms.create(element, &name, host, services))
}

/// What a frame started by script inherits from its parent's engine.
pub(crate) struct StartEnv {
    services: lumen_common::EngineServices,
    out: Outbox,
    tab: TabId,
    wake: Waker,
    top: Option<Url>,
    ancestors: Vec<Origin>,
    scale: f32,
    visible: bool,
    color_scheme: lumen_common::style::ColorScheme,
    place: Place,
    dialogs: Dialogs,
    host: Rc<Host>,
}

/// Where the dialogs of a frame its parent runs appear: with the engine around
/// it that stands on its own (nobody else could answer them).
pub(crate) type Dialogs = (Outbox, Rc<Commands>);

/// The `<iframe>` of a frame on this thread and its document.
#[derive(Clone)]
pub(crate) struct Within {
    pub document: Weak<RefCell<crate::state::DocState>>,
    pub element: NodeId,
}

/// The content box of the `<iframe>` `element` of `st`, as laid out last.
pub(crate) fn frame_box(st: &crate::state::DocState, element: NodeId) -> Option<Rect> {
    st.layout
        .fragments
        .iter()
        .find(|f| f.node == Some(element) && !f.rect.is_empty())
        .map(|f| f.content_box())
}

/// Whether the last layout gave `element` a box, of whatever size.
fn has_box(st: &crate::state::DocState, element: NodeId) -> bool {
    let mut fragments = st.layout.fragments.iter();
    fragments.any(|f| f.node == Some(element))
}

/// What makes an engine one its parent runs.
struct LocalFrame {
    factory: ContextFactory,
    dialogs: Dialogs,
    within: Within,
    host: Rc<Host>,
}

/// What the engine of a frame starts with, on whatever thread.
struct FrameSetup {
    services: lumen_common::EngineServices,
    out: Outbox,
    tab: TabId,
    /// The parent's.
    wake: Waker,
    top: Url,
    referrer: Url,
    ancestors: Vec<Origin>,
    scripting: bool,
    viewport: Size,
    scale: f32,
    visible: bool,
    color_scheme: lumen_common::style::ColorScheme,
    srcdoc: Option<Arc<str>>,
    container: FrameContainer,
    creator: Initiator,
    scripted: bool,
    name: String,
    place: Place,
    /// The place in its history that it leaves for the first document
    /// ([`crate::abroad::Journey`]).
    from: Option<Box<lumen_common::msg::FramePoint>>,
}

impl FrameSetup {
    /// The frame at `last` goes to the process that has `document`: the way
    /// to it, and what is painted here in its place.
    fn send_away(
        self,
        document: u64,
        journey: Journey,
        last: &Place,
    ) -> Option<(FrameRuntime, Arc<DisplayList>)> {
        let context = last.id();
        let start = FrameStart {
            frame: context,
            name: self.name,
            top: self.top,
            referrer: self.referrer,
            ancestors: self.ancestors,
            scripting: self.scripting,
            viewport: self.viewport,
            scale: self.scale,
            visible: self.visible,
            color_scheme: self.color_scheme,
            container: self.container,
            creator: self.creator,
            journey,
            windows: last.outlines(),
        };
        let relay = crate::abroad::send_away(document, start, self.wake)?;
        // (The browser knows the frame by now.)
        last.succeed(Waker::abroad(context), HostLink::nowhere());
        let mut page = DisplayList::new(self.viewport, Color::WHITE);
        page.gap = Some(Gap {
            frame: context,
            sheet: relay.sheet,
        });
        let runtime = FrameRuntime {
            context,
            commands: relay.commands,
            events: relay.events,
            place: relay.place,
            messages: relay.messages,
            from_child: relay.from_child,
            muted: Cell::new(false),
            listened: Cell::new(false),
            viewport: self.viewport,
            scale: self.scale,
            scroll: Point::ZERO,
            local: None,
        };
        Some((runtime, Arc::new(page)))
    }

    /// `last`: the place of the engine that had the frame before.
    fn start(self, seat: Seat, last: Option<&Place>) -> FrameRuntime {
        let (viewport, scale) = (self.viewport, self.scale);
        let (events, event_rx) = mpsc::channel::<EngineEvent>();
        let (messages, inbox) = mpsc::channel::<FrameMessage>();
        let (parent_tx, from_child) = mpsc::channel::<FrameMessage>();
        let placed = Arc::new(crate::observe::FramePlace::default());
        let place = |wake: &Waker, link: HostLink| match last {
            Some(last) => last.succeed(wake.clone(), link),
            None => {
                let origin = self.container.src.clone();
                self.place.of_frame(&self.name, origin, wake.clone(), link)
            }
        };
        let (context, commands, engine) = match seat {
            Seat::Here(LocalFrame {
                factory,
                dialogs,
                within,
                host,
            }) => {
                let (commands, rx) = mpsc::channel::<EngineCommand>();
                let port = CommandPort {
                    rx,
                    wake: Waker::new(commands.clone(), Some(self.wake.clone())),
                    // Same thread: the parent owns both `commands` and the
                    // engine.
                    line: None,
                };
                let place = place(&port.wake, host.link().clone());
                let context = place.id();
                let mut engine =
                    self.engine(&host, place, port, events, inbox, parent_tx, placed.clone());
                engine.context_factory = Some(factory);
                engine.dialogs = Some(dialogs);
                engine.within = Some(within);
                let engine = Rc::new(RefCell::new(engine));
                host.enlist(&engine);
                (context, commands, Some(engine))
            }
            Seat::On(there) => {
                let link = there.link().clone();
                let (commands, port) = crate::engine::command_channel("lumen-frame", link.clone());
                let place = place(&port.wake, link);
                let context = place.id();
                let (hold, above) = (Hold::new(), placed.clone());
                there.take("lumen-frame", move |host| {
                    let engine = self.engine(host, place, port, events, inbox, parent_tx, above);
                    (engine, hold)
                });
                (context, commands, None)
            }
        };
        FrameRuntime {
            context,
            commands,
            events: event_rx,
            messages,
            from_child,
            place: placed,
            muted: Cell::new(false),
            listened: Cell::new(false),
            viewport,
            scale,
            scroll: Point::ZERO,
            local: engine,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn engine(
        self,
        host: &Rc<Host>,
        place: Place,
        port: CommandPort,
        events: Sender<EngineEvent>,
        inbox: Receiver<FrameMessage>,
        parent: Sender<FrameMessage>,
        placed: Arc<crate::observe::FramePlace>,
    ) -> Engine {
        let sink = Arc::new(FrameSink {
            out: self.out,
            events,
            wake: self.wake.clone(),
        });
        let host = Rc::clone(host);
        let mut engine = Engine::new(self.services, self.tab, sink, port, host, |_, _, _| place);
        engine.frame_top = Some(self.top);
        engine.frame_referrer = Some(self.referrer);
        engine.frame_ancestors = self.ancestors;
        engine.frame_scripting = Some(self.scripting);
        engine.frame_srcdoc = self.srcdoc;
        engine.frame_parent = Some(FrameParent {
            tx: parent,
            place: placed,
            wake: self.wake,
            container: self.container,
            creator: self.creator,
            scripted: self.scripted,
        });
        engine.frame_inbox = Some(inbox);
        engine.from_elsewhere = self.from.map(|from| *from);
        engine.viewport = self.viewport;
        engine.scale = self.scale;
        engine.visible = self.visible;
        engine.color_scheme = self.color_scheme;
        engine.focused = false;
        engine
    }
}

impl StartEnv {
    /// For the frame `spec` of size `size` of the document `st`.
    fn setup(&self, st: &crate::state::DocState, spec: &FrameSpec, size: Size) -> FrameSetup {
        let client = st.client();
        let security = doc_security(&st.doc);
        FrameSetup {
            services: self.services.clone(),
            out: self.out.clone(),
            tab: self.tab,
            wake: self.wake.clone(),
            top: self.top.clone().unwrap_or_else(|| client.url.clone()),
            referrer: client.url,
            ancestors: ancestors_within(&client.initiator, &self.ancestors),
            scripting: st.scripting
                && !(security.sandbox | spec.sandbox).contains(Sandbox::SCRIPTS),
            viewport: size,
            scale: self.scale,
            visible: self.visible,
            color_scheme: self.color_scheme,
            srcdoc: spec.srcdoc.clone(),
            container: spec.container(&security, st.doc.csp.clone()),
            creator: client.initiator,
            scripted: st.child_realms.is_some(),
            name: spec.name.clone(),
            place: self.place.clone(),
            from: None,
        }
    }

    /// What the frame `element` of `document` needs to run on this thread; `None` if the document runs no script.
    fn local(
        &self,
        document: &Rc<RefCell<crate::state::DocState>>,
        element: NodeId,
        spec: &FrameSpec,
    ) -> Option<LocalFrame> {
        let st = document.borrow();
        let realms = st.child_realms.as_ref()?;
        Some(LocalFrame {
            factory: context_factory(realms, element, spec),
            dialogs: self.dialogs.clone(),
            within: Within {
                document: Rc::downgrade(document),
                element,
            },
            host: Rc::clone(&self.host),
        })
    }

    pub(crate) fn of(engine: &Engine) -> StartEnv {
        StartEnv {
            dialogs: engine
                .dialogs
                .clone()
                .unwrap_or_else(|| (engine.out.clone(), Rc::clone(&engine.cmds))),
            services: engine.services.clone(),
            out: engine.out.clone(),
            tab: engine.tab_id(),
            wake: engine.wake.clone(),
            top: engine.frame_top.clone(),
            ancestors: engine.frame_ancestors.clone(),
            scale: engine.scale,
            visible: engine.visible,
            color_scheme: engine.color_scheme,
            place: engine.place.clone(),
            host: Rc::clone(&engine.host),
        }
    }
}

/// Let the document's script start its same-origin frames synchronously
/// ([`lumen_common::script::ScriptHost::frame_starter`]): browsers create an
/// inserted iframe's browsing context, window and initial empty document
/// during the insertion, so `contentWindow`, a `document.write` into it and
/// the scripts written there run at once (ad loaders read what those scripts
/// set on the next line). Here a frame that stays `about:blank` does so; one
/// with a document to load gets the empty one only when script asks for its
/// window before that document is there. The frame joins the frame list at the
/// next [`Engine::sync_frames`].
pub(crate) fn install_frame_starter(
    env: StartEnv,
    state: &Rc<RefCell<crate::state::DocState>>,
    realms: Rc<dyn ChildRealms>,
) {
    let weak = Rc::downgrade(state);
    let starter: Rc<dyn Fn(NodeId, bool) -> bool> = Rc::new(move |element, inserted| {
        let Some(state) = weak.upgrade() else {
            return false;
        };
        if inserted {
            let gone = {
                let mut st = state.borrow_mut();
                let st = &mut *st;
                let gone = st.frame_bridge.remove_entry(element);
                match st.started_frames.iter().position(|s| s.element == element) {
                    Some(i) => st.discarded_frames.push(st.started_frames.swap_remove(i)),
                    None if gone.is_some() => st.moved_frames.push(element),
                    None => {}
                }
                gone.and_then(|frame| frame.context)
            };
            if let Some(gone) = gone {
                env.place.detach(gone);
                realms.remove(gone);
            }
        }
        let known = state.borrow().frame_bridge.local(element);
        if let Some(local) = known {
            // (Its engine is at work: it has a document.)
            let Some(engine) = local else { return false };
            let Ok(mut engine) = engine.try_borrow_mut() else {
                return false;
            };
            let first = matches!(engine.content, Content::Blank);
            let shown = engine.initial_document();
            if first && shown {
                realms.initial(engine.place.id());
            }
            return shown;
        }
        let (started, mut info) = {
            let st = state.borrow();
            if !st.doc.is_connected(element) {
                return false;
            }
            let Some(spec) = FrameSpec::read(&st.doc, element) else {
                return false;
            };
            let security = doc_security(&st.doc);
            if !spec.shares(&security) || (inserted && !spec.about_blank()) {
                return false;
            }
            let Some(local) = env.local(&state, element, &spec) else {
                return false;
            };
            let info = lumen_common::script::FrameInfo {
                element,
                name: spec.name.clone(),
                url: Url::parse("about:blank").expect("valid URL"),
                origin: security.origin.ascii_serialization(),
                same_origin: true,
                loaded: true,
                context: None,
            };
            let runtime = env
                .setup(&st, &spec, Size::new(300.0, 150.0))
                .start(Seat::Here(local), None);
            (
                StartedFrame {
                    element,
                    loaded: inserted,
                    spec,
                    runtime,
                },
                info,
            )
        };
        let Some(engine) = &started.runtime.local else {
            return false;
        };
        {
            let mut engine = engine.borrow_mut();
            if !engine.initial_document() {
                return false;
            }
            // (An insertion dispatches the `load` of a blank frame itself.)
            match started.spec.about_blank() {
                true if !inserted => engine.emit(EngineEvent::LoadFinished),
                // The report of that document is no navigation: read later,
                // it would make the page wait for the frame's load again.
                true => while started.runtime.from_child.try_recv().is_ok() {},
                false => realms.initial(started.runtime.context),
            }
        }
        info.context = Some(started.runtime.context);
        let mut st = state.borrow_mut();
        st.frame_bridge.push_entry(FrameEntry {
            info,
            messages: started.runtime.messages.clone(),
            commands: started.runtime.commands.clone(),
            local: Some(Rc::downgrade(engine)),
        });
        st.started_frames.push(started);
        true
    });
    state.borrow_mut().frame_starter = Some(starter);
}

/// The origins of the documents a frame of a document that navigates as
/// `parent` is in.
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
