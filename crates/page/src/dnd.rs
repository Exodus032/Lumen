//! HTML drag and drop. A press on a draggable element (`draggable="true"`,
//! links, images) moved past the threshold fires `dragstart`; while the
//! button is held `drag` goes to the source and `dragenter`/`dragleave`/
//! `dragover` to the element under the pointer (no mouse events, as in
//! Chrome), again every [`REPEAT`] while the pointer rests; the release
//! fires `drop` where the last `dragover` accepted it and `dragend` at the
//! source. Text dropped on a field nobody handled the drop for is inserted.
//! From `dragstart` on the engine keeps what is dragged ([`DragData`]): a
//! realm can be read by its page, so it gets only formats, file types and
//! their number until a `drop` is dispatched in it ([`Dropped`]). A
//! translucent picture of the source ([`DragImage`]) follows the pointer.
//!
//! Drags from elsewhere drive the same target events without a source (no
//! `dragstart`/`drag`/`dragend`): files dragged from the OS
//! ([`EngineCommand::FileDrag`]), and in a child frame a drag that started
//! in a document around it ([`EngineCommand::FrameDrag`]). A file drop
//! nobody handles lands in a file input under the pointer, else the tab
//! opens the file (Chrome).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::display::{DisplayItem, DisplayList, FrameContentRef};
use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::{InputType, SelectedFile, TextSelection};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::msg::{
    Disposition, DragData, EngineCommand, EngineEvent, FileDragPhase, Modifiers, MouseButton,
};
use lumen_common::net::Initiator;
use lumen_common::script::{
    DomEvent, DragOperation, EventDetail, EventTarget, InputKind, MouseDetail,
};
use lumen_common::style::{Color, Cursor, FilterOp, LengthPercentage, ObjectFit};

use crate::controls::{insertion, max_length, prepare_insert};
use crate::editing;
use crate::engine::Engine;
use crate::fields;
use crate::forms::{self, Kind};
use crate::selection::PageSelection;
use crate::state::DocState;

/// How far (CSS px, either axis) a press moves before a drag starts
/// (Chromium's drag threshold).
const DRAG_THRESHOLD: f32 = 4.0;
/// Chrome's drag loop on Windows runs this often while the pointer rests.
const REPEAT: Duration = Duration::from_millis(50);
/// Largest side of a dragged image (Blink's `kMaxDragImageSize`).
const MAX_IMAGE: f32 = 400.0;
/// Blink's `kDragImageAlpha` for images.
const IMAGE_ALPHA: f32 = 0.5;
const ELEMENT_ALPHA: f32 = 0.75;

/// What is under a dragged pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DropTarget {
    Element(NodeId),
    /// The iframe element whose document handles the drag.
    Frame(NodeId),
}

/// A drag that started in this document.
#[derive(Debug, Clone)]
pub(crate) struct DragSession {
    pub source: NodeId,
    data: Arc<DragData>,
    target: Option<DropTarget>,
    /// The answer of the last `dragover` (`None`: a drop is refused).
    pub operation: DragOperation,
    /// When to step again if the pointer rests.
    pub next: Instant,
}

/// The picture under the pointer during a drag.
#[derive(Debug)]
pub(crate) struct DragImage {
    content: FrameContentRef,
    size: Size,
    /// The pointer's place in it.
    hotspot: Point,
    alpha: f32,
}

/// A drag from elsewhere over a document (`DocState::file_drag`).
#[derive(Debug)]
pub(crate) struct FileDrag {
    /// `EventDetail::Drag::file_drag` of its events (≥ 1, new per drag).
    pub id: u32,
    pub files: Vec<SelectedFile>,
    /// What an in-page drag carries (OS drags: `None`).
    pub data: Option<Arc<DragData>>,
    target: Option<DropTarget>,
    operation: DragOperation,
}

/// The contents of the `drop` being dispatched (`DocState::dropped`).
#[derive(Debug)]
pub(crate) struct Dropped {
    pub data: Option<Arc<DragData>>,
    pub files: Vec<SelectedFile>,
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

impl DocState {
    /// The editable field or editing host around `element` that takes
    /// dropped text.
    pub(crate) fn text_drop_target(&self, element: NodeId) -> Option<NodeId> {
        crate::input::event_path(&self.doc, element).find(|&n| {
            self.is_editable_text(n)
                || (forms::kind(&self.doc, n) == Some(Kind::Editable)
                    && self
                        .doc
                        .element(n)
                        .and_then(|e| e.attr("contenteditable"))
                        .is_some_and(|v| !v.eq_ignore_ascii_case("false")))
        })
    }
}

/// The pointer for an operation.
fn cursor_of(operation: DragOperation) -> Cursor {
    match operation {
        DragOperation::None => Cursor::NoDrop,
        DragOperation::Copy => Cursor::Copy,
        DragOperation::Link => Cursor::Alias,
        DragOperation::Move => Cursor::Default,
    }
}

fn minus(a: Point, b: Point) -> Point {
    Point::new(a.x - b.x, a.y - b.y)
}

impl Engine {
    /// Dispatch a drag event; `foreign`: the number of a drag from
    /// elsewhere (0: this document's).
    fn dispatch_drag(
        &mut self,
        node: NodeId,
        event_type: &'static str,
        cancelable: bool,
        operation: DragOperation,
        foreign: u32,
        pos: Point,
    ) -> bool {
        self.dispatch_drag_between(node, None, event_type, cancelable, operation, foreign, pos)
    }

    /// [`Self::dispatch_drag`] with the element the pointer comes from
    /// (`dragenter`) or goes to (`dragleave`).
    #[allow(clippy::too_many_arguments)]
    fn dispatch_drag_between(
        &mut self,
        node: NodeId,
        related: Option<NodeId>,
        event_type: &'static str,
        cancelable: bool,
        operation: DragOperation,
        foreign: u32,
        pos: Point,
    ) -> bool {
        let mouse = MouseDetail {
            pos,
            button: MouseButton::Left,
            buttons: if foreign == 0 {
                self.pointer.buttons
            } else {
                0
            },
            modifiers: Modifiers::default(),
            related,
            click_count: 0,
            movement: Point::default(),
        };
        self.dispatch(
            EventTarget::Node(node),
            DomEvent {
                event_type,
                bubbles: true,
                cancelable,
                detail: EventDetail::Drag {
                    mouse,
                    operation,
                    file_drag: foreign,
                },
            },
        )
    }

    /// What is under a pointer at `pos` for a drag.
    fn drop_target_at(&mut self, pos: Point) -> Option<DropTarget> {
        if let Some(frame) = self.frame_element_at(pos) {
            return Some(DropTarget::Frame(frame));
        }
        self.hit(pos)
            .and_then(|h| h.element)
            .map(DropTarget::Element)
    }

    fn send_frame_drag(
        &self,
        frame: NodeId,
        phase: FileDragPhase,
        pos: Point,
        data: Option<Arc<DragData>>,
        files: Vec<SelectedFile>,
    ) {
        let pos = self.to_frame(frame, pos);
        self.tell_corner_of(frame);
        self.send_to_frame(
            frame,
            EngineCommand::FrameDrag {
                phase,
                pos,
                data,
                files,
            },
        );
    }

    /// The pointer of a drag is at `pos`, after `old`: `dragenter` (new
    /// target), `dragleave` (old target), `dragover`. Returns the target and
    /// its answer; a frame answers later (`EngineEvent::DragOperation`).
    fn drag_over(
        &mut self,
        pos: Point,
        old: Option<DropTarget>,
        operation: DragOperation,
        foreign: u32,
        data: Option<Arc<DragData>>,
        files: &[SelectedFile],
    ) -> (Option<DropTarget>, DragOperation) {
        let new = self.drop_target_at(pos);
        if new != old {
            let element = |t| match t {
                Some(DropTarget::Element(n)) => Some(n),
                _ => None,
            };
            let (from, to) = (element(old), element(new));
            let none = DragOperation::None;
            if let Some(n) = to {
                self.dispatch_drag_between(n, from, "dragenter", true, none, foreign, pos);
            }
            match old {
                Some(DropTarget::Element(o)) => {
                    self.dispatch_drag_between(o, to, "dragleave", false, none, foreign, pos);
                }
                Some(DropTarget::Frame(f)) => {
                    self.send_frame_drag(f, FileDragPhase::Leave, pos, None, Vec::new());
                }
                None => {}
            }
        }
        let operation = match new {
            Some(DropTarget::Element(n)) => {
                if let Some(state) = self.state() {
                    state.borrow_mut().drag_operation = DragOperation::None;
                }
                if self.dispatch_drag(n, "dragover", true, DragOperation::None, foreign, pos) {
                    let told = self.state().map(|s| s.borrow().drag_operation);
                    told.filter(|&o| o != DragOperation::None)
                        .unwrap_or(DragOperation::Copy)
                } else if self.takes_dropped_files(n, files) {
                    DragOperation::Copy
                } else {
                    DragOperation::None
                }
            }
            Some(DropTarget::Frame(f)) => {
                let data = data.map(|d| Arc::new(d.before_drop()));
                let files = files.iter().map(SelectedFile::before_drop).collect();
                self.send_frame_drag(f, FileDragPhase::Over, pos, data, files);
                if new == old {
                    operation
                } else {
                    DragOperation::None
                }
            }
            None => DragOperation::None,
        };
        (new, operation)
    }

    /// Whether `node` is a file input that takes these files dropped on it:
    /// several only with `multiple`.
    fn takes_dropped_files(&self, node: NodeId, files: &[SelectedFile]) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let st = state.borrow();
        forms::kind(&st.doc, node) == Some(Kind::Input(InputType::File))
            && !forms::is_disabled(&st.doc, node)
            && (files.len() == 1
                || !files.is_empty()
                    && st
                        .doc
                        .element(node)
                        .is_some_and(|e| e.has_attr("multiple") || e.has_attr("webkitdirectory")))
    }

    /// The button of a drag was released at `pos` over `target`: `drop`
    /// where it is accepted, else `dragleave`. `true` when nobody handled a
    /// drop in this document.
    fn drag_drop(
        &mut self,
        pos: Point,
        target: Option<DropTarget>,
        operation: DragOperation,
        foreign: u32,
        data: Option<&Arc<DragData>>,
        files: &[SelectedFile],
    ) -> bool {
        match target {
            Some(DropTarget::Element(n)) if operation != DragOperation::None => {
                let Some(state) = self.state() else {
                    return false;
                };
                state.borrow_mut().dropped = Some(Dropped {
                    data: data.cloned(),
                    files: files.to_vec(),
                });
                let handled = self.dispatch_drag(n, "drop", true, operation, foreign, pos);
                state.borrow_mut().dropped = None;
                if handled {
                    return false;
                }
                if files.is_empty()
                    && let Some(data) = data
                {
                    self.drop_text(n, pos, data);
                }
                true
            }
            Some(DropTarget::Element(n)) => {
                self.dispatch_drag(n, "dragleave", false, DragOperation::None, foreign, pos);
                true
            }
            Some(DropTarget::Frame(f)) => {
                self.send_frame_drag(f, FileDragPhase::Drop, pos, data.cloned(), files.to_vec());
                // (`drop` there comes before `dragend` here.)
                self.run_frame(f);
                false
            }
            None => true,
        }
    }

    /// Default action of a `drop`: insert the text at `pos` in the field or
    /// editing host around `element`, which takes the focus.
    fn drop_text(&mut self, element: NodeId, pos: Point, data: &DragData) {
        let Some(state) = self.state() else { return };
        let (Some(text), image) = (data.text().or(data.image()), data.image()) else {
            return;
        };
        let Some(field) = state.borrow().text_drop_target(element) else {
            return;
        };
        self.move_focus(Some(field), false);
        if state.borrow().is_editable_text(field) {
            let (prepared, max, start) = {
                let mut st = state.borrow_mut();
                st.update_style();
                st.flush_layout();
                let local = st.to_layout_space(field, pos);
                let (value, _) = st.text_state(field);
                let at = st
                    .geometry(field)
                    .and_then(|g| fields::hit_offset(g, local))
                    .map_or(value.len(), |o| o as usize);
                st.select_text(field, TextSelection::caret(editing::to_u32(at)));
                st.forms.clipboard = Some(text.to_owned());
                (prepare_insert(&st, field, text), max_length(&st, field), at)
            };
            if prepared.is_empty() && !text.is_empty() {
                // Not a number: Chrome tells the page, the value stays.
                if !self.fire_input(field, true, InputKind::InsertFromDrop, None) {
                    state.borrow_mut().forms.clipboard = None;
                    self.fire_input(field, false, InputKind::InsertFromDrop, None);
                }
                state.borrow_mut().forms.clipboard = None;
                return;
            }
            let inserted = self.edit(
                field,
                InputKind::InsertFromDrop,
                None,
                &insertion(max, prepared),
                false,
            );
            let mut st = state.borrow_mut();
            st.forms.clipboard = None;
            if inserted {
                // What was dropped is selected.
                let (_, sel) = st.text_state(field);
                let end = sel.focus() as usize;
                st.select_text(field, editing::selection(start.min(end), end));
            }
            return;
        }
        let Some(caret) = state.borrow().caret_at(pos, self.scroll) else {
            return;
        };
        self.apply_user_selection(Some(PageSelection::caret(caret)));
        let (command, text) = match image {
            Some(markup) => ("insertImageFromDrop", markup),
            None if data.is_url() => ("insertFromDrop", text),
            None => ("insertWordFromDrop", text),
        };
        self.rich_edit(field, command, Some(text));
    }

    // --- drags from elsewhere ----------------------------------------------------

    /// `EngineCommand::FileDrag` and `EngineCommand::FrameDrag`.
    pub(crate) fn foreign_drag(
        &mut self,
        phase: FileDragPhase,
        pos: Point,
        data: Option<Arc<DragData>>,
        files: Vec<SelectedFile>,
    ) {
        match phase {
            FileDragPhase::Over => self.foreign_over(pos, data, files),
            FileDragPhase::Drop => {
                self.foreign_over(pos, data, files);
                self.foreign_drop(pos);
            }
            FileDragPhase::Leave => {
                let Some(state) = self.state() else { return };
                let Some(drag) = state.borrow_mut().file_drag.take() else {
                    return;
                };
                match drag.target {
                    Some(DropTarget::Element(n)) => {
                        let none = DragOperation::None;
                        // (Its store is still wanted by the event.)
                        let id = drag.id;
                        state.borrow_mut().file_drag = Some(drag);
                        self.dispatch_drag(n, "dragleave", false, none, id, pos);
                        state.borrow_mut().file_drag = None;
                    }
                    Some(DropTarget::Frame(f)) => {
                        self.send_frame_drag(f, FileDragPhase::Leave, pos, None, Vec::new());
                    }
                    None => {}
                }
            }
        }
    }

    /// The drag entered or moved: starts it if none is in progress (`data`
    /// or `files` say what it carries), then its events.
    fn foreign_over(&mut self, pos: Point, data: Option<Arc<DragData>>, files: Vec<SelectedFile>) {
        let Some(state) = self.state() else { return };
        let (id, target, operation, data, files) = {
            let mut st = state.borrow_mut();
            let carries = data.is_some() || !files.is_empty();
            let drag = match &mut st.file_drag {
                Some(d) => {
                    if !files.is_empty() {
                        d.files = files;
                    }
                    // (With values once it is dropped.)
                    if data.is_some() {
                        d.data = data;
                    }
                    d
                }
                None if !carries => return,
                slot => slot.insert(FileDrag {
                    id: NEXT_FILE_DRAG.fetch_add(1, Ordering::Relaxed),
                    files,
                    data,
                    target: None,
                    operation: DragOperation::None,
                }),
            };
            (
                drag.id,
                drag.target,
                drag.operation,
                drag.data.clone(),
                drag.files.clone(),
            )
        };
        let (target, operation) = self.drag_over(pos, target, operation, id, data, &files);
        if let Some(d) = state.borrow_mut().file_drag.as_mut() {
            d.target = target;
            d.operation = operation;
        }
        if self.frame_parent.is_some() {
            self.emit(EngineEvent::DragOperation(operation));
        }
    }

    /// The drag was released: unless a `drop` listener took the files, an
    /// enabled file input under the pointer does (`input`, `change`), and
    /// anywhere else the first one is opened.
    fn foreign_drop(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        let Some((id, target, operation, data, files)) = state
            .borrow()
            .file_drag
            .as_ref()
            .map(|d| (d.id, d.target, d.operation, d.data.clone(), d.files.clone()))
        else {
            return;
        };
        let unhandled = self.drag_drop(pos, target, operation, id, data.as_ref(), &files);
        state.borrow_mut().file_drag = None;
        if !unhandled || files.is_empty() {
            return;
        }
        let input = match target {
            Some(DropTarget::Element(t)) => {
                let st = state.borrow();
                (forms::kind(&st.doc, t) == Some(Kind::Input(InputType::File))).then_some(t)
            }
            _ => None,
        };
        if let Some(input) = input {
            if self.takes_dropped_files(input, &files) {
                self.take_files(input, files);
            }
        } else if let Ok(url) = Url::from_file_path(&files[0].path) {
            self.emit(EngineEvent::OpenUrl {
                url,
                // (A frame does not give way to the file.)
                disposition: if self.frame_parent.is_some() {
                    Disposition::NewForegroundTab
                } else {
                    Disposition::CurrentTab
                },
                post: None,
                // The user dropped it on the page.
                initiator: Initiator::Browser,
            });
        }
    }

    /// The document in `frame` answered the drag over it.
    pub(crate) fn frame_drag_operation(&mut self, frame: NodeId, operation: DragOperation) {
        let over = Some(DropTarget::Frame(frame));
        if let Some(d) = self.pointer.drag.as_mut().filter(|d| d.target == over) {
            d.operation = operation;
            self.set_link_hover(None, cursor_of(operation));
            return;
        }
        let Some(state) = self.state() else { return };
        let ours = {
            let mut st = state.borrow_mut();
            let drag = st.file_drag.as_mut().filter(|d| d.target == over);
            drag.map(|d| d.operation = operation).is_some()
        };
        if ours && self.frame_parent.is_some() {
            self.emit(EngineEvent::DragOperation(operation));
        }
    }

    // --- drags from this document --------------------------------------------------

    /// The text node a single press at `pos` would drag the selected text by.
    fn pressed_selection(&self, element: NodeId, pos: Point) -> Option<NodeId> {
        let state = self.state()?;
        if self.pointer.count != 1 || state.borrow().text_drop_target(element).is_some() {
            return None;
        }
        self.on_selection(pos).map(|at| at.node)
    }

    /// A primary press on `element`: remember it if it can start a drag;
    /// `true` when it can (the press then places no selection drag).
    pub(crate) fn drag_mouse_down(&mut self, element: NodeId, pos: Point) -> bool {
        let source = self
            .state()
            .and_then(|s| drag_source(&s.borrow().doc, element))
            .or_else(|| self.pressed_selection(element, pos));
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
            let Some(state) = self.state() else {
                return false;
            };
            {
                let mut st = state.borrow_mut();
                if !st.doc.is_connected(source) {
                    return false;
                }
                st.drag_data = None;
                st.drag_image = None;
            }
            if self.dispatch_drag(source, "dragstart", true, DragOperation::None, 0, pos) {
                return false;
            }
            // The press becomes the drag: no selection drag, no click.
            self.pointer.caret_on_release = false;
            state.borrow_mut().selection_drag = None;
            self.pointer.down = None;
            self.pointer.drag_image = self.make_drag_image(source, from);
            let detail = MouseDetail {
                pos: self.pointer.pos,
                button: MouseButton::Left,
                buttons: self.pointer.buttons,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 0,
                movement: Point::default(),
            };
            self.dispatch_mouse(source, "pointercancel", true, detail);
            let data = state.borrow_mut().drag_data.take().unwrap_or_default();
            self.pointer.drag = Some(DragSession {
                source,
                data,
                target: None,
                operation: DragOperation::None,
                next: Instant::now(),
            });
        }
        self.drag_step();
        true
    }

    /// One drag step at the pointer: `drag` at the source, then the events
    /// of what is under it.
    pub(crate) fn drag_step(&mut self) {
        let Some(session) = self.pointer.drag.clone() else {
            return;
        };
        let pos = self.pointer.pos;
        let none = DragOperation::None;
        if self.dispatch_drag(session.source, "drag", true, none, 0, pos) {
            self.drag_cancel();
            return;
        }
        let (target, operation) = self.drag_over(
            pos,
            session.target,
            session.operation,
            0,
            Some(session.data),
            &[],
        );
        if let Some(d) = self.pointer.drag.as_mut() {
            d.target = target;
            d.operation = operation;
            d.next = Instant::now() + REPEAT;
        }
        self.set_link_hover(None, cursor_of(operation));
        // The picture moved.
        self.frame_dirty |= self.pointer.drag_image.is_some();
    }

    /// The pointer rests during a drag: step again when it is time.
    pub(crate) fn drag_repeat(&mut self, now: Instant) {
        if self.pointer.drag.as_ref().is_some_and(|d| d.next <= now) {
            self.drag_step();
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
        self.end_drag_image();
        let pos = self.pointer.pos;
        let operation = session.operation;
        self.drag_drop(pos, session.target, operation, 0, Some(&session.data), &[]);
        self.dispatch_drag(session.source, "dragend", false, operation, 0, pos);
        true
    }

    /// Escape (or a canceled `drag`): `dragleave` at the target, `dragend`
    /// at the source with no operation.
    pub(crate) fn drag_cancel(&mut self) {
        let Some(session) = self.pointer.drag.take() else {
            return;
        };
        self.end_drag_image();
        let (pos, none) = (self.pointer.pos, DragOperation::None);
        self.drag_drop(pos, session.target, none, 0, None, &[]);
        self.dispatch_drag(session.source, "dragend", false, none, 0, pos);
        self.set_link_hover(None, Cursor::Default);
    }

    // --- the drag's picture -----------------------------------------------------------

    fn end_drag_image(&mut self) {
        if self.pointer.drag_image.take().is_some() {
            self.frame_dirty = true;
        }
    }

    /// The picture for a drag of `source` pressed at `from`: what
    /// `setDragImage()` chose, else the source as it is painted.
    fn make_drag_image(&mut self, source: NodeId, from: Point) -> Option<DragImage> {
        let state = self.state()?;
        let mut st = state.borrow_mut();
        let custom = st.drag_image.take();
        let node = custom.map_or(source, |c| c.0);
        st.update_style();
        st.flush_layout();
        let rendered = st.doc.is_connected(node);
        // An image is shown whole and small enough to see what is below.
        if let Some(image) = st.drag_picture(node) {
            let natural = Size::new(image.width as f32, image.height as f32);
            let shown = if rendered && custom.is_none() {
                st.border_box(node)?
            } else {
                Rect::from_origin_size(Point::ZERO, natural)
            };
            let scale = (MAX_IMAGE / shown.width.max(shown.height).max(1.0)).min(1.0);
            let size = Size::new(shown.width * scale, shown.height * scale);
            if size.is_empty() {
                return None;
            }
            let hotspot = custom.map_or(minus(from, shown.origin()), |c| c.1);
            let mut list = DisplayList::new(size, Color::TRANSPARENT);
            list.push(DisplayItem::Image {
                rect: Rect::from_origin_size(Point::ZERO, size),
                image,
                fit: ObjectFit::Fill,
                position: (LengthPercentage::Px(0.0), LengthPercentage::Px(0.0)),
                opacity: 1.0,
            });
            return Some(DragImage::new(
                list,
                Point::ZERO,
                size,
                Point::new(hotspot.x * scale, hotspot.y * scale),
                IMAGE_ALPHA,
            ));
        }
        if !rendered {
            return None;
        }
        let inside = |n: NodeId| {
            std::iter::successors(Some(n), |&n| st.doc.flat_parent(n)).any(|n| n == node)
        };
        let (list, bounds) = self.services.display.build_subset(&st.layout, &inside)?;
        let hotspot = match custom {
            Some(c) => c.1,
            None => match st.border_box(node) {
                Some(b) => minus(from, b.origin()),
                None => Point::new(bounds.width / 2.0, bounds.height / 2.0),
            },
        };
        Some(DragImage::new(
            list,
            bounds.origin(),
            bounds.size(),
            hotspot,
            ELEMENT_ALPHA,
        ))
    }

    /// Paint the drag's picture over the page.
    pub(crate) fn paint_drag_image(&self, list: &mut DisplayList) {
        if let Some(image) = &self.pointer.drag_image {
            image.paint(list, self.pointer.pos);
        }
    }
}

impl DragImage {
    /// `list` seen through the window `size` at `origin`.
    fn new(list: DisplayList, origin: Point, size: Size, hotspot: Point, alpha: f32) -> DragImage {
        let content = FrameContentRef::new();
        content.set(Some(Arc::new(list)), origin, size);
        DragImage {
            content,
            size,
            hotspot,
            alpha,
        }
    }

    fn paint(&self, list: &mut DisplayList, pointer: Point) {
        let rect = Rect::from_origin_size(minus(pointer, self.hotspot), self.size);
        list.push(DisplayItem::PushFilter {
            ops: Arc::new([FilterOp::Opacity(self.alpha)]),
            bounds: rect,
        });
        list.push(DisplayItem::Frame {
            rect,
            content: self.content.clone(),
        });
        list.push(DisplayItem::PopClip);
    }
}
