//! Input for the native controls of `<video controls>`/`<audio controls>`,
//! as in Chrome: the element takes focus and has keys of its own (Space and
//! Enter play or pause, ←/→ seek, ↑/↓ change the volume, Home/End jump);
//! Tab then visits each control. What happens in the controls stays there:
//! the page sees no pointer or key events, only their effect.

use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::Point;
use lumen_common::media::{ControlsBar, ControlsLayout, MediaPart, controls_layout};
use lumen_common::msg::{EngineEvent, Key, KeyEvent, NamedKey};
use lumen_common::script::{EventTarget, MediaControl};

use crate::engine::Engine;
use crate::input::key_event;
use crate::state::DocState;

/// How far one arrow key moves a slider (Chrome: 1 % of its range).
const STEP: f64 = 0.01;
/// Slider steps of ↑/↓ on the media element itself.
const VOLUME_KEY_STEPS: usize = 5;

/// `node` is a media element that shows its native controls.
pub(crate) fn has_controls(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|e| (e.is("video") || e.is("audio")) && e.has_attr("controls"))
}

impl DocState {
    fn media_layout(&mut self, element: NodeId) -> Option<ControlsLayout> {
        self.update_style();
        self.flush_layout();
        let content = self.layout.first_fragment_for(element)?.content_box();
        let bar = ControlsBar::of(&self.doc, element);
        let surface = self.videos.get(&element);
        let duration = surface.map_or(0.0, |s| s.controls().duration);
        Some(controls_layout(content, bar, duration))
    }

    /// Move the keyboard focus inside the focused media element (`None`: to
    /// the element itself); `ring`: show where it is.
    fn focus_media_part(&mut self, element: NodeId, part: Option<MediaPart>, ring: bool) {
        self.forms.media = part.map(|p| (element, p));
        if let Some(surface) = self.videos.get(&element) {
            surface.set_focused_part(part.filter(|_| ring));
        }
    }

    /// Focus moved to `focused`: nothing in another element's controls has
    /// it any more.
    pub(crate) fn media_focus_changed(&mut self, focused: Option<NodeId>) {
        if let Some((element, _)) = self.forms.media
            && Some(element) != focused
        {
            self.focus_media_part(element, None, false);
        }
    }
}

impl DocState {
    /// The controls of a media element that take the keyboard focus. With
    /// nothing to play its buttons are disabled.
    fn media_stops(&mut self, element: NodeId) -> Vec<MediaPart> {
        let named = |n| self.doc.element(n).is_some_and(|e| e.has_attr("src"));
        let playable = self.videos.contains_key(&element)
            || named(element)
            || self.doc.children(element).any(named);
        let Some(layout) = self.media_layout(element) else {
            return Vec::new();
        };
        layout
            .parts()
            .filter(|p| playable || matches!(p, MediaPart::Timeline | MediaPart::Volume))
            .collect()
    }
}

impl Engine {
    /// The focused media element with controls.
    fn focused_media(&self) -> Option<NodeId> {
        let state = self.state()?;
        let st = state.borrow();
        st.doc.focused().filter(|&f| has_controls(&st.doc, f))
    }

    /// The control with the keyboard focus.
    pub(crate) fn media_part(&self) -> Option<(NodeId, MediaPart)> {
        self.state()?.borrow().forms.media
    }

    /// Tab inside a media element: to its next control, or back to the
    /// element itself. `false` when focus leaves it.
    pub(crate) fn media_focus_step(&mut self, forward: bool) -> bool {
        let (Some(element), Some(state)) = (self.focused_media(), self.state()) else {
            return false;
        };
        let mut st = state.borrow_mut();
        let parts = st.media_stops(element);
        if parts.is_empty() {
            return false;
        }
        // 0: the element itself.
        let at = st
            .forms
            .media
            .and_then(|(_, p)| parts.iter().position(|&q| q == p))
            .map_or(0, |i| i + 1);
        let next = if forward {
            Some(at + 1).filter(|&n| n <= parts.len())
        } else {
            at.checked_sub(1)
        };
        let Some(next) = next else { return false };
        let part = next.checked_sub(1).map(|i| parts[i]);
        st.focus_media_part(element, part, true);
        true
    }

    /// Tab focused `element`: Shift+Tab comes in at the last control.
    pub(crate) fn media_focus_entered(&mut self, element: NodeId, forward: bool) {
        if forward || self.focused_media() != Some(element) {
            return;
        }
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let last = st.media_stops(element).pop();
        st.focus_media_part(element, last, true);
    }

    fn media_action(&mut self, element: NodeId, action: MediaControl) {
        self.with_script(|ctx| ctx.media_control(element, action));
    }

    /// Activate a button of the controls (without a source they are off).
    fn media_button(&mut self, element: NodeId, part: MediaPart) {
        let state = self.state();
        if !state.is_some_and(|s| s.borrow().videos.contains_key(&element)) {
            return;
        }
        let action = match part {
            MediaPart::Play => MediaControl::TogglePlay,
            MediaPart::Mute => MediaControl::ToggleMute,
            MediaPart::Speed => MediaControl::NextSpeed,
            MediaPart::Captions => MediaControl::NextCaptions,
            MediaPart::Picture => MediaControl::TogglePicture,
            MediaPart::Fullscreen => MediaControl::ToggleFullscreen,
            MediaPart::Timeline | MediaPart::Volume => return,
        };
        self.media_action(element, action);
    }

    /// A key while a control has the focus.
    pub(crate) fn media_part_key(&mut self, element: NodeId, part: MediaPart, key: KeyEvent) {
        let m = key.modifiers;
        self.text_suppressed = matches!(key.key, Key::Character(_));
        let slider = |by: f64, to: Option<f64>| match (part, to) {
            (MediaPart::Timeline, None) => Some(MediaControl::SeekBy(by)),
            (MediaPart::Timeline, Some(to)) => Some(MediaControl::Seek(to)),
            (MediaPart::Volume, None) => Some(MediaControl::VolumeBy(by)),
            (MediaPart::Volume, Some(to)) => Some(MediaControl::Volume(to)),
            _ => None,
        };
        let action = match key.key {
            _ if m.ctrl || m.alt || m.meta => {
                self.emit(EngineEvent::KeyUnhandled(key));
                return;
            }
            Key::Named(NamedKey::Tab) => {
                if !self.focus_step(!m.shift) {
                    self.emit(EngineEvent::KeyUnhandled(key));
                }
                return;
            }
            Key::Character(' ') => {
                self.space_press = Some(element);
                return;
            }
            Key::Named(NamedKey::Enter) => {
                self.with_activation(|engine| {
                    engine.media_button(element, part);
                    true
                });
                return;
            }
            Key::Named(NamedKey::ArrowRight | NamedKey::ArrowUp) => slider(STEP, None),
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowDown) => slider(-STEP, None),
            Key::Named(NamedKey::Home) => slider(0.0, Some(0.0)),
            Key::Named(NamedKey::End) => slider(0.0, Some(1.0)),
            _ => {
                self.emit(EngineEvent::KeyUnhandled(key));
                return;
            }
        };
        if let Some(action) = action {
            self.media_action(element, action);
        }
    }

    /// Default action of an uncanceled `keydown` at a media element with
    /// controls.
    pub(crate) fn media_key(&mut self, key: KeyEvent) -> Option<bool> {
        let element = self.focused_media()?;
        let m = key.modifiers;
        if m.ctrl || m.alt || m.meta {
            return None;
        }
        match key.key {
            Key::Character(' ') => self.space_press = Some(element),
            Key::Named(NamedKey::Enter) => {
                if !self.dispatch(EventTarget::Node(element), key_event("keypress", key)) {
                    self.media_action(element, MediaControl::TogglePlay);
                }
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.media_action(element, MediaControl::SeekBy(STEP));
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.media_action(element, MediaControl::SeekBy(-STEP));
            }
            Key::Named(NamedKey::Home) => self.media_action(element, MediaControl::Seek(0.0)),
            Key::Named(NamedKey::End) => self.media_action(element, MediaControl::Seek(1.0)),
            Key::Named(k @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) => {
                let by = if k == NamedKey::ArrowUp { STEP } else { -STEP };
                for _ in 0..VOLUME_KEY_STEPS {
                    self.media_action(element, MediaControl::VolumeBy(by));
                }
            }
            _ => return None,
        }
        Some(true)
    }

    /// Space released at a media element (`true`) it was pressed at.
    pub(crate) fn media_space(&mut self, element: NodeId) -> bool {
        if self.focused_media() != Some(element) {
            return false;
        }
        let part = self.media_part().map_or(MediaPart::Play, |(_, p)| p);
        self.with_activation(|engine| {
            engine.media_button(element, part);
            true
        })
    }

    /// The media element whose controls are at `pos` (on `target`), and the
    /// control there.
    fn media_controls_at(
        &mut self,
        target: NodeId,
        pos: Point,
    ) -> Option<(NodeId, Option<MediaPart>)> {
        let state = self.state()?;
        let mut st = state.borrow_mut();
        let element =
            crate::input::event_path(&st.doc, target).find(|&n| has_controls(&st.doc, n))?;
        let layout = st.media_layout(element)?;
        let part = layout.parts().find(|&p| layout.part(p).contains(pos));
        // An `<audio>` element is nothing but its controls.
        let audio = st.doc.element(element)?.is("audio");
        (audio || layout.bar.contains(pos)).then_some((element, part))
    }

    /// Whether a click on `target` is on the picture of a video with
    /// controls, which plays or pauses it.
    pub(crate) fn media_picture_click(&mut self, target: NodeId, pos: Point) -> Option<NodeId> {
        if self.media_controls_at(target, pos).is_some() {
            return None;
        }
        let state = self.state()?;
        let st = state.borrow();
        crate::input::event_path(&st.doc, target).find(|&n| has_controls(&st.doc, n))
    }

    /// Primary button pressed on `target`: `true` when the native controls
    /// took it.
    pub(crate) fn media_mouse_down(&mut self, target: NodeId, pos: Point) -> bool {
        let Some((element, part)) = self.media_controls_at(target, pos) else {
            return false;
        };
        self.move_focus(Some(element), false);
        if let Some(state) = self.state() {
            state.borrow_mut().focus_media_part(element, part, false);
        }
        self.media_press = Some((element, part));
        self.media_drag(pos);
        true
    }

    /// The pointer at `pos` with a slider held: it follows.
    fn media_drag(&mut self, pos: Point) {
        let Some((element, Some(part))) = self.media_press else {
            return;
        };
        let Some(layout) = self
            .state()
            .and_then(|s| s.borrow_mut().media_layout(element))
        else {
            return;
        };
        let rect = layout.part(part);
        let at = f64::from(((pos.x - rect.x) / rect.width.max(1.0)).clamp(0.0, 1.0));
        match part {
            MediaPart::Timeline => self.media_action(element, MediaControl::Seek(at)),
            MediaPart::Volume => self.media_action(element, MediaControl::Volume(at)),
            _ => {}
        }
    }

    /// The pointer moved: `true` while a press on the controls is held.
    pub(crate) fn media_mouse_move(&mut self, pos: Point) -> bool {
        if self.media_press.is_none() {
            return false;
        }
        self.media_drag(pos);
        true
    }

    /// Primary button released: `true` when the press was on the controls;
    /// a button acts if the pointer is still on it.
    pub(crate) fn media_mouse_up(&mut self, target: Option<NodeId>, pos: Point) -> bool {
        let Some((element, part)) = self.media_press.take() else {
            return false;
        };
        if let Some(part) = part
            && target.and_then(|t| self.media_controls_at(t, pos)) == Some((element, Some(part)))
        {
            self.with_activation(|engine| {
                engine.media_button(element, part);
                true
            });
        }
        true
    }
}
