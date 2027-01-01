//! User input → trusted DOM events and their default actions (PLAN.md §8.2
//! "Events"): hover/active designations from hit tests, mouse events with
//! enter/leave, clicks (≤ 500 ms double clicks), link activation, focus on
//! mousedown, Tab navigation, Enter on links, `KeyUnhandled` for keys the
//! page does not consume, plus the link status bubble and cursor.

use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId};
use lumen_common::frameset::{self, Border, Dragged};
use lumen_common::geom::{Point, Size};
use lumen_common::msg::{
    ContextMenuRequest, Disposition, DownloadRequest, EngineCommand, EngineEvent, InputEvent, Key,
    KeyEvent, Modifiers, MouseButton, NamedKey, PictureInPictureNews,
};
use lumen_common::net::{Client, Initiator, ReferrerPolicy};
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, MouseDetail, NavigateEvent, NavigateResult, NavigationType,
    ScriptHost as _,
};
use lumen_common::security::Sandbox;
use lumen_common::style::{Cursor, Display, Overflow, StyleMap, Visibility};

use crate::engine::{Content, Engine};
use crate::state::{DocState, Task};
use crate::targets::{Opening, opens_alone};

/// Longest gap between two clicks of a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// Pointer and click state of a tab, used to emit events only on change.
#[derive(Debug)]
pub(crate) struct Pointer {
    /// Last reported `LinkHovered` target.
    pub link: Option<Url>,
    /// Last reported cursor.
    pub cursor: Cursor,
    /// Element under the pointer (mouseover/out, `:hover`).
    pub over: Option<NodeId>,
    /// Last pointer position (document coordinates).
    pub pos: Point,
    /// The document scroll offset `pos` was taken at.
    pub pos_scroll: Point,
    /// The layout `over` was found in.
    pub layout: u64,
    /// The pointer is over the page (a move arrived since the last leave).
    pub inside: bool,
    /// DOM `buttons` mask.
    pub buttons: u16,
    /// The border of a frameset being dragged and where the drag was last.
    pub split: Option<(Border, Point)>,
    /// The frame whose document asked for the pointer (`requestPointerLock`).
    pub lock_frame: Option<NodeId>,
    /// The frame with what has the whole screen.
    pub full_frame: Option<NodeId>,
    /// The frame whose video has a window of its own.
    pub picture_frame: Option<NodeId>,
    /// Element and button of the last `MouseDown`.
    pub down: Option<(NodeId, MouseButton)>,
    /// Click count of the current press (`detail`).
    pub count: u32,
    /// Target, button and time of the last press (double-click detection).
    pub last_press: Option<(NodeId, MouseButton, Instant)>,
    /// A primary press on a draggable element: the source and where.
    pub drag_press: Option<(NodeId, Point)>,
    /// The press was on selected text, which is not dragged so far.
    pub caret_on_release: bool,
    /// The HTML drag in progress.
    pub drag: Option<crate::dnd::DragSession>,
    pub drag_image: Option<crate::dnd::DragImage>,
    /// The frame a primary press went to: it gets the moves and the
    /// release, wherever they happen.
    pub press_frame: Option<NodeId>,
}

impl Default for Pointer {
    fn default() -> Pointer {
        Pointer {
            link: None,
            cursor: Cursor::Default,
            over: None,
            pos: Point::ZERO,
            pos_scroll: Point::ZERO,
            layout: 0,
            inside: false,
            buttons: 0,
            split: None,
            lock_frame: None,
            full_frame: None,
            picture_frame: None,
            down: None,
            count: 0,
            last_press: None,
            drag_press: None,
            caret_on_release: false,
            drag: None,
            drag_image: None,
            press_frame: None,
        }
    }
}

/// What is under the pointer.
pub(crate) struct Hit {
    /// The element (text designates its parent).
    pub(crate) element: Option<NodeId>,
    link: Option<Link>,
    cursor: Cursor,
}

struct Link {
    url: Url,
    /// The `<a>` or `<area>` (`None`: a link in a PDF).
    element: Option<NodeId>,
    /// The `target` attribute.
    target: Option<String>,
    rel: Option<String>,
    /// `rel=noreferrer`, `referrerpolicy`.
    referrer: Option<ReferrerPolicy>,
}

impl Link {
    fn initiator(&self, client: Client) -> Initiator {
        let mut initiator = client.initiator;
        if let Some(policy) = self.referrer {
            initiator.refer_with(policy);
        }
        initiator
    }
}

pub(crate) fn button_bit(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        MouseButton::Back => 8,
        MouseButton::Forward => 16,
    }
}

/// The border at `pos` of `element`, a frameset, if it may be dragged.
fn split_at(st: &DocState, element: NodeId, pos: Point) -> Option<Border> {
    if !st.doc.element(element)?.is("frameset") {
        return None;
    }
    let corner = st.raw_rect(element)?;
    let at = Point::new(pos.x - corner.x, pos.y - corner.y);
    frameset::border_at(&st.doc, element, at, st.viewport.size)
}

impl Engine {
    pub(crate) fn input(&mut self, event: InputEvent) {
        if self.inspector.is_some() && self.picks(&event) {
            return;
        }
        self.cookie_windows_input(&event);
        if self.locked_input(&event) || self.route_to_frame(&event) {
            return;
        }
        if matches!(event, InputEvent::MouseDown { .. } | InputEvent::KeyDown(_)) {
            self.autofill_gesture();
        }
        match event {
            InputEvent::MouseMove { pos } => self.mouse_move(pos),
            InputEvent::LockedMove { .. } => {}
            InputEvent::MouseLeave => {
                self.pointer.down = None;
                self.pointer.inside = false;
                self.update_hover(None, Modifiers::default());
                self.set_link_hover(None, Cursor::Default);
            }
            InputEvent::MouseDown {
                pos,
                button,
                modifiers,
            } => self.mouse_down(pos, button, modifiers),
            InputEvent::MouseUp {
                pos,
                button,
                modifiers,
            } => self.mouse_up(pos, button, modifiers),
            InputEvent::KeyDown(key) => self.key_down(key),
            InputEvent::KeyUp(key) => {
                self.text_suppressed = false;
                // Keys of the select's list and of the media controls are
                // theirs, not the page's.
                let taken = self.state().is_some_and(|s| {
                    let st = s.borrow();
                    st.forms.popup.is_some() || st.forms.media.is_some()
                });
                let canceled = !taken
                    && self
                        .key_target()
                        .is_some_and(|target| self.dispatch(target, key_event("keyup", key)));
                if key.key == Key::Character(' ') {
                    self.release_space(canceled);
                }
            }
            InputEvent::Text(ch) => self.text_input(ch),
            InputEvent::Composition { text, cursor } => self.ime_composition(&text, cursor),
            InputEvent::CompositionEnd { committed } => self.ime_commit(&committed),
            InputEvent::Wheel { pos, dx, dy } => self.wheel(pos, dx, dy),
        }
    }

    /// Wheel over the page: the innermost scroll container under the
    /// pointer that can scroll in the direction consumes first, then its
    /// ancestors and finally the document (overscroll chaining).
    fn wheel(&mut self, pos: Point, dx: f32, dy: f32) {
        self.pointer.pos = pos;
        self.pointer.inside = true;
        self.pointer.pos_scroll = self.scroll;
        let hit = self.state().and_then(|s| {
            let mut st = s.borrow_mut();
            st.update_style();
            st.flush_layout();
            st.layout.hit_test_at(pos, self.scroll)
        });
        // A canceled `wheel` event suppresses the scroll (listeners on the
        // window, document and body are passive by default, as in Chrome).
        if let Some(element) = hit.and_then(|node| {
            let state = self.state()?;
            let st = state.borrow();
            event_path(&st.doc, node).find(|&n| st.doc.node(n).is_element())
        }) {
            let detail = EventDetail::Wheel {
                mouse: MouseDetail {
                    pos: self.pointer.pos,
                    ..self.mouse(MouseButton::Left, Modifiers::default(), None)
                },
                dx,
                dy,
            };
            let prevented = self.dispatch(
                EventTarget::Node(element),
                DomEvent {
                    event_type: "wheel",
                    bubbles: true,
                    cancelable: true,
                    detail,
                },
            );
            if prevented {
                return;
            }
        }
        self.wheel_scroll(hit, dx, dy);
    }

    /// What a wheel over `hit` scrolls; a frame without room for it leaves
    /// it to the document around it.
    pub(crate) fn wheel_scroll(&mut self, hit: Option<NodeId>, mut dx: f32, mut dy: f32) {
        let Some(state) = self.state() else {
            return;
        };
        let (passes, stop) = {
            let mut st = state.borrow_mut();
            if let Some(node) = hit {
                dy = st.scroll_listbox(node, dy);
                (dx, dy) = st.scroll_chain(node, dx, dy);
            }
            // (The body's is its own.)
            let root = st.doc.document_element().and_then(|r| st.styles.get(r));
            let stop = root.map_or((false, false), |s| {
                (
                    s.overscroll_x.stops_chaining(),
                    s.overscroll_y.stops_chaining(),
                )
            });
            (st.frame_bridge.is_frame(), stop)
        };
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        let before = self.scroll;
        self.scroll_document_by(dx, dy);
        if passes && self.scroll == before {
            let dx = if stop.0 { 0.0 } else { dx };
            let dy = if stop.1 { 0.0 } else { dy };
            if dx != 0.0 || dy != 0.0 {
                self.emit(EngineEvent::WheelPassed { dx, dy });
            }
        }
    }

    /// Move the document viewport scroll by `(dx, dy)`, clamped to the
    /// scrollable size; emits `ScrollTo` (and the window `scroll` event).
    pub(crate) fn scroll_document_by(&mut self, mut dx: f32, mut dy: f32) {
        // `overflow: hidden|clip` on the viewport (the root's, else the
        // propagated body's) blocks user scrolling of that axis.
        if let Some((ox, oy)) = self.state().map(|s| s.borrow().viewport_overflow()) {
            let blocked = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Clip);
            if blocked(ox) {
                dx = 0.0;
            }
            if blocked(oy) {
                dy = 0.0;
            }
        }
        let max = self
            .state()
            .map_or(Size::ZERO, |s| s.borrow().layout.document_size);
        let x = (self.scroll.x + dx).clamp(0.0, (max.width - self.viewport.width).max(0.0));
        let y = (self.scroll.y + dy).clamp(0.0, (max.height - self.viewport.height).max(0.0));
        let p = Point::new(x, y);
        if self.move_document_scroll(p) {
            self.emit(EngineEvent::ScrollTo(p));
            self.snap_later(None);
        }
    }

    /// The scroll container keyboard scrolling targets: the focused
    /// element's nearest inclusive scroll-container ancestor, else the last
    /// pressed scroll container.
    fn scroll_key_target(&mut self) -> Option<NodeId> {
        let state = self.state()?;
        let mut st = state.borrow_mut();
        st.update_style();
        st.flush_layout();
        let around_focus = st.doc.focused().and_then(|focused| {
            event_path(&st.doc, focused)
                .filter(|&n| st.doc.node(n).is_element())
                .find(|&n| st.layout.scroll_overflow.contains_key(&n))
        });
        around_focus.or(st
            .scroll_focus
            .filter(|&n| st.doc.is_connected(n) && st.layout.scroll_overflow.contains_key(&n)))
    }

    /// Default scrolling for an unconsumed key: arrows/Page/Space scroll the
    /// focused scroll container (chaining outward, then the document);
    /// Home/End go to its start/end or, like the others, further out when it
    /// is there. Returns whether the key was handled.
    fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let m = key.modifiers;
        if m.alt || m.meta || m.ctrl {
            return false;
        }
        let scrolls = matches!(
            key.key,
            Key::Named(
                NamedKey::ArrowDown
                    | NamedKey::ArrowUp
                    | NamedKey::ArrowRight
                    | NamedKey::ArrowLeft
                    | NamedKey::PageDown
                    | NamedKey::PageUp
                    | NamedKey::Home
                    | NamedKey::End
            ) | Key::Character(' ')
        );
        if !scrolls {
            return false;
        }
        // Without a scroll container to target the document scrolls.
        let target = self.scroll_key_target();
        let Some(state) = self.state() else {
            return false;
        };
        let is_frame = state.borrow().frame_bridge.is_frame();
        let viewport = self.viewport.height;
        // What the key asks of a scroller of this height, or of the document.
        let step = |height: Option<f32>| {
            // Chromium's `ScrollableArea::PageStep`: 87.5 % of the scroller's
            // visible height, truncated to whole pixels.
            let page = (height.unwrap_or(viewport) * 0.875).floor();
            const ARROW: f32 = 40.0;
            const FAR: f32 = 1e9;
            match key.key {
                Key::Named(NamedKey::ArrowDown) => (0.0, ARROW),
                Key::Named(NamedKey::ArrowUp) => (0.0, -ARROW),
                Key::Named(NamedKey::ArrowRight) => (ARROW, 0.0),
                Key::Named(NamedKey::ArrowLeft) => (-ARROW, 0.0),
                Key::Named(NamedKey::PageDown) => (0.0, page),
                Key::Named(NamedKey::PageUp) => (0.0, -page),
                Key::Named(NamedKey::End) => (0.0, FAR),
                Key::Named(NamedKey::Home) => (0.0, -FAR),
                _ => (0.0, if m.shift { -page } else { page }),
            }
        };
        let (dx, dy) = match target {
            Some(target) => state.borrow_mut().scroll_chain_by(target, step),
            None => step(None),
        };
        if dx == 0.0 && dy == 0.0 {
            return true;
        }
        let before = self.scroll;
        self.scroll_document_by(dx, dy);
        // What the frame has no room for goes to the page around it, but for
        // Space.
        !is_frame || self.scroll != before || key.key == Key::Character(' ')
    }

    /// Forget pointer state (new document) and clear the status bubble.
    pub(crate) fn reset_pointer(&mut self) {
        let (link, cursor) = (self.pointer.link.take(), self.pointer.cursor);
        self.pointer = Pointer {
            link,
            cursor,
            ..Pointer::default()
        };
        self.set_link_hover(None, Cursor::Default);
    }

    fn mouse(
        &self,
        button: MouseButton,
        modifiers: Modifiers,
        related: Option<NodeId>,
    ) -> MouseDetail {
        MouseDetail {
            pos: self.pointer.pos,
            button,
            buttons: self.pointer.buttons,
            modifiers,
            related,
            click_count: 0,
            movement: Point::default(),
        }
    }

    /// Detail of `mousedown`/`mouseup`/`click`: carries the click count.
    fn press(&self, button: MouseButton, modifiers: Modifiers) -> MouseDetail {
        MouseDetail {
            click_count: self.pointer.count,
            ..self.mouse(button, modifiers, None)
        }
    }

    pub(crate) fn dispatch_mouse(
        &mut self,
        node: NodeId,
        event_type: &'static str,
        bubbles: bool,
        detail: MouseDetail,
    ) -> bool {
        self.dispatch(
            EventTarget::Node(node),
            DomEvent {
                event_type,
                bubbles,
                cancelable: bubbles,
                detail: EventDetail::Mouse(detail),
            },
        )
    }

    /// The page was laid out anew under a pointer that hovers over it: what
    /// covered it may be gone.
    pub(crate) fn hover_is_old(&self, st: &DocState) -> bool {
        let p = &self.pointer;
        p.inside && p.buttons == 0 && p.layout != st.layout_epoch
    }

    /// After a scroll or a layout: re-hit the still pointer and move `:hover`, the
    /// boundary events and the link/cursor state to what is now under it.
    /// Skipped while a button is held (a drag keeps its target).
    pub(crate) fn hover_again(&mut self) {
        if !self.pointer.inside || self.pointer.buttons != 0 {
            return;
        }
        // The pointer stays put on screen: its document position moves
        // with the document scroll.
        let (p, was) = (self.pointer.pos, self.pointer.pos_scroll);
        self.pointer.pos = Point::new(p.x + self.scroll.x - was.x, p.y + self.scroll.y - was.y);
        self.pointer.pos_scroll = self.scroll;
        let Some(hit) = self.hit(self.pointer.pos) else {
            return;
        };
        self.update_hover(hit.element, Modifiers::default());
        self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
    }

    /// Mouse input while an element of this document or of a frame has the
    /// pointer: it goes there, wherever the pointer was.
    fn locked_input(&mut self, event: &InputEvent) -> bool {
        if !matches!(
            event,
            InputEvent::MouseMove { .. }
                | InputEvent::LockedMove { .. }
                | InputEvent::MouseDown { .. }
                | InputEvent::MouseUp { .. }
                | InputEvent::MouseLeave
        ) {
            return false;
        }
        if let Some(frame) = self.pointer.lock_frame {
            if self.has_child_engine(frame) {
                self.send_to_frame(frame, EngineCommand::Input(event.clone()));
                return true;
            }
            // (Its document is gone, and the pointer with it.)
            self.pointer.lock_frame = None;
            self.emit(EngineEvent::PointerLock(None));
        }
        let Some(target) = self.state().and_then(|s| s.borrow().pointer_lock) else {
            return false;
        };
        let none = Modifiers::default();
        match *event {
            InputEvent::LockedMove { dx, dy } => {
                let detail = MouseDetail {
                    movement: Point::new(dx, dy),
                    ..self.mouse(MouseButton::Left, none, None)
                };
                self.dispatch_mouse(target, "mousemove", true, detail);
            }
            InputEvent::MouseDown {
                button, modifiers, ..
            } => {
                self.pointer.buttons |= button_bit(button);
                self.pointer.count = 1;
                self.pointer.down = Some((target, button));
                let detail = self.press(button, modifiers);
                self.with_activation(|engine| {
                    engine.dispatch_mouse(target, "mousedown", true, detail);
                });
            }
            InputEvent::MouseUp {
                button, modifiers, ..
            } => {
                self.pointer.buttons &= !button_bit(button);
                let detail = self.press(button, modifiers);
                self.dispatch_mouse(target, "mouseup", true, detail);
                if self.pointer.down.take() == Some((target, button)) {
                    let event = match button {
                        MouseButton::Left => "click",
                        _ => "auxclick",
                    };
                    self.with_activation(|engine| {
                        engine.dispatch_mouse(target, event, true, detail);
                    });
                }
            }
            _ => {}
        }
        true
    }

    /// The shell's answer about the pointer, for the document that asked.
    pub(crate) fn pointer_lock(&mut self, locked: bool) {
        if let Some(frame) = self.pointer.lock_frame {
            if !locked {
                self.pointer.lock_frame = None;
            }
            self.send_to_frame(frame, EngineCommand::PointerLock(locked));
            return;
        }
        if let Some(state) = self.state() {
            let mut st = state.borrow_mut();
            let asked = st.pointer_lock_asked.take();
            st.pointer_lock = if locked {
                asked.or(st.pointer_lock)
            } else {
                None
            };
        }
        if let Content::Page(page) = &self.content
            && let Some(script) = &page.script
        {
            script.borrow_mut().pointer_lock(locked);
        }
    }

    /// The page has the whole screen, or no longer.
    pub(crate) fn fullscreen_told(&mut self, on: bool) {
        let frame = self.pointer.full_frame;
        let own = self.state().and_then(|state| {
            let mut st = state.borrow_mut();
            let own = st.full.as_ref().map(|f| f.node);
            if let Some(frame) = frame {
                let on = on && own == Some(frame);
                if st
                    .doc
                    .element_state(frame)
                    .contains(ElementState::FULLSCREEN)
                    != on
                {
                    st.doc
                        .set_top_layer(frame, ElementState::FULLSCREEN, on, None);
                }
            }
            if !on {
                st.leave_screen();
            }
            own
        });
        // (The later one of the page and its frame has it.)
        let shown = frame.filter(|_| own == frame);
        self.with_script(|ctx| ctx.fullscreen(on, shown.filter(|_| on)));
        if let Some(frame) = frame {
            let on = on && shown.is_some();
            if !on {
                self.pointer.full_frame = None;
            }
            self.send_to_frame(frame, EngineCommand::Fullscreen(on));
        }
    }

    /// News of the window with a video, for the document it is of.
    pub(crate) fn picture_in_picture(&mut self, news: PictureInPictureNews) {
        let ends = matches!(
            news,
            PictureInPictureNews::Closed { .. } | PictureInPictureNews::Refused
        );
        let own = self.state().is_some_and(|s| s.borrow().picture.is_some());
        if let Some(frame) = self.pointer.picture_frame {
            // (The later one of the page and its frame has the window.)
            let news = if own {
                PictureInPictureNews::Closed { pause: false }
            } else {
                news
            };
            if ends || own {
                self.pointer.picture_frame = None;
            }
            self.send_to_frame(frame, EngineCommand::PictureInPicture(news));
            if !own {
                return;
            }
        }
        if let Some(state) = self.state() {
            let mut st = state.borrow_mut();
            if ends {
                st.picture = None;
            } else if let Some(picture) = &st.picture {
                picture.shown();
            }
        }
        if news == PictureInPictureNews::TogglePlay {
            // (A click on its button is one on the page.)
            self.with_activation(|engine| {
                engine.with_script(|ctx| ctx.picture_in_picture(news));
            });
        } else {
            self.with_script(|ctx| ctx.picture_in_picture(news));
        }
    }

    fn mouse_move(&mut self, pos: Point) {
        // (Both relative to the viewport.)
        let (old, at) = (self.pointer.pos, self.pointer.pos_scroll);
        let movement = if self.pointer.inside {
            Point::new(
                (pos.x - self.scroll.x) - (old.x - at.x),
                (pos.y - self.scroll.y) - (old.y - at.y),
            )
        } else {
            Point::default()
        };
        self.pointer.pos = pos;
        self.pointer.inside = true;
        self.pointer.pos_scroll = self.scroll;
        if self.pointer.buttons & button_bit(MouseButton::Left) != 0 {
            if self.split_mouse_move(pos) || self.media_mouse_move(pos) || self.drag_mouse_move(pos)
            {
                return;
            }
            self.control_mouse_move(pos);
            self.selection_mouse_move(pos);
        }
        let Some(hit) = self.hit(pos) else {
            return;
        };
        self.update_hover(hit.element, Modifiers::default());
        if let Some(element) = hit.element {
            let detail = MouseDetail {
                movement,
                ..self.mouse(MouseButton::Left, Modifiers::default(), None)
            };
            self.dispatch_mouse(element, "mousemove", true, detail);
        }
        self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
    }

    /// Move `:hover` and fire `mouseout`/`mouseleave`/`mouseover`/
    /// `mouseenter` for the change.
    fn update_hover(&mut self, new: Option<NodeId>, modifiers: Modifiers) {
        let old = self.pointer.over;
        if let Some(state) = self.state() {
            self.pointer.layout = state.borrow().layout_epoch;
        }
        if old == new {
            return;
        }
        self.pointer.over = new;
        let Some(state) = self.state() else { return };
        let (old_chain, new_chain) = {
            let mut st = state.borrow_mut();
            st.doc.set_hover(new);
            // The datalist indicator shows while its field is hovered.
            for n in [old, new].into_iter().flatten() {
                if st.doc.is_connected(n) && crate::autofill::has_list(&st.doc, n) {
                    st.invalidate_control(n);
                }
            }
            let old = old.filter(|&o| st.doc.is_connected(o));
            (element_chain(&st.doc, old), element_chain(&st.doc, new))
        };
        let detail = |engine: &Engine, related| engine.mouse(MouseButton::Left, modifiers, related);
        if let Some(&o) = old_chain.first() {
            self.dispatch_mouse(o, "mouseout", true, detail(self, new));
            for &n in old_chain.iter().filter(|n| !new_chain.contains(n)) {
                self.dispatch_mouse(n, "mouseleave", false, detail(self, new));
            }
        }
        if let Some(&n) = new_chain.first() {
            self.dispatch_mouse(n, "mouseover", true, detail(self, old));
            for &e in new_chain.iter().rev().filter(|e| !old_chain.contains(e)) {
                self.dispatch_mouse(e, "mouseenter", false, detail(self, old));
            }
        }
    }

    fn mouse_down(&mut self, pos: Point, button: MouseButton, modifiers: Modifiers) {
        self.pointer.pos = pos;
        self.pointer.inside = true;
        self.pointer.pos_scroll = self.scroll;
        let Some(hit) = self.hit(pos) else {
            return;
        };
        self.update_hover(hit.element, modifiers);
        self.pointer.buttons |= button_bit(button);
        let Some(element) = hit.element else {
            self.pointer.down = None;
            self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
            return;
        };
        if button == MouseButton::Left && self.media_mouse_down(element, pos) {
            self.pointer.down = None;
            return;
        }
        let now = Instant::now();
        self.pointer.count = match self.pointer.last_press {
            Some((node, b, at))
                if node == element && b == button && now.duration_since(at) <= DOUBLE_CLICK =>
            {
                self.pointer.count + 1
            }
            _ => 1,
        };
        self.pointer.last_press = Some((element, button, now));
        self.pointer.down = Some((element, button));
        if let Some(state) = self.state() {
            state.borrow_mut().note_scroll_focus(element);
        }
        let detail = self.press(button, modifiers);
        // Disabled form controls get pointer events but no mouse events
        // (Chrome): no mousedown/mouseup/click on them or inside them.
        let prevented = if self.click_blocked(element) {
            self.dispatch_mouse(element, "pointerdown", true, detail);
            false
        } else {
            self.dispatch_mouse(element, "mousedown", true, detail)
        };
        if let Some(state) = self.state()
            && button == MouseButton::Left
        {
            let mut st = state.borrow_mut();
            st.doc.set_active(Some(element));
            st.doc.pointer_focus = true;
        }
        if !prevented && button == MouseButton::Left {
            let focus = self.state().and_then(|s| {
                let st = s.borrow();
                event_path(&st.doc, element).find(|&n| {
                    st.doc
                        .element(n)
                        .is_some_and(|e| is_focusable(e) || is_dialog(e))
                })
            });
            if self.base_picker_press(element) {
                return;
            }
            self.move_focus(focus, false);
            if let Some(state) = self.state()
                && focus.is_none()
            {
                state.borrow_mut().doc.focus_start = Some(element);
            }
            if self.split_mouse_down(element, pos) {
                return;
            }
            self.control_mouse_down(element, pos, modifiers);
            let draggable = self.drag_mouse_down(element, pos);
            self.selection_mouse_down(element, pos, modifiers, draggable);
        }
        if !prevented && button == MouseButton::Right {
            self.selection_right_press(pos);
        }
        self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
    }

    fn mouse_up(&mut self, pos: Point, button: MouseButton, modifiers: Modifiers) {
        self.pointer.pos = pos;
        self.pointer.pos_scroll = self.scroll;
        self.pointer.buttons &= !button_bit(button);
        if button == MouseButton::Left {
            self.pointer.split = None;
        }
        if button == MouseButton::Left && self.drag_mouse_up() {
            // A drag's release: no mouse events, no click (Chrome).
            self.pointer.down = None;
            if let Some(state) = self.state() {
                state.borrow_mut().doc.set_active(None);
            }
            self.control_mouse_up();
            self.selection_mouse_up();
            if let Some(hit) = self.hit(pos) {
                self.update_hover(hit.element, modifiers);
                self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
            }
            return;
        }
        let Some(hit) = self.hit(pos) else {
            return;
        };
        self.update_hover(hit.element, modifiers);
        if button == MouseButton::Left && self.media_mouse_up(hit.element, pos) {
            return;
        }
        let state = self.state();
        if let Some(element) = hit.element {
            let detail = self.press(button, modifiers);
            let event = if self.click_blocked(element) {
                "pointerup"
            } else {
                "mouseup"
            };
            self.dispatch_mouse(element, event, true, detail);
        }
        if let Some(state) = &state
            && button == MouseButton::Left
        {
            state.borrow_mut().doc.set_active(None);
        }
        if button == MouseButton::Left {
            self.control_mouse_up();
            self.selection_mouse_up();
        }
        let down = self.pointer.down.take();
        if let (Some((pressed, pressed_button)), Some(released), Some(state)) =
            (down, hit.element, &state)
            && pressed_button == button
        {
            // The click target: nearest common inclusive ancestor.
            let target = {
                let st = state.borrow();
                let chain = element_chain(&st.doc, Some(pressed));
                event_path(&st.doc, released).find(|n| chain.contains(n))
            };
            if let Some(target) = target {
                self.click(target, button, modifiers, pos);
            }
        }
        self.set_link_hover(hit.link.map(|l| l.url), hit.cursor);
    }

    /// `click` (+ `dblclick`) / `auxclick` / `contextmenu` and their
    /// default actions (activation behaviour, links).
    fn click(&mut self, target: NodeId, button: MouseButton, modifiers: Modifiers, pos: Point) {
        let detail = self.press(button, modifiers);
        self.with_activation(|engine| match button {
            MouseButton::Left | MouseButton::Middle
                if engine.pdf_click(target, button, modifiers, pos) => {}
            MouseButton::Left => {
                engine.autofill_click(target);
                if !engine.activation_click(target, detail, Some(pos), false) {
                    engine.box_click(target);
                    engine.base_picker_click(target);
                }
                if detail.click_count == 2 && !engine.click_blocked(target) {
                    engine.dispatch_mouse(target, "dblclick", true, detail);
                }
            }
            MouseButton::Middle => {
                if !engine.dispatch_mouse(target, "auxclick", true, detail) {
                    engine.activate_link(target, button, modifiers);
                }
            }
            MouseButton::Right => {
                if !engine.dispatch_mouse(target, "contextmenu", true, detail) {
                    engine.request_context_menu(target);
                }
            }
            MouseButton::Back | MouseButton::Forward => {
                engine.dispatch_mouse(target, "auxclick", true, detail);
            }
        });
    }

    /// Tell the shell what a right click on `target` was over.
    fn request_context_menu(&mut self, target: NodeId) {
        let Some(state) = self.state() else { return };
        let request = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let misspelled = st.misspelled_at(self.pointer.pos);
            let doc = &st.doc;
            let image = doc
                .element(target)
                .filter(|e| e.is("img"))
                .and_then(|e| e.attr("src"))
                .and_then(|src| doc.resolve_url(src));
            let control = std::iter::once(target)
                .chain(doc.ancestors(target))
                .find(|&n| crate::forms::is_text_control(doc, n));
            let rich = st
                .editing_host()
                .is_some_and(|host| target == host || doc.ancestors(target).any(|a| a == host));
            let editable = rich || control.is_some_and(|c| st.is_editable_text(c));
            let selection = match control {
                Some(c) if doc.focused() == Some(c) => {
                    let (value, sel) = st.text_state(c);
                    let (a, b) = (sel.start as usize, sel.end as usize);
                    value.get(a.min(b)..a.max(b)).map(str::to_owned)
                }
                _ => Some(st.selection_text()),
            }
            .filter(|s| !s.is_empty());
            let link = enclosing_link(doc, target);
            let initiator = match &link {
                Some(link) => link.initiator(st.client()),
                None => st.client().initiator,
            };
            ContextMenuRequest {
                link: link.map(|l| l.url).or_else(|| {
                    let pdf = st.pdf.as_deref()?;
                    pdf.hover(target, self.pointer.pos)?.0
                }),
                image,
                selection,
                editable,
                misspelled,
                initiator,
                sandbox: doc
                    .security
                    .as_ref()
                    .map_or(Sandbox::NONE, |s| s.sandbox.of_opened()),
            }
        };
        self.emit(EngineEvent::ContextMenu(Box::new(request)));
    }

    /// Clicks inside disabled form controls (and options) are not
    /// dispatched.
    fn click_blocked(&self, target: NodeId) -> bool {
        self.state().is_some_and(|s| {
            let st = s.borrow();
            event_path(&st.doc, target).any(|n| {
                (st.doc.element(n).is_some_and(|e| e.is("option"))
                    && crate::forms::is_disabled(&st.doc, n))
                    || matches!(
                        crate::forms::kind(&st.doc, n),
                        Some(
                            crate::forms::Kind::Input(_)
                                | crate::forms::Kind::Button
                                | crate::forms::Kind::Select
                                | crate::forms::Kind::Textarea
                        )
                    ) && crate::forms::is_disabled(&st.doc, n)
            })
        })
    }

    /// Follow the link enclosing `node`: `OpenUrl`, or run a `javascript:` URL.
    pub(crate) fn activate_link(
        &mut self,
        node: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        let link = self
            .state()
            .and_then(|s| enclosing_link(&s.borrow().doc, node));
        let Some(link) = link else { return };
        // `<a download>`: same-origin, `blob:` and `data:` targets are saved
        // (cross-origin ones navigate, as in Chrome).
        if button == MouseButton::Left
            && let Some(filename) = self.state().and_then(|s| {
                let st = s.borrow();
                let el = event_path(&st.doc, node)
                    .find_map(|n| st.doc.element(n).filter(|e| e.is("a") || e.is("area")))?;
                let name = el.attr("download")?;
                let same_origin = matches!(link.url.scheme(), "blob" | "data")
                    || link.url.origin() == st.doc.origin();
                same_origin.then(|| {
                    let name = name.trim();
                    if name.is_empty() {
                        crate::downloads::sanitize(&crate::downloads::url_filename(&link.url))
                    } else {
                        crate::downloads::sanitize(name)
                    }
                })
            })
        {
            let Some(state) = self.state() else { return };
            let (client, sandbox) = {
                let st = state.borrow();
                (st.client(), st.doc.sandbox())
            };
            if self.download_allowed(sandbox) {
                let nav = NavigateEvent {
                    source: link.element,
                    download: Some(&filename),
                    user_initiated: true,
                    ..NavigateEvent::new(NavigationType::Push, &link.url, false)
                };
                if self.navigate_event(&nav) == NavigateResult::Stop {
                    return;
                }
                self.emit(EngineEvent::Download(DownloadRequest {
                    url: link.url,
                    filename,
                    mime: None,
                    body: None,
                    stream: None,
                    client: Some(Box::new(client)),
                    gesture: true,
                }));
            }
            return;
        }
        if link.url.scheme() == "javascript" {
            if button == MouseButton::Left {
                self.run_own_script_url(&link.url);
            }
            return;
        }
        let Some(state) = self.state() else { return };
        let Some(disposition) = disposition(button, modifiers) else {
            let target = state.borrow().target_of(link.target.as_deref());
            let here = state.borrow().targets_itself(&target);
            if here && self.follow_fragment(&link.url, link.element) {
                return;
            }
            let initiator = link.initiator(state.borrow().client());
            let noopener = opens_alone(link.rel.as_deref(), &target);
            self.with_activation(|_| {
                state.borrow_mut().open(Opening {
                    url: link.url,
                    post: None,
                    target,
                    noopener,
                    initiator,
                })
            });
            return;
        };
        let initiator = link.initiator(state.borrow().client());
        self.emit(EngineEvent::OpenUrl {
            url: link.url,
            disposition,
            post: None,
            initiator,
        });
    }

    /// Emit `LinkHovered` / `CursorChanged` for whatever changed.
    pub(crate) fn set_link_hover(&mut self, link: Option<Url>, cursor: Cursor) {
        if self.pointer.link != link {
            self.pointer.link = link.clone();
            self.emit(EngineEvent::LinkHovered(link));
        }
        if self.pointer.cursor != cursor {
            self.pointer.cursor = cursor;
            self.emit(EngineEvent::CursorChanged(cursor));
        }
    }

    fn split_mouse_down(&mut self, element: NodeId, pos: Point) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let border = split_at(&state.borrow(), element, pos);
        self.pointer.split = border.map(|border| (border, pos));
        self.pointer.split.is_some()
    }

    /// Drag the border of a frameset.
    fn split_mouse_move(&mut self, pos: Point) -> bool {
        let Some((border, from)) = self.pointer.split else {
            return false;
        };
        self.pointer.split = Some((border, pos));
        let Some(state) = self.state() else {
            return true;
        };
        let mut st = state.borrow_mut();
        let mut dragged: Dragged = st
            .doc
            .frames_dragged(border.frameset)
            .cloned()
            .unwrap_or_default();
        let (list, by) = if border.column {
            (&mut dragged.columns, pos.x - from.x)
        } else {
            (&mut dragged.rows, pos.y - from.y)
        };
        if list.len() <= border.index {
            list.resize(border.index + 1, 0.0);
        }
        list[border.index] += by.round();
        st.doc.drag_frames(border.frameset, Some(dragged));
        st.invalidate_layout();
        true
    }

    /// Hit test with up-to-date style and layout; `None` without a page.
    pub(crate) fn hit(&mut self, pos: Point) -> Option<Hit> {
        let state = self.state()?;
        let mut st = state.borrow_mut();
        st.update_style();
        st.flush_layout();
        let Some(node) = st.hit_node(pos, self.scroll) else {
            return Some(Hit {
                element: None,
                link: None,
                cursor: Cursor::Default,
            });
        };
        let doc = &st.doc;
        let element = event_path(doc, node).find(|&n| doc.node(n).is_element());
        let link = enclosing_link(doc, node);
        let style_cursor = st
            .styles
            .style_for(doc, node)
            .map_or(Cursor::Auto, |s| s.cursor);
        // The PDF viewer's pages are images: it knows what is where.
        if let Some((url, cursor)) = element.and_then(|e| st.pdf.as_deref()?.hover(e, pos)) {
            return Some(Hit {
                element,
                link: url.map(|url| Link {
                    url,
                    element: None,
                    target: None,
                    rel: None,
                    referrer: None,
                }),
                cursor,
            });
        }
        let text_control = element.is_some_and(|e| crate::forms::is_text_control(doc, e));
        let border = element.and_then(|e| split_at(&st, e, pos));
        let cursor = match style_cursor {
            Cursor::Auto if let Some(border) = border => match border.column {
                true => Cursor::ColResize,
                false => Cursor::RowResize,
            },
            Cursor::Auto if link.is_some() => Cursor::Pointer,
            Cursor::Auto if doc.node(node).is_text() || text_control => Cursor::Text,
            Cursor::Auto => Cursor::Default,
            explicit => explicit,
        };
        Some(Hit {
            element,
            link,
            cursor,
        })
    }

    // --- keyboard and focus ------------------------------------------------------

    /// Key events go to the focused element, else `<body>`, else the root.
    pub(crate) fn key_target(&self) -> Option<EventTarget> {
        let state = self.state()?;
        let st = state.borrow();
        let doc = &st.doc;
        let node = doc
            .focused()
            .or_else(|| doc.body())
            .or_else(|| doc.document_element())
            .unwrap_or(NodeId::ROOT);
        Some(EventTarget::Node(node))
    }

    /// Alt with the `accesskey` of an element: click it, or focus a field.
    fn access_key(&mut self, key: KeyEvent) -> bool {
        let Key::Character(typed) = key.key else {
            return false;
        };
        let m = key.modifiers;
        if !m.alt || m.ctrl || m.meta {
            return false;
        }
        let Some(state) = self.state() else {
            return false;
        };
        let found = {
            let st = state.borrow();
            let matches = |n: &NodeId| {
                st.doc
                    .element(*n)
                    .and_then(|e| e.attr("accesskey"))
                    .is_some_and(|k| {
                        let mut keys = k.trim().chars();
                        keys.next()
                            .is_some_and(|c| c.to_lowercase().eq(typed.to_lowercase()))
                            && keys.next().is_none()
                    })
            };
            let target = (st.doc.shadow_including_descendants(NodeId::ROOT)).find(matches);
            target.map(|n| {
                let field = crate::forms::is_text_control(&st.doc, n)
                    || st.doc.element(n).is_some_and(|e| e.is("select"));
                let focus = st.doc.element(n).is_some_and(is_focusable)
                    && focus_rendered(&st.doc, &st.styles, n);
                (n, field, focus)
            })
        };
        let Some((target, field, focus)) = found else {
            return false;
        };
        if focus {
            self.move_focus(Some(target), true);
        }
        if !field {
            self.synthetic_click(target, Modifiers::default());
        }
        true
    }

    fn key_down(&mut self, key: KeyEvent) {
        self.text_suppressed = false;
        if self.pointer.drag.is_some() && key.key == Key::Named(NamedKey::Escape) {
            self.drag_cancel();
            return;
        }
        if let Some((element, part)) = self.media_part() {
            self.media_part_key(element, part, key);
            return;
        }
        let Some(target) = self.key_target() else {
            self.emit(EngineEvent::KeyUnhandled(key));
            return;
        };
        let consumed = self.with_activation(|engine| {
            if engine.dispatch(target, key_event("keydown", key)) {
                // A canceled keydown suppresses the character it produces
                // (named keys produce none, or control characters).
                engine.text_suppressed = matches!(key.key, Key::Character(_));
                return true;
            }
            // A key the IME took has no default action (Chrome's keyCode
            // 229 keydown).
            if key.key == Key::Named(NamedKey::Process) {
                return true;
            }
            if let Some(consumed) = engine.pdf_key(key) {
                return consumed;
            }
            if let Some(consumed) = engine.control_key(key) {
                return consumed;
            }
            if let Some(consumed) = engine.media_key(key).or_else(|| engine.summary_key(key)) {
                return consumed;
            }
            if let Some(consumed) = engine.rich_key(key) {
                return consumed;
            }
            // Shift+Arrow/Home/End extend a page selection (editable content
            // took them above).
            if engine.extend_selection_key(key) {
                return true;
            }
            // Page text selection shortcuts (editable content took them
            // above).
            if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                match key.key {
                    Key::Character('c' | 'C') if engine.copy_page_selection() => return true,
                    Key::Character('a' | 'A') if !key.modifiers.shift => {
                        engine.select_all_page();
                        return true;
                    }
                    _ => {}
                }
            }
            let plain = !(key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta);
            match key.key {
                Key::Named(NamedKey::Tab) if plain => {
                    return engine.focus_step(!key.modifiers.shift);
                }
                // (A link acts on `keydown`: no `keypress`.)
                Key::Named(NamedKey::Enter)
                    if engine.enter_activation(key.modifiers)
                        || engine.dispatch(target, key_event("keypress", key)) =>
                {
                    return true;
                }
                _ => {}
            }
            if plain && engine.scroll_key(key) {
                return true;
            }
            if engine.access_key(key) {
                return true;
            }
            // Editable content swallows other keys, but not browser
            // shortcuts: they go back to the shell as unhandled.
            let shortcut = browser_chord(key)
                || (key.modifiers.ctrl
                    && !key.modifiers.alt
                    && matches!(key.key, Key::Character(_)));
            !shortcut
                && engine.state().is_some_and(|s| {
                    let st = s.borrow();
                    st.doc
                        .focused()
                        .and_then(|f| st.doc.element(f))
                        .is_some_and(is_editable)
                })
        });
        if !consumed {
            self.emit(EngineEvent::KeyUnhandled(key));
        }
    }
}

/// A key no editor uses but the browser binds (Chrome's editing command
/// table has no entry for it on Windows): Alt chords (Alt+Left = Back,
/// Alt+D) except Alt+Backspace, function keys, Ctrl+Shift+Delete (clear
/// browsing data), Ctrl+Shift+A (search tabs), Ctrl+PageUp/PageDown with or without Shift (tab
/// switching and moving). Text controls and editing hosts leave these
/// unhandled so the shell can run its shortcut.
pub(crate) fn browser_chord(key: KeyEvent) -> bool {
    let m = key.modifiers;
    match key.key {
        Key::Named(NamedKey::F(_)) => true,
        Key::Named(NamedKey::Backspace) => false,
        Key::Named(NamedKey::Delete) => m.ctrl && m.shift && !m.alt,
        Key::Named(NamedKey::PageUp | NamedKey::PageDown) if m.ctrl => true,
        Key::Character('a' | 'A') if m.ctrl => m.shift && !m.alt,
        _ => m.alt && !m.ctrl,
    }
}

impl Engine {
    /// Enter on a focused link: synthetic `click` + link activation.
    /// Returns whether Enter was consumed.
    fn enter_activation(&mut self, modifiers: Modifiers) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let focused = {
            let st = state.borrow();
            let Some(focused) = st.doc.focused() else {
                return false;
            };
            let Some(el) = st.doc.element(focused) else {
                return false;
            };
            if el.link_href().is_none() {
                return false;
            }
            focused
        };
        self.synthetic_click(focused, modifiers);
        true
    }

    /// HTML "focus fixup": a focused element that was removed, hidden
    /// (`display: none` on it or an ancestor, not `visibility: visible`) or
    /// disabled loses focus, with `blur`/`focusout` (Chrome) — a popup's
    /// button closing the popup must not keep focus inside it.
    pub(crate) fn focus_fixup(&mut self) {
        self.sync_focus_frame();
        let Some(state) = self.state() else { return };
        let lost = {
            let st = state.borrow();
            let Some(f) = st.doc.focused() else { return };
            !self.may_keep_focus(&st, f)
        };
        if lost {
            // The `toggle` of what was closed is a task and comes before the
            // rendering update, where focus goes away.
            loop {
                let toggle = {
                    let mut st = state.borrow_mut();
                    let tasks = &mut st.tasks;
                    let at = tasks
                        .iter()
                        .position(|t| matches!(t, Task::Event(_, e) if e.event_type == "toggle"));
                    at.and_then(|i| tasks.remove(i))
                };
                let Some(Task::Event(target, event)) = toggle else {
                    break;
                };
                self.dispatch(target, event);
            }
            let still = {
                let st = state.borrow();
                st.doc
                    .focused()
                    .is_some_and(|f| !self.may_keep_focus(&st, f))
            };
            if still {
                self.move_focus(None, false);
            }
        }
    }

    /// Whether the focused element `f` can stay that.
    fn may_keep_focus(&self, st: &DocState, f: NodeId) -> bool {
        if self.focus_frame == Some(f) {
            return frame_takes_focus(&st.doc, &st.styles, f);
        }
        st.doc.is_connected(f) && focus_rendered(&st.doc, &st.styles, f)
    }

    /// Move focus with `blur`/`focusout` → `focus`/`focusin`; keyboard focus
    /// also sets `:focus-visible`. A focused frame's element gets no events
    /// (the windows do, see [`Self::enter_frame`]).
    pub(crate) fn move_focus(&mut self, new: Option<NodeId>, keyboard: bool) {
        let Some(state) = self.state() else { return };
        let old = state.borrow().doc.focused();
        let is_frame = |n: NodeId| state.borrow().doc.element(n).is_some_and(|e| e.is_frame());
        if old == new {
            if let Some(n) = new
                && keyboard
            {
                state
                    .borrow_mut()
                    .doc
                    .set_element_state(n, ElementState::FOCUS_VISIBLE, true);
            }
            return;
        }
        if let Some(o) = old {
            self.date_blur(o);
        }
        // An IME composition ends with the text kept, then `change` (user
        // edits since focus) comes before `blur`.
        self.finish_composition();
        let owed = state.borrow_mut().end_session();
        if let Some(changed) = owed {
            self.dispatch(
                EventTarget::Node(changed),
                DomEvent::simple("change", true, false),
            );
        }
        let focus = |event_type, bubbles, related| DomEvent {
            event_type,
            bubbles,
            cancelable: false,
            detail: EventDetail::Focus { related },
        };
        if let Some(o) = old {
            // Nothing has focus while these run, and a handler that focuses
            // something else wins (Chrome).
            state.borrow_mut().doc.set_focus(None);
            self.leave_frame();
            if !is_frame(o) {
                self.dispatch(EventTarget::Node(o), focus("blur", false, new));
                self.dispatch(EventTarget::Node(o), focus("focusout", true, new));
            }
            if state.borrow().doc.focused().is_some() {
                self.reconcile_focus_events();
                return;
            }
        }
        {
            let mut st = state.borrow_mut();
            // A blur handler may have removed the new target.
            let new = new.filter(|&n| st.doc.is_connected(n));
            st.doc.set_focus(new);
            if keyboard {
                st.doc.pointer_focus = false;
            }
            if let Some(n) = new
                && keyboard
            {
                st.doc
                    .set_element_state(n, ElementState::FOCUS_VISIBLE, true);
            }
            // Begin the new control's session, close a stale popup.
            let _ = st.reconcile_focus();
        }
        if let Some(n) = new.filter(|&n| !is_frame(n)) {
            self.dispatch(EventTarget::Node(n), focus("focus", false, old));
            self.dispatch(EventTarget::Node(n), focus("focusin", true, old));
        }
    }
}

pub(crate) fn key_event(event_type: &'static str, key: KeyEvent) -> DomEvent {
    DomEvent {
        event_type,
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Key(key),
    }
}

/// Whether the focused element `f` is still rendered and focusable: it
/// and its flat-tree ancestors have computed styles, none is
/// `display: none`, `f` is visible and not a disabled form control.
pub(crate) fn focus_rendered(doc: &Document, styles: &StyleMap, f: NodeId) -> bool {
    let Some(style) = styles.get(f) else {
        return false;
    };
    if crate::focus::behind_modal(doc, f) {
        return false;
    }
    let shown = style.is_displayed() && style.display != Display::Contents;
    if style.inert || style.visibility != Visibility::Visible {
        return false;
    }
    if !shown {
        // An area is where its image is.
        return doc.element(f).is_some_and(|e| e.is("area")) && area_shown(doc, styles, f);
    }
    if crate::forms::kind(doc, f).is_some() && crate::forms::is_disabled(doc, f) {
        return false;
    }
    displayed_around(doc, styles, f)
}

/// Whether all flat-tree ancestors of `f` are displayed.
fn displayed_around(doc: &Document, styles: &StyleMap, f: NodeId) -> bool {
    let mut n = doc.flat_parent(f);
    while let Some(a) = n {
        if doc.element(a).is_some() {
            match styles.get(a) {
                Some(s) if s.display != Display::None => {}
                _ => return false,
            }
        }
        n = doc.flat_parent(a);
    }
    true
}

/// Whether the frame of `element` can have the focus because something in it
/// does. As in Chromium it may be invisible, but not without a box.
pub(crate) fn frame_takes_focus(doc: &Document, styles: &StyleMap, element: NodeId) -> bool {
    doc.is_connected(element)
        && !crate::focus::behind_modal(doc, element)
        && styles
            .get(element)
            .is_some_and(|s| s.display != Display::None && !s.inert)
        && displayed_around(doc, styles, element)
}

/// Whether a rendered image uses the `<map>` of `area`.
fn area_shown(doc: &Document, styles: &StyleMap, area: NodeId) -> bool {
    let map = doc
        .ancestors(area)
        .find_map(|n| doc.element(n).filter(|e| e.is("map")))
        .and_then(|m| m.attr("name").or(m.attr("id")));
    map.is_some_and(|map| {
        doc.elements_by_tag("img").any(|i| {
            doc.element(i)
                .and_then(|e| e.attr("usemap"))
                .and_then(|u| u.trim().strip_prefix('#'))
                == Some(map)
                && focus_rendered(doc, styles, i)
        })
    })
}

/// What `node.focus()` focuses: `node` when it is of a focusable `kind` and
/// rendered; for a shadow host that delegates focus, the first such element
/// of its shadow tree (`autofocus` first; nothing when focus is already in
/// there).
pub(crate) fn focus_target(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    kind: bool,
) -> Option<NodeId> {
    let root = doc
        .shadow_root(node)
        .filter(|&r| doc.shadow_root_data(r).is_some_and(|s| s.delegates_focus));
    let Some(root) = root else {
        return (kind && focus_rendered(doc, styles, node)).then_some(node);
    };
    if doc
        .focused()
        .is_some_and(|f| event_path(doc, f).any(|n| n == node))
    {
        return None;
    }
    let mut first = None;
    for n in doc.descendants(root) {
        let Some(el) = doc.element(n) else { continue };
        let auto = el.has_attr("autofocus");
        if (auto || first.is_none()) && is_focusable(el) && focus_rendered(doc, styles, n) {
            if auto {
                return Some(n);
            }
            first = Some(n);
        }
    }
    first
}

/// `node` and its ancestors along the event path (DOM "get the parent"):
/// a slotted node's assigned slot, a shadow root's host, else the parent.
/// What hit testing, activation and `:hover`/`:active` chains follow, so
/// links and controls in shadow trees work around slotted content.
pub(crate) fn event_path(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(Some(node), move |&n| {
        doc.assigned_slot(n).or_else(|| doc.node(n).parent())
    })
}

/// `node`'s inclusive ancestor elements along the event path, nearest first.
fn element_chain(doc: &Document, node: Option<NodeId>) -> Vec<NodeId> {
    let Some(node) = node else { return Vec::new() };
    event_path(doc, node)
        .filter(|&n| doc.node(n).is_element())
        .collect()
}

/// Focusable per PLAN.md §8.2: `a[href]`, `area[href]`, enabled form
/// controls, `[tabindex]`, editing hosts.
/// A `<dialog>`: Chrome focuses it for a press on its own area or its
/// backdrop, open or shown another way (not a sequential focus stop).
fn is_dialog(el: &ElementData) -> bool {
    el.namespace == Namespace::Html && el.name == "dialog"
}

/// A `tabindex` value (HTML's rules for parsing integers: `1a` is 1).
pub(crate) fn tab_index(text: &str) -> Option<i32> {
    let t = text.trim_start();
    let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
    let len = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    t[..t.len() - digits.len() + len].parse().ok()
}

pub(crate) fn is_focusable(el: &ElementData) -> bool {
    // `DISABLED` covers controls inside `<fieldset disabled>` too.
    let disabled = el.has_attr("disabled") || el.state.contains(ElementState::DISABLED);
    let control = el.namespace == Namespace::Html
        && matches!(el.name.as_str(), "button" | "select" | "textarea" | "input");
    if control && disabled {
        return false;
    }
    if el.attr("tabindex").is_some_and(|t| tab_index(t).is_some()) {
        return true;
    }
    if el.namespace != Namespace::Html {
        return el.link_href().is_some();
    }
    match el.name.as_str() {
        "a" | "area" => el.has_attr("href"),
        // A `<details>` summary is a focus stop (Chrome focuses it on click).
        "summary" => true,
        "video" | "audio" => el.has_attr("controls"),
        "button" | "select" | "textarea" => !disabled,
        "input" => {
            !disabled
                && !el
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
        }
        _ => el
            .attr("contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    }
}

/// Elements that consume plain keys when focused (text entry).
fn is_editable(el: &ElementData) -> bool {
    const NON_TEXT_INPUTS: [&str; 10] = [
        "button", "checkbox", "radio", "submit", "reset", "image", "hidden", "file", "color",
        "range",
    ];
    if el.namespace != Namespace::Html {
        return false;
    }
    match el.name.as_str() {
        "textarea" | "select" => true,
        "input" => !el.attr("type").is_some_and(|t| {
            NON_TEXT_INPUTS
                .iter()
                .any(|n| t.trim().eq_ignore_ascii_case(n))
        }),
        _ => el
            .attr("contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    }
}

/// The children a node has in the flat tree: a shadow host's shadow children,
/// a `<slot>`'s assigned nodes (its fallback children when none are assigned)
/// and the ordinary children otherwise. Sequential focus navigation follows
/// this order, so Polymer components' controls are reachable by Tab.
pub(crate) fn flat_children(doc: &Document, node: NodeId) -> Vec<NodeId> {
    if doc.is_shadow_root(node) {
        return doc.children(node).collect();
    }
    if let Some(el) = doc.element(node) {
        if el.is("slot") {
            let assigned: Vec<NodeId> = doc.assigned_nodes(node).collect();
            return if assigned.is_empty() {
                doc.children(node).collect()
            } else {
                assigned
            };
        }
        if let Some(root) = doc.shadow_root(node) {
            return doc.children(root).collect();
        }
    }
    doc.children(node).collect()
}

/// The nearest `<a href>`/`<area href>` at or above `node`, resolved.
fn enclosing_link(doc: &Document, node: NodeId) -> Option<Link> {
    event_path(doc, node).find_map(|id| {
        let el = doc.element(id)?;
        let url = doc.resolve_url(el.link_href()?)?;
        Some(Link {
            url,
            element: Some(id),
            target: el.attr("target").map(str::to_owned),
            rel: el.attr("rel").map(str::to_owned),
            referrer: crate::targets::own_referrer_policy(el),
        })
    })
}

/// Ctrl/Cmd or middle click → background tab; with Shift → foreground tab;
/// `None`: where the link's target says.
pub(crate) fn disposition(button: MouseButton, modifiers: Modifiers) -> Option<Disposition> {
    let new_tab = button == MouseButton::Middle || modifiers.ctrl || modifiers.meta;
    new_tab.then_some(if modifiers.shift {
        Disposition::NewForegroundTab
    } else {
        Disposition::NewBackgroundTab
    })
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::Attribute;

    use super::*;

    #[test]
    fn dispositions() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..none
        };
        assert_eq!(disposition(MouseButton::Left, none), None);
        assert_eq!(
            disposition(MouseButton::Left, ctrl),
            Some(Disposition::NewBackgroundTab)
        );
        assert_eq!(
            disposition(MouseButton::Left, ctrl_shift),
            Some(Disposition::NewForegroundTab)
        );
        assert_eq!(
            disposition(MouseButton::Middle, none),
            Some(Disposition::NewBackgroundTab)
        );
    }

    #[test]
    fn flat_tree_children_expand_shadow_roots_and_slots() {
        use lumen_common::dom::{ShadowRootData, ShadowRootMode};
        let mut doc = lumen_common::fakes::DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("x-host", &[])
            .open("button", &[("id", "light")])
            .close()
            .close()
            .close()
            .finish();
        let host = doc.elements_by_tag("x-host").next().unwrap();
        let light = doc.element_by_id("light").unwrap();
        let root = doc
            .attach_shadow(
                host,
                ShadowRootData {
                    mode: ShadowRootMode::Open,
                    delegates_focus: false,
                    ..ShadowRootData::default()
                },
            )
            .unwrap();
        let inner = doc.create_element("button", vec![Attribute::new("id", "inner")]);
        doc.append_child(root, inner);
        let slot = doc.create_element("slot", vec![]);
        doc.append_child(root, slot);
        // A host's flat children are its shadow tree's children; a slot's are
        // its assigned light children (sequential focus follows this order).
        assert_eq!(flat_children(&doc, host), [inner, slot]);
        assert_eq!(flat_children(&doc, slot), [light]);
        assert_eq!(flat_children(&doc, light), Vec::<NodeId>::new());
    }

    #[test]
    fn focusable_and_editable() {
        let el = |name: &str, attrs: &[(&str, &str)]| {
            ElementData::new(
                name,
                attrs.iter().map(|(k, v)| Attribute::new(*k, *v)).collect(),
            )
        };
        assert!(is_focusable(&el("a", &[("href", "/")])));
        assert!(!is_focusable(&el("a", &[])));
        assert!(is_focusable(&el("div", &[("tabindex", "-1")])));
        assert!(!is_focusable(&el("div", &[("tabindex", "x")])));
        assert!(!is_focusable(&el("button", &[("disabled", "")])));
        assert!(!is_focusable(&el("input", &[("type", "hidden")])));
        assert!(is_editable(&el("input", &[])));
        assert!(!is_editable(&el("input", &[("type", "checkbox")])));
        assert!(is_editable(&el("div", &[("contenteditable", "")])));
        assert!(!is_editable(&el("a", &[("href", "/")])));
    }

    #[test]
    fn slotted_content_activates_the_shadow_link_around_its_slot() {
        use lumen_common::dom::{ShadowRootData, ShadowRootMode};
        let mut doc = lumen_common::fakes::DocBuilder::new("https://a.test/")
            .open("html", &[])
            .open("body", &[])
            .open("x-link", &[])
            .text("label")
            .finish();
        let host = doc.elements_by_tag("x-link").next().unwrap();
        let label = doc.children(host).next().unwrap();
        assert!(enclosing_link(&doc, label).is_none());
        let root = doc
            .attach_shadow(
                host,
                ShadowRootData {
                    mode: ShadowRootMode::Open,
                    delegates_focus: false,
                    ..ShadowRootData::default()
                },
            )
            .unwrap();
        let a = doc.create_element("a", vec![Attribute::new("href", "/next")]);
        doc.append_child(root, a);
        let slot = doc.create_element("slot", vec![]);
        doc.append_child(a, slot);
        let link = enclosing_link(&doc, label).expect("link via the slot");
        assert_eq!(link.url.as_str(), "https://a.test/next");
        assert_eq!(
            element_chain(&doc, Some(label)),
            [slot, a, host]
                .into_iter()
                .chain(doc.ancestors(host).filter(|&n| doc.node(n).is_element()))
                .collect::<Vec<_>>()
        );
    }
}
