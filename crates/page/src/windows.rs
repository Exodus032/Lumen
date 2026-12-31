//! Windows script opens, and engines that change threads. A new window starts
//! on the thread of the document that opens it, with an empty document of its
//! origin: script has it at once. Where its next document belongs is known when
//! the response is there; then another engine may take over ([`Engine::seat`]).

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use lumen_common::dom::NodeId;
use lumen_common::farewell::Hold;
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, Disposition, EngineCommand, EngineEvent, OpenedWindow,
    PopupShape, PostData, TabId, WindowPlace,
};
use lumen_common::net::{Initiator, ReferrerPolicy, Response};
use lumen_common::security::Sandbox;
use lumen_common::{EngineServices, Origin, Url, external, site};

use crate::engine::{CommandPort, Content, Engine, Outbox, command_channel};
use crate::frames::{FrameMessage, FrameParent, InView};
use crate::framing;
use crate::group::{OpenerPolicy, Place};
use crate::host::{Host, Reservation};
use crate::pipeline::{Arrival, no_document};
use crate::state::DocState;

/// The document that opened a window: its empty document is one of the same.
#[derive(Clone)]
pub(crate) struct Creator {
    pub initiator: Initiator,
    pub url: Url,
    pub base: Url,
    pub referrer_policy: ReferrerPolicy,
}

impl Creator {
    /// The window has restrictions its opener has not: a document of nobody.
    fn origin(&self, sandbox: Sandbox) -> Origin {
        match &self.initiator {
            Initiator::Origin(source) if !sandbox.contains(Sandbox::ORIGIN) => {
                source.origin.clone()
            }
            _ => Origin::new_opaque(),
        }
    }
}

/// Where the document that arrived belongs.
pub(crate) enum Seat {
    /// In this engine.
    Here,
    /// In one its parent runs.
    Nested,
    /// In one of its own, there.
    There(Reservation, Origin),
    /// In another process, which has the document with this number.
    Abroad(u64),
}

impl DocState {
    /// Open a window `name` and have it load `url` (`None`: its empty document
    /// is all). Gives its browsing context, if the document may open one and
    /// will know it.
    pub(crate) fn new_window(
        &mut self,
        url: Option<Url>,
        post: Option<Arc<PostData>>,
        name: &str,
        initiator: Initiator,
        shape: Option<PopupShape>,
        base: Option<Url>,
    ) -> Option<u32> {
        let shown = url
            .clone()
            .unwrap_or_else(|| Url::parse("about:blank").expect("valid URL"));
        if self.dismissed() {
            return None;
        }
        if !self.activation() {
            self.out.emit(EngineEvent::Console(ConsoleMessage {
                level: ConsoleLevel::Warn,
                text: format!("Blocked a popup to {shown} (not triggered by a click or key press)"),
                source: None,
            }));
            return None;
        }
        let own = self.doc.sandbox();
        if own.contains(Sandbox::POPUPS) {
            self.console_error(format!(
                "Blocked opening '{shown}' in a new window because the request was made in a sandboxed frame whose 'allow-popups' permission is not set."
            ));
            return None;
        }
        // A frame of another origin gets no window it knows in a tab that
        // keeps to itself.
        let origin = self.doc.origin();
        let cut = self.place.top_policy().is_some_and(|(top, policy)| {
            top != origin
                && matches!(
                    policy,
                    OpenerPolicy::SameOrigin | OpenerPolicy::SameOriginIsolated
                )
        });
        if cut || external::is_external(&shown) {
            if cut {
                lumen_common::script::ScriptHost::next_window(self, name, shape);
            }
            let event = EngineEvent::OpenUrl {
                url: shown,
                disposition: Disposition::NewForegroundTab,
                post,
                initiator,
            };
            lumen_common::script::ScriptHost::emit(self, event);
            return None;
        }
        lumen_common::script::ScriptHost::consume_activation(self);
        let sandbox = match own.contains(Sandbox::POPUPS_INHERIT) {
            true => own,
            false => Sandbox::NONE,
        };
        let client = lumen_common::script::ScriptHost::client(self);
        let creator = Creator {
            initiator: client.initiator,
            url: client.url,
            base: base.unwrap_or_else(|| self.doc.base_url()),
            referrer_policy: self.doc.referrer_policy,
        };
        let tab = TabId::fresh();
        let (commands, port) =
            command_channel(&format!("tab-{}", tab.0), self.engines.link().clone());
        let (window, sink) = OpenedWindow::new(tab, commands);
        let empty = creator.origin(sandbox);
        let mut engine = Engine::new(
            self.services.clone(),
            tab,
            sink,
            port,
            Rc::clone(&self.engines),
            |out, wake, host| {
                let link = host.link().clone();
                self.place
                    .of_window(name, out.clone(), wake.clone(), link, empty)
            },
        );
        let place = self.place.window();
        engine.viewport = self.viewport.size;
        engine.place.set_window(place);
        if let Some(shape) = shape {
            // (As far as one can tell before it is there.)
            engine.viewport = shape.page(self.viewport.size);
            let scale = self.viewport.device_pixel_ratio;
            let px = |v: f32| (v * scale).round() as i32;
            engine.place.set_window(WindowPlace {
                x: shape.x.map_or(place.x, |x| px(x as f32)),
                y: shape.y.map_or(place.y, |y| px(y as f32)),
                width: px(engine.viewport.width),
                height: px(engine.viewport.height) + place.top,
                top: place.top,
                popup: true,
            });
        }
        engine.scale = self.viewport.device_pixel_ratio;
        engine.color_scheme = self.viewport.preferred_color_scheme;
        engine.focused = false;
        engine.sandbox = sandbox;
        engine.empty = Some(creator);
        engine.opening = url.is_some().then(Instant::now);
        let id = engine.place.id();
        let storage = self.place.session_storage().copy();
        engine.place.set_session_storage(storage.clone());
        // (One without anything to load shows its empty document.)
        engine.wake.wake();
        self.engines.admit((engine, Hold::new()));
        self.out.emit(EngineEvent::CopiedSession(storage));
        self.out.emit(EngineEvent::OpenPopup {
            window,
            shape,
            url,
            post,
            initiator,
            sandbox,
        });
        Some(id)
    }

    /// The frames among and in `nodes` are gone.
    pub(crate) fn detach_contexts(&self, nodes: &[NodeId]) {
        for frame in self.frame_bridge.list() {
            let within = |&n: &NodeId| {
                n == frame.element || self.doc.ancestors(frame.element).any(|a| a == n)
            };
            if let Some(id) = frame.context
                && nodes.iter().any(within)
            {
                self.place.detach(id);
            }
        }
    }
}

impl Host {
    /// The document of the browsing context `id`, if it is one of `origin`
    /// here, has its realm; the empty one of a new window is made for it.
    pub(crate) fn start(&self, id: u32, origin: &Origin) -> bool {
        let Some(engine) = self.engine(id) else {
            return false;
        };
        // (Its engine is at work: it has a document.)
        let Ok(mut engine) = engine.try_borrow_mut() else {
            return false;
        };
        if let Some(state) = engine.state() {
            let same = state.borrow().doc.origin() == *origin;
            return same && engine.ensure_context();
        }
        let sandbox = engine.sandbox;
        let own = engine.empty.as_ref().map(|c| c.origin(sandbox));
        if !matches!(engine.content, Content::Blank) || own.as_ref() != Some(origin) {
            return false;
        }
        if !engine.initial_document() {
            return false;
        }
        if let Some(realms) = self.realm(origin) {
            realms.initial(id);
        }
        true
    }
}

/// What an engine leaves to the one that takes over a tab.
struct Successor {
    services: EngineServices,
    out: Outbox,
    port: CommandPort,
    place: Place,
    waiting: Vec<EngineCommand>,
    viewport: lumen_common::Size,
    scale: f32,
    visible: bool,
    focused: bool,
    color_scheme: lumen_common::style::ColorScheme,
    generation: u64,
    sandbox: Sandbox,
    activated_before: bool,
    /// It has a frame of a document in another process.
    frame: Option<FrameRole>,
    arrival: Arrival,
}

/// What an engine knows of the document around its frame.
struct FrameRole {
    top: Option<Url>,
    referrer: Option<Url>,
    ancestors: Vec<Origin>,
    scripting: Option<bool>,
    parent: Option<FrameParent>,
    inbox: Option<std::sync::mpsc::Receiver<FrameMessage>>,
    /// Taken from it, not yet dealt with.
    early: VecDeque<FrameMessage>,
    /// (The document around it says this only when it changes.)
    in_view: InView,
}

impl Successor {
    fn engine(self, host: &Rc<Host>) -> Engine {
        let (sink, tab) = self.out.parts();
        let mut engine = Engine::new(
            self.services,
            tab,
            sink,
            self.port,
            Rc::clone(host),
            |_, _, _| self.place,
        );
        for command in self.waiting {
            engine.cmds.push(command);
        }
        engine.viewport = self.viewport;
        engine.scale = self.scale;
        engine.visible = self.visible;
        engine.focused = self.focused;
        engine.color_scheme = self.color_scheme;
        engine.generation = self.generation;
        engine.sandbox = self.sandbox;
        engine.activated_before = self.activated_before;
        if let Some(frame) = self.frame {
            engine.frame_top = frame.top;
            engine.frame_referrer = frame.referrer;
            engine.frame_ancestors = frame.ancestors;
            engine.frame_scripting = frame.scripting;
            engine.frame_parent = frame.parent;
            engine.frame_inbox = frame.inbox;
            engine.frame_early = frame.early;
            engine.in_view = frame.in_view;
            engine.from_abroad = true;
        }
        engine.continue_load(self.arrival);
        engine
    }
}

impl Engine {
    /// The origin of the document `response` becomes; `None` if it becomes
    /// none.
    fn arriving(
        &self,
        response: &lumen_common::Result<Response>,
        initiator: &Initiator,
    ) -> Option<Origin> {
        let nobody = Some(Origin::new_opaque());
        let Ok(r) = response else { return nobody };
        if no_document(r) {
            return None;
        }
        if framing::check(&r.headers, &r.url, &self.frame_ancestors).is_err()
            || (r.status >= 400 && r.body.is_empty())
        {
            return nobody;
        }
        // The PDF viewer is nobody's document.
        if matches!(
            r.mime_type().as_deref(),
            Some("application/pdf" | "application/x-pdf")
        ) {
            return nobody;
        }
        let disposition = r.header("content-disposition");
        if crate::downloads::download_name(disposition, r.mime_type().as_deref(), &r.url).is_some()
        {
            return None;
        }
        let own = self
            .document_csp(r, initiator)
            .map_or(Sandbox::NONE, |csp| csp.sandbox());
        Some(self.document_security(&r.url, initiator, None, own).origin)
    }

    /// Where the document `response` becomes belongs: known only now, after
    /// the last redirect and with the response's own restrictions.
    pub(crate) fn seat(
        &mut self,
        response: &lumen_common::Result<Response>,
        initiator: &Initiator,
    ) -> Seat {
        if let Ok(response) = response
            && response.url.scheme() == crate::abroad::ELSEWHERE
        {
            return Seat::Abroad(response.url.path().parse().unwrap_or(0));
        }
        let Some(origin) = self.arriving(response, initiator) else {
            return Seat::Here;
        };
        let nested = self.context_factory.is_some();
        match &self.frame_parent {
            Some(parent) if parent.scripted && origin == parent.container.parent.origin => {
                return if nested { Seat::Here } else { Seat::Nested };
            }
            Some(_) => {}
            None => {
                if !origin.is_tuple() && response.is_err() {
                    return Seat::Here;
                }
                self.follow_opener_policy(response, &origin);
            }
        }
        match self.place.claim(&origin, !nested && !self.host.crowded()) {
            Some(there) => Seat::There(there, origin),
            // (Its parent runs it, and must not.)
            None if nested => match self.host.link().reserve() {
                Some(here) => Seat::There(here, origin),
                None => Seat::Here,
            },
            None => Seat::Here,
        }
    }

    /// `Cross-Origin-Opener-Policy` of the tab's next document, of `origin`.
    fn follow_opener_policy(&mut self, response: &lumen_common::Result<Response>, origin: &Origin) {
        let Ok(response) = response else { return };
        if !matches!(response.url.scheme(), "http" | "https" | "file") {
            return;
        }
        let policy = OpenerPolicy::of_response(response);
        let initial = self.empty.is_some() || std::mem::take(&mut self.initial_abroad);
        if let Some(place) = self.place.follow_policy(policy, origin, initial) {
            let before = self.place.id();
            self.vacate(origin, true);
            self.place = place;
            self.host.forget(before);
            self.emit(EngineEvent::WindowsCut);
        }
    }

    /// The document goes, before the engine has the next one, of `origin`;
    /// `cut`: nobody who has its window sees that one there.
    fn vacate(&mut self, origin: &Origin, cut: bool) {
        let Some(state) = self.state() else { return };
        let last = {
            let st = state.borrow();
            let last = st.doc.origin();
            self.activated_before =
                (st.user_activated || st.activated_before) && site::same_site(&last, origin);
            last
        };
        self.leave();
        self.drop_frames();
        drop(state);
        self.content = Content::Blank;
        if cut || last != *origin {
            self.host.left(&last, self.place.id());
        }
    }

    /// An engine on the thread `there` takes the tab over with the document
    /// that arrived.
    pub(crate) fn move_tab(&mut self, there: Reservation, origin: &Origin, arrival: Arrival) {
        let link = there.link().clone();
        let Some((port, mut waiting)) = self.cmds.redirect(link.clone()) else {
            return;
        };
        waiting.splice(0..0, self.held.drain(..));
        self.vacate(origin, true);
        let successor = Successor {
            services: self.services.clone(),
            out: self.out.clone(),
            place: self.place.succeed(port.wake.clone(), link),
            port,
            waiting,
            viewport: self.viewport,
            scale: self.scale,
            visible: self.visible,
            focused: self.focused,
            color_scheme: self.color_scheme,
            generation: self.generation,
            sandbox: self.sandbox,
            activated_before: self.activated_before,
            frame: self.from_abroad.then(|| FrameRole {
                top: self.frame_top.clone(),
                referrer: self.frame_referrer.clone(),
                ancestors: self.frame_ancestors.clone(),
                scripting: self.frame_scripting,
                parent: self.frame_parent.clone(),
                inbox: self.frame_inbox.take(),
                early: std::mem::take(&mut self.frame_early),
                in_view: self.in_view,
            }),
            arrival,
        };
        self.load = None;
        self.loading = None;
        self.moved = true;
        there.take(&format!("tab-{}", self.tab_id().0), move |host| {
            (successor.engine(host), Hold::new())
        });
    }

    /// A window with nothing to load shows its empty document.
    pub(crate) fn show_empty(&mut self) {
        if self.empty.is_some()
            && self.opening.is_none()
            && self.load.is_none()
            && matches!(self.content, Content::Blank)
        {
            self.initial_document();
        }
    }
}
