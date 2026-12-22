//! `App` glue for date/time/color pickers (`picker.rs` holds the model and
//! drawing): engine requests, keys, pointer and wheel while one is open,
//! drawing, focus loss and automation (`lumen-picker: <type> <value>` on
//! open, `picker-pick <value>` / `picker-close`). A child module of `app`;
//! `app.rs` only calls the hooks below.

use std::time::{SystemTime, UNIX_EPOCH};

use lumen_common::display::DisplayList;
use lumen_common::msg::{self, EngineCommand, EngineEvent, Modifiers, TabId};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::window::CursorIcon;

use super::{App, Hit, automation_enabled};
use crate::picker::{Picker, PickerGeometry, PickerInput};

/// The open picker of a window.
pub(super) struct OpenPicker {
    tab: TabId,
    picker: Picker,
    /// A left press started inside it.
    pressed: bool,
}

/// The local time (seconds since 1970-01-01T00:00).
fn local_now() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    secs + crate::sys::local_utc_offset()
}

impl App {
    fn send_picker_reply(&self, tab: TabId, value: Option<String>, close: bool) {
        if let Some((engine, _)) = self.tabs.engine_of(tab) {
            let _ = engine.send(EngineCommand::PickerReply { value, close });
        }
    }

    /// Close the picker, answering its page; whether one was open.
    pub(super) fn close_picker(&mut self) -> bool {
        let Some(open) = self.picker.take() else {
            return false;
        };
        // Dismissing a color chooser keeps the color (its `change` fires).
        self.send_picker_reply(open.tab, None, true);
        self.request_page_redraw();
        true
    }

    /// Engine events this module handles; `true` = consumed.
    pub(super) fn picker_event(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        let EngineEvent::Picker(req) = event else {
            return false;
        };
        match req {
            Some(req) => {
                let active = self.tabs.active().map(|t| t.id()) == Some(tab);
                if !active || self.tabs.dialog().is_some() {
                    self.send_picker_reply(tab, None, true);
                    return true;
                }
                if let Some(old) = self.picker.take()
                    && old.tab != tab
                {
                    self.send_picker_reply(old.tab, None, true);
                }
                let picker = Picker::new(req.clone(), local_now());
                if automation_enabled() {
                    eprintln!("lumen-picker: {}", picker.summary());
                }
                self.picker = Some(OpenPicker {
                    tab,
                    picker,
                    pressed: false,
                });
            }
            None => {
                if self.picker.as_ref().is_some_and(|p| p.tab == tab) {
                    self.picker = None;
                    if automation_enabled() {
                        eprintln!("lumen-picker: closed");
                    }
                }
            }
        }
        self.request_page_redraw();
        true
    }

    /// Where the picker is drawn (window CSS px); a picker of a tab that is
    /// no longer active is dismissed.
    fn picker_geometry(&mut self) -> Option<PickerGeometry> {
        let active = self.tabs.active().map(|t| t.id());
        if self.picker.as_ref().is_some_and(|p| Some(p.tab) != active) {
            self.close_picker();
            return None;
        }
        let map = self.page_map();
        let window = self.window_rect();
        let open = self.picker.as_ref()?;
        let anchor = map.to_window(open.picker.request().anchor);
        Some(open.picker.place(anchor, window))
    }

    /// Apply what the picker asked for.
    fn picker_apply(&mut self, input: PickerInput) {
        match input {
            PickerInput::Ignored => {}
            PickerInput::Changed => self.request_page_redraw(),
            PickerInput::Reply { value, close } => {
                let Some(tab) = self.picker.as_ref().map(|p| p.tab) else {
                    return;
                };
                if close {
                    self.picker = None;
                    if automation_enabled() {
                        eprintln!("lumen-picker: closed {}", value.as_deref().unwrap_or("-"));
                    }
                }
                self.send_picker_reply(tab, value, close);
                self.request_page_redraw();
            }
        }
    }

    /// A key while a picker is open (page keys are blocked); `true` =
    /// consumed.
    pub(super) fn picker_key(&mut self, key: &msg::Key, m: Modifiers) -> bool {
        let Some(open) = self.picker.as_mut() else {
            return false;
        };
        let input = open.picker.key(key, m);
        self.picker_apply(input);
        true
    }

    /// Pointer moves while a picker is open: hover and color drags; the
    /// page gets nothing over the picker. `true` = consumed.
    pub(super) fn picker_pointer(&mut self, p: Point) -> bool {
        let Some(g) = self.picker_geometry() else {
            return false;
        };
        let inside = g.rect.contains(p);
        let Some(open) = self.picker.as_mut() else {
            return false;
        };
        let input = open
            .picker
            .hover(&g, inside.then_some(p).or(open.pressed.then_some(p)));
        self.picker_apply(input);
        if inside {
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.set_cursor(CursorIcon::Default);
        }
        inside || self.picker.as_ref().is_some_and(|o| o.pressed)
    }

    /// Mouse buttons while a picker is open: presses outside close it (a
    /// press on the page still acts), a release inside clicks. `true` =
    /// consumed.
    pub(super) fn picker_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let Some(g) = self.picker_geometry() else {
            return false;
        };
        let Some(p) = self.pointer else {
            return false;
        };
        let inside = g.rect.contains(p);
        let left = button == MouseButton::Left;
        if state == ElementState::Pressed {
            if !inside {
                self.close_picker();
                return false;
            }
            if left && let Some(open) = self.picker.as_mut() {
                open.pressed = true;
                let input = open.picker.press(&g, p);
                self.picker_apply(input);
            }
            return true;
        }
        let Some(open) = self.picker.as_mut() else {
            return false;
        };
        let pressed = std::mem::take(&mut open.pressed);
        if left && (inside || pressed) {
            let input = open.picker.release(&g, p);
            self.picker_apply(input);
            return true;
        }
        inside
    }

    /// Wheel over the picker scrolls its time lists; `true` = consumed.
    pub(super) fn picker_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some(g) = self.picker_geometry() else {
            return false;
        };
        let Some(p) = self.pointer.filter(|p| g.rect.contains(*p)) else {
            return false;
        };
        let rows = match delta {
            MouseScrollDelta::LineDelta(_, y) => (-y).round() as isize,
            MouseScrollDelta::PixelDelta(d) => (-d.y / self.scale / 28.0).round() as isize,
        };
        if let Some(open) = self.picker.as_mut() {
            let input = open.picker.scroll(&g, p, rows);
            self.picker_apply(input);
        }
        true
    }

    /// The picker's display list and rect, when one is open.
    pub(super) fn picker_overlay(&mut self) -> Option<(DisplayList, Rect)> {
        let g = self.picker_geometry()?;
        let open = self.picker.as_ref()?;
        let scheme = open.picker.request().color_scheme;
        Some((open.picker.build(&g, &*self.text, scheme), g.rect))
    }

    /// Automation `picker-pick <value>`.
    pub(super) fn automation_picker_pick(&mut self, value: &str) {
        let Some(open) = self.picker.as_ref() else {
            eprintln!("lumen-automation: no picker is open");
            return;
        };
        match open.picker.pick(value) {
            Some(input) => self.picker_apply(input),
            None => eprintln!("lumen-automation: invalid picker value {value}"),
        }
    }

    /// Automation `picker-close`.
    pub(super) fn automation_picker_close(&mut self) {
        if !self.close_picker() {
            eprintln!("lumen-automation: no picker is open");
        }
    }
}
