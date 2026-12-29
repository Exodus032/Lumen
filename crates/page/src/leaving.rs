//! Leaving a document: `beforeunload` before a navigation starts or the tab
//! closes, and the last events once it goes. The runtime tells the documents
//! it has (`lumen-script`, `leave.rs`); frames on other threads are asked by
//! message and tell theirs as their engines end.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::farewell::Hold;
use lumen_common::msg::{
    DialogKind, DialogRequest, EngineCommand, EngineEvent, LoadKind, SessionEntry,
};
use lumen_common::net::{Destination, Initiator, Request};
use lumen_common::script::{Departure, DomEvent, EventTarget, Leave, ScriptHost as _};
use lumen_common::{Error, Url, external};

use crate::engine::Engine;
use crate::frames::FrameMessage;
use crate::group::Place;
use crate::host::HostLink;
use crate::load::Load;
use crate::state::DocState;

/// How long the documents in other threads may take to answer.
const ASK_LIMIT: Duration = Duration::from_secs(1);

/// Agreed navigations remembered at most.
const MAX_AGREED: usize = 8;

/// Where a document stands with [`Departure`].
#[derive(Default)]
pub(crate) struct Leaving {
    /// It must not open or navigate anything now.
    dismissed: bool,
    /// Its next navigation was agreed to.
    agreed: bool,
    /// Those that are on their way to the shell and back.
    agreed_to: Vec<Option<Url>>,
}

impl DocState {
    pub(crate) fn depart(&mut self, step: Departure) {
        match step {
            Departure::Asking | Departure::Leaving => self.leaving.dismissed = true,
            Departure::Asked => self.leaving.dismissed = false,
            Departure::Agreed => self.leaving.agreed = true,
            Departure::Hidden => self.viewport.visible = false,
        }
    }

    /// Whether script may start `event` as the document is being left.
    pub(crate) fn departs(&self, event: &EngineEvent) -> bool {
        self.leaving.dismissed
            && matches!(
                event,
                EngineEvent::OpenUrl { .. }
                    | EngineEvent::HistoryTraverse(_)
                    | EngineEvent::Download(_)
            )
    }

    pub(crate) fn dismissed(&self) -> bool {
        self.leaving.dismissed
    }

    /// The document navigates itself to `url` (`None`: loads itself again).
    pub(crate) fn note_agreed(&mut self, url: Option<&Url>) {
        if std::mem::take(&mut self.leaving.agreed) {
            let agreed = &mut self.leaving.agreed_to;
            if agreed.len() == MAX_AGREED {
                agreed.remove(0);
            }
            agreed.push(url.cloned());
        }
    }

    /// Whether the page was asked about this navigation as it started it.
    fn take_agreed(&mut self, url: &Url, kind: LoadKind) -> bool {
        let url = (kind != LoadKind::ScriptReload).then_some(url);
        let agreed = &mut self.leaving.agreed_to;
        let at = agreed.iter().position(|a| a.as_ref() == url);
        at.map(|at| agreed.remove(at)).is_some()
    }

    /// Images the last handlers asked for: pages count visits by them.
    fn send_pings(&mut self) {
        let pings: Vec<Url> = std::mem::take(&mut self.image_checks)
            .into_iter()
            .filter(|&img| !self.doc.is_connected(img))
            .filter_map(|img| {
                let src = self.doc.element(img)?.attr("src")?;
                self.doc.resolve_url(src)
            })
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .collect();
        for url in pings {
            let request = Request {
                keepalive: true,
                ..Request::from_client(url, Destination::Image, &self.client())
            };
            let (fetcher, hold) = (Arc::clone(&self.services.fetcher), Hold::new());
            let _ = std::thread::Builder::new()
                .name("lumen-beacon".to_owned())
                .stack_size(crate::loader::FETCH_STACK_SIZE)
                .spawn(move || {
                    let _hold = hold;
                    let _ = fetcher.fetch(&request);
                });
        }
    }
}

/// `beforeunload` of a document without a script realm.
const BEFORE_UNLOAD: DomEvent = DomEvent::simple("beforeunload", false, true);

impl Engine {
    /// A navigation to `url` of the document shown stays within it.
    pub(crate) fn stays_within(&self, url: &Url, kind: LoadKind, entry: &SessionEntry) -> bool {
        self.state().is_some_and(|state| {
            let st = state.borrow();
            match kind {
                LoadKind::Normal => st.is_fragment_navigation(url),
                LoadKind::Traverse => st.shows_document(entry),
                LoadKind::Reload | LoadKind::HardReload | LoadKind::ScriptReload => false,
            }
        })
    }

    /// The document is about to be navigated to `url`: whether it, those in
    /// it and the user let it go.
    pub(crate) fn may_go_to(&mut self, url: &Url, kind: LoadKind) -> bool {
        let Some(state) = self.state() else {
            return true;
        };
        if state.borrow_mut().take_agreed(url, kind) {
            return true;
        }
        if self.ask_to_leave(kind.is_reload(), true) != Leave::Stay {
            return true;
        }
        // (A later navigation, for which the dialog closed, asks itself.)
        if !self.cmds.superseded() {
            self.emit(EngineEvent::Stayed);
        }
        false
    }

    /// A navigation to `url`, which is for another program: the document stays,
    /// though it is asked like before any other.
    pub(crate) fn open_elsewhere(&mut self, mut url: Url, kind: LoadKind, initiator: Initiator) {
        if matches!(self.load, Some(Load::Document(..))) {
            self.abort_load();
        }
        if self.frame_parent.is_some() {
            // (Nothing more comes: the document around need not wait.)
            self.emit(EngineEvent::LoadFailed {
                url: url.clone(),
                error: Error::Cancelled,
            });
        }
        let agreed = self
            .state()
            .is_some_and(|s| s.borrow_mut().take_agreed(&url, kind));
        let checks = self.navigation_checks(&mut url, kind, &initiator);
        if checks.iter().all(|check| check.allows(&url, None))
            && (agreed || self.ask_to_leave(false, true) != Leave::Stay)
        {
            self.hand_over(url, initiator);
        }
    }

    /// Have the shell ask the user whether to open `url` in its program, if
    /// `initiator` may.
    pub(crate) fn hand_over(&mut self, url: Url, initiator: Initiator) {
        let sandbox = self.document_sandbox();
        let state = self.state();
        let acted = || state.as_ref().is_some_and(|s| s.borrow().activation());
        let refusal = match &initiator {
            Initiator::Browser => external::refusal(&url, true, sandbox),
            Initiator::LocalFile => external::refusal(&url, acted(), sandbox),
            Initiator::Origin(source) => external::refusal(&url, source.gesture, sandbox)
                .or_else(|| external::refusal(&url, source.gesture, source.sandbox)),
        };
        if let Some(why) = refusal {
            self.console_error(why);
            return;
        }
        if let Some(state) = state {
            state.borrow_mut().consume_activation();
        }
        if let Some(script) = self.script_rc()
            && let Ok(mut script) = script.try_borrow_mut()
        {
            script.consume_activation();
        }
        self.emit(EngineEvent::External { url, initiator });
    }

    /// Fire `beforeunload`; `show`: ask the user if a document objects.
    pub(crate) fn ask_to_leave(&mut self, reload: bool, show: bool) -> Leave {
        let Some(state) = self.state() else {
            return Leave::Go;
        };
        let handled = |s: &DocState| s.has_inline_handler(EventTarget::Window, &BEFORE_UNLOAD);
        if self.script_rc().is_none() && handled(&state.borrow()) {
            self.ensure_context();
        }
        if let Some(script) = self.script_rc() {
            return script.borrow_mut().before_unload(reload, show);
        }
        let answers = state.borrow_mut().ask_frames();
        let deadline = Instant::now() + ASK_LIMIT;
        let objects = answers.iter().fold(false, |objects, answer| {
            let left = deadline.saturating_duration_since(Instant::now());
            answer.recv_timeout(left).unwrap_or(false) || objects
        });
        if !objects {
            Leave::Go
        } else if !show {
            Leave::Objects
        } else {
            let request = DialogRequest {
                kind: DialogKind::Leave { reload },
                message: String::new(),
                default_text: String::new(),
            };
            match state.borrow_mut().dialog(request).accepted {
                true => Leave::Go,
                false => Leave::Stay,
            }
        }
    }

    /// The document goes for good: its last events.
    pub(crate) fn leave(&mut self) {
        let Some(state) = self.state() else { return };
        if self.script_rc().is_none() {
            let handler = |name| {
                let event = DomEvent::simple(name, false, false);
                state
                    .borrow()
                    .has_inline_handler(EventTarget::Window, &event)
            };
            if handler("pagehide") || handler("unload") {
                self.ensure_context();
            }
        }
        if let Some(script) = self.script_rc() {
            script.borrow_mut().unload();
            self.send_pings();
        }
        self.guarded = false;
    }

    /// (The frames on this thread were told with the document.)
    fn send_pings(&self) {
        if let Some(state) = self.state() {
            state.borrow_mut().send_pings();
        }
        for frame in self.frames.iter().filter_map(|slot| slot.runtime.as_ref()) {
            if let Some(Ok(frame)) = frame.local.as_ref().map(|f| f.try_borrow()) {
                frame.send_pings();
            }
        }
    }

    /// Tell the shell (the document around, for a frame) whether leaving asks
    /// the page first.
    pub(crate) fn report_guard(&mut self) {
        let own = || {
            let attribute = self.state().is_some_and(|s| {
                let st = s.borrow();
                let body = st.doc.body().and_then(|b| st.doc.element(b));
                st.scripting && body.is_some_and(|b| b.has_attr("onbeforeunload"))
            });
            attribute || self.script_rc().is_some_and(|s| s.borrow().guards())
        };
        let guarded = self.frames.iter().any(|slot| slot.guarded) || own();
        if std::mem::replace(&mut self.guarded, guarded) != guarded {
            self.emit(EngineEvent::Guarded(guarded));
        }
    }

    /// The shell answered a dialog. No document of this thread waits for it:
    /// it is that of a frame.
    pub(crate) fn frame_dialog_reply(&mut self, command: EngineCommand) {
        if let Some(frame) = self.asking_frame.take() {
            self.send_to_frame(frame, command);
        }
    }

    /// `element`'s document asks the user whether to leave.
    pub(crate) fn frame_asks(&mut self, element: NodeId, request: DialogRequest) {
        if self.asking_frame.is_some() {
            // (One at a time: this one stays.)
            self.send_to_frame(element, EngineCommand::DialogReply(Default::default()));
            return;
        }
        self.asking_frame = Some(element);
        self.emit(EngineEvent::Dialog(request));
    }
}

impl crate::frames::FrameBridge {
    /// Fire `beforeunload` in the frames on other threads than `askers`, which
    /// wait for the answers.
    pub(crate) fn ask(&self, place: &Place, askers: &[HostLink]) -> Vec<Receiver<bool>> {
        self.elsewhere()
            .into_iter()
            .filter(|frame| !place.on_any(frame.0, askers))
            .map(|(_, messages, commands)| {
                let (answer, rx) = mpsc::channel();
                let _ = messages.send(FrameMessage::Ask {
                    answer,
                    askers: askers.to_vec(),
                });
                let _ = commands.send(EngineCommand::Wake);
                rx
            })
            .collect()
    }
}
