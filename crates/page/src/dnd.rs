//! HTML drag and drop inside a page: a press on a draggable element
//! (`draggable="true"`, links, images) moved past the threshold fires
//! `dragstart`; while the button is held the pointer drives `drag` at the
//! source and `dragenter`/`dragleave`/`dragover` at the element under it
//! (no mouse events, as in Chrome); the release fires `drop` where the last
//! `dragover` accepted it and `dragend` at the source. The script realm
//! keeps the `DataTransfer` store.
//!
//! Files dragged from the OS ([`EngineCommand::FileDrag`](lumen_common::msg::EngineCommand))
//! drive the same target events without a source (no `dragstart`/`drag`/
//! `dragend`); a drop nobody handles lands in a file input under the
//! pointer, else the tab opens the file (Chrome).

use std::sync::atomic::{AtomicU32, Ordering};

use lumen_common::Url;
use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::{InputType, SelectedFile};
use lumen_common::geom::Point;
use lumen_common::msg::{Disposition, EngineEvent, FileDragPhase, Modifiers, MouseButton};
use lumen_common::net::Initiator;
use lumen_common::script::{DomEvent, EventDetail, EventTarget, MouseDetail};

use crate::engine::Engine;
use crate::forms::{self, Kind};

/// How far (CSS px, either axis) a press moves before a drag starts
/// (Chromium's drag threshold).
const DRAG_THRESHOLD: f32 = 4.0;

/// A drag in progress.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DragSession {
    pub source: NodeId,
    /// The element under the pointer (`dragenter`/`dragover` target).
    pub target: Option<NodeId>,
    /// The last `dragover` accepted a drop.
    pub accepted: bool,
}

/// Files dragged from the OS over a document (`DocState::file_drag`).
#[derive(Debug)]
pub(crate) struct FileDrag {
    /// `EventDetail::Drag::file_drag` of its events (≥ 1, new per drag).
    pub id: u32,
    pub files: Vec<SelectedFile>,
    /// The element under the pointer (`dragenter`/`dragover` target).
    pub target: Option<NodeId>,
    /// The last `dragover` accepted a drop.
    pub accepted: bool,
}

/// Next [`FileDrag::id`] (process-wide, so a realm never sees one twice).
static NEXT_FILE_DRAG: AtomicU32 = AtomicU32::new(1);

/// The element a press on `element` would drag: the nearest inclusive
/// ancestor with `draggable="true"`, a link or an image (`draggable=
/// "false"` stops); none inside form controls, which take the press.
pub(crate) fn drag_source(doc: &Document, element: NodeId) -> Option<NodeId> {
    for n in std::iter::once(element).chain(doc.ancestors(element)) {
        let Some(e) = doc.element(n) else { continue };
        if crate::forms::kind(doc, n).is_some_and(|k| {
            !matches!(
                k,
                crate::forms::Kind::Form
                    | crate::forms::Kind::Fieldset
                    | crate::forms::Kind::Output
                    | crate::forms::Kind::Progress
            )
        }) {
            return None;
        }
        match e.attr("draggable") {
            Some(v) if v.eq_ignore_ascii_case("true") => return Some(n),
            Some(v) if v.eq_ignore_ascii_case("false") => return None,
            _ => {}
        }
        if e.is("img") || (e.is("a") && e.attr("href").is_some()) {
            return Some(n);
        }
    }
    None
}

impl Engine {
    fn dispatch_drag(&mut self, node: NodeId, event_type: &'static str, cancelable: bool) -> bool {
        self.dispatch_drag_end(node, event_type, cancelable, false)
    }

    fn dispatch_drag_end(
        &mut self,
        node: NodeId,
        event_type: &'static str,
        cancelable: bool,
        dropped: bool,
    ) -> bool {
        let mouse = self.drag_detail();
        self.dispatch(
            EventTarget::Node(node),
            DomEvent {
                event_type,
                bubbles: true,
                cancelable,
                detail: EventDetail::Drag {
                    mouse,
                    dropped,
                    file_drag: 0,
                },
            },
        )
    }

    /// A target event of OS file drag `id` at `pos`.
    fn dispatch_file_drag(
        &mut self,
        node: NodeId,
        event_type: &'static str,
        cancelable: bool,
        id: u32,
        pos: Point,
    ) -> bool {
        let mouse = MouseDetail {
            pos,
            button: MouseButton::Left,
            buttons: 0,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 0,
        };
        self.dispatch(
            EventTarget::Node(node),
            DomEvent {
                event_type,
                bubbles: true,
                cancelable,
                detail: EventDetail::Drag {
                    mouse,
                    dropped: false,
                    file_drag: id,
                },
            },
        )
    }

    /// `EngineCommand::FileDrag`.
    pub(crate) fn file_drag(&mut self, phase: FileDragPhase, pos: Point, files: Vec<SelectedFile>) {
        match phase {
            FileDragPhase::Over => self.file_drag_over(pos, files),
            FileDragPhase::Drop => {
                self.file_drag_over(pos, files);
                self.file_drop(pos);
            }
            FileDragPhase::Leave => {
                let Some(state) = self.state() else { return };
                let current = state.borrow().file_drag.as_ref().map(|d| (d.id, d.target));
                if let Some((id, Some(target))) = current {
                    self.dispatch_file_drag(target, "dragleave", false, id, pos);
                }
                state.borrow_mut().file_drag = None;
            }
        }
    }

    /// The OS drag entered or moved: starts the drag (`files` non-empty)
    /// if none is in progress, then `dragenter`/`dragleave` when the
    /// element under the pointer changed and `dragover` there.
    fn file_drag_over(&mut self, pos: Point, files: Vec<SelectedFile>) {
        let Some(state) = self.state() else { return };
        let (id, target) = {
            let mut st = state.borrow_mut();
            match &mut st.file_drag {
                Some(d) => {
                    if !files.is_empty() {
                        d.files = files;
                    }
                    (d.id, d.target)
                }
                None if files.is_empty() => return,
                None => {
                    let id = NEXT_FILE_DRAG.fetch_add(1, Ordering::Relaxed);
                    st.file_drag = Some(FileDrag {
                        id,
                        files,
                        target: None,
                        accepted: false,
                    });
                    (id, None)
                }
            }
        };
        let hit = self.hit(pos).and_then(|h| h.element);
        if hit != target {
            if let Some(new) = hit {
                self.dispatch_file_drag(new, "dragenter", true, id, pos);
            }
            if let Some(old) = target {
                self.dispatch_file_drag(old, "dragleave", false, id, pos);
            }
        }
        let accepted = hit.is_some_and(|t| self.dispatch_file_drag(t, "dragover", true, id, pos));
        if let Some(d) = state.borrow_mut().file_drag.as_mut() {
            d.target = hit;
            d.accepted = accepted;
        }
    }

    /// The OS drag was released: `drop` where the last `dragover` accepted
    /// (it gets the files), else `dragleave`. Unless `drop` was canceled,
    /// an enabled file input under the pointer takes the files (`input`,
    /// `change`) and anywhere else the tab navigates to the first file.
    fn file_drop(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        let Some((id, target, accepted)) = state
            .borrow()
            .file_drag
            .as_ref()
            .map(|d| (d.id, d.target, d.accepted))
        else {
            return;
        };
        let canceled = match target {
            Some(t) if accepted => self.dispatch_file_drag(t, "drop", true, id, pos),
            Some(t) => {
                self.dispatch_file_drag(t, "dragleave", false, id, pos);
                false
            }
            None => false,
        };
        let Some(drag) = state.borrow_mut().file_drag.take() else {
            return;
        };
        if canceled || drag.files.is_empty() {
            return;
        }
        let input = target.filter(|&t| {
            let st = state.borrow();
            forms::kind(&st.doc, t) == Some(Kind::Input(InputType::File))
                && !forms::is_disabled(&st.doc, t)
        });
        if let Some(input) = input {
            self.take_files(input, drag.files);
        } else if let Ok(url) = Url::from_file_path(&drag.files[0].path) {
            self.emit(EngineEvent::OpenUrl {
                url,
                disposition: Disposition::CurrentTab,
                post: None,
                // The user dropped it on the page.
                initiator: Initiator::Browser,
            });
        }
    }

    fn drag_detail(&self) -> lumen_common::script::MouseDetail {
        lumen_common::script::MouseDetail {
            pos: self.pointer.pos,
            button: MouseButton::Left,
            buttons: self.pointer.buttons,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 0,
        }
    }

    /// A primary press on `element`: remember it if it can start a drag;
    /// `true` when it can (the press then places no selection drag).
    pub(crate) fn drag_mouse_down(&mut self, element: NodeId, pos: Point) -> bool {
        let source = self
            .state()
            .and_then(|s| drag_source(&s.borrow().doc, element));
        self.pointer.drag_press = source.map(|s| (s, pos));
        source.is_some()
    }

    /// A move with the primary button held: starts a drag past the
    /// threshold and drives it. `true` when the move belongs to a drag
    /// (no mouse events for it).
    pub(crate) fn drag_mouse_move(&mut self, pos: Point) -> bool {
        if self.pointer.drag.is_none() {
            let Some((source, from)) = self.pointer.drag_press else {
                return false;
            };
            if (pos.x - from.x).abs() < DRAG_THRESHOLD && (pos.y - from.y).abs() < DRAG_THRESHOLD {
                return false;
            }
            self.pointer.drag_press = None;
            let connected = self
                .state()
                .is_some_and(|s| s.borrow().doc.is_connected(source));
            if !connected || self.dispatch_drag(source, "dragstart", true) {
                return false;
            }
            // The press becomes the drag: no selection drag, no click.
            if let Some(state) = self.state() {
                state.borrow_mut().selection_drag = None;
            }
            self.pointer.down = None;
            let detail = self.drag_detail();
            self.dispatch_mouse(source, "pointercancel", true, detail);
            self.pointer.drag = Some(DragSession {
                source,
                target: None,
                accepted: false,
            });
        }
        self.drag_step();
        true
    }

    /// One drag step at the pointer: `drag` at the source, then
    /// `dragenter` (new target), `dragleave` (old target), `dragover`.
    fn drag_step(&mut self) {
        let Some(session) = self.pointer.drag else {
            return;
        };
        if self.dispatch_drag(session.source, "drag", true) {
            self.drag_cancel();
            return;
        }
        let hit = self.hit(self.pointer.pos).and_then(|h| h.element);
        let mut target = session.target;
        if hit != target {
            if let Some(new) = hit {
                self.dispatch_drag(new, "dragenter", true);
            }
            if let Some(old) = target {
                self.dispatch_drag(old, "dragleave", false);
            }
            target = hit;
        }
        let accepted = target.is_some_and(|t| self.dispatch_drag(t, "dragover", true));
        if let Some(d) = self.pointer.drag.as_mut() {
            d.target = target;
            d.accepted = accepted;
        }
    }

    /// The primary button released: `drop` where accepted (else
    /// `dragleave`), then `dragend`. `true` when a drag ended (no mouse
    /// events for the release).
    pub(crate) fn drag_mouse_up(&mut self) -> bool {
        self.pointer.drag_press = None;
        let Some(session) = self.pointer.drag.take() else {
            return false;
        };
        let dropped = match session.target {
            Some(target) if session.accepted => {
                self.dispatch_drag(target, "drop", true);
                true
            }
            Some(target) => {
                self.dispatch_drag(target, "dragleave", false);
                false
            }
            None => false,
        };
        self.dispatch_drag_end(session.source, "dragend", false, dropped);
        true
    }

    /// Escape (or a canceled `drag`): `dragleave` at the target, `dragend`
    /// at the source with no operation.
    pub(crate) fn drag_cancel(&mut self) {
        let Some(session) = self.pointer.drag.take() else {
            return;
        };
        if let Some(target) = session.target {
            self.dispatch_drag(target, "dragleave", false);
        }
        self.dispatch_drag_end(session.source, "dragend", false, false);
    }
}
