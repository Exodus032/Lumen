//! `App` glue for the "Save address?" bubble (`address_bubble.rs` holds the
//! model): it hangs under a pin icon in the omnibox like the password bubble
//! under its key, takes the pointer and, while its form is open, the keys.
//! A child module of `app`; `app_autofill`'s hooks call the ones below.

use crate::a11y::{Part, Parts};
use lumen_common::Rect;
use lumen_common::a11y::Role;
use lumen_common::autofill::SubmittedForm;
use lumen_common::display::DisplayList;
use lumen_common::msg::{self, EngineEvent, Modifiers, TabId};
use winit::event::MouseButton;

use super::{App, automation_enabled};
use crate::address_bubble::{
    AddressAnswer, AddressBubble, AddressFlow, AddressHit, AddressLayout, FORM,
};
use crate::addresses::AddressOffer;
use crate::autofill::{BubbleAnswer, now_secs};
use crate::chrome;
use crate::omnibox::{Edit, offset_at_x};

/// The window's address offers.
#[derive(Debug, Default)]
pub(super) struct AddressUi {
    flow: AddressFlow,
    bubble: Option<AddressBubble>,
    hover: Option<AddressHit>,
    pressed: Option<AddressHit>,
    icon_hover: bool,
    icon_pressed: bool,
}

impl App {
    /// The address bubble of the active tab.
    pub(super) fn shown_address(&self) -> Option<&AddressBubble> {
        let active = self.active_tab()?;
        self.addresses.bubble.as_ref().filter(|b| b.tab == active)
    }

    fn shown_address_mut(&mut self) -> Option<&mut AddressBubble> {
        let active = self.active_tab()?;
        self.addresses.bubble.as_mut().filter(|b| b.tab == active)
    }

    /// A form was submitted: remember its address until the next page is
    /// there. Never in incognito windows or with the setting off.
    pub(super) fn address_submitted(&mut self, tab: TabId, form: &SubmittedForm) {
        if self.incognito || !self.settings.save_addresses || form.origin == "null" {
            return;
        }
        let offer = if form.address.is_empty() {
            AddressOffer::Nothing
        } else {
            self.autofill_stores
                .addresses
                .offer(&form.origin, &form.address)
        };
        self.addresses.flow.submitted(tab, &form.origin, offer);
    }

    /// The engine events that move an offer on (none is consumed).
    pub(super) fn address_event(&mut self, tab: TabId, event: &EngineEvent) {
        match event {
            EngineEvent::NavigationCommitted { .. } => {
                self.addresses.flow.committed(tab);
                self.drop_address(tab);
            }
            EngineEvent::LoadFinished => self.addresses.flow.load_finished(tab),
            EngineEvent::LoadFailed { .. } => self.addresses.flow.failed(tab),
            EngineEvent::Exited => {
                self.addresses.flow.failed(tab);
                self.drop_address(tab);
            }
            _ => {}
        }
    }

    /// Fold the bubble to its icon (the password one opens in its place).
    pub(super) fn fold_address(&mut self) {
        if let Some(b) = self.shown_address_mut() {
            b.open = false;
        }
    }

    fn drop_address(&mut self, tab: TabId) {
        if self.addresses.bubble.as_ref().is_some_and(|b| b.tab == tab) {
            self.addresses.bubble = None;
            self.addresses.pressed = None;
            self.request_redraw();
        }
    }

    pub(super) fn sweep_addresses(&mut self) {
        let tabs = &self.tabs;
        self.addresses.flow.sweep(|t| tabs.has_tab(t));
        let gone = self.addresses.bubble.as_ref().map(|b| b.tab);
        if let Some(tab) = gone.filter(|&t| !self.tabs.has_tab(t)) {
            self.drop_address(tab);
        }
    }

    /// Ask about the active tab's address, unless a password is asked about
    /// (one question at a time).
    pub(super) fn ask_address(&mut self) {
        let asking = self.shown_bubble().is_some_and(|b| b.open);
        let Some(tab) = self.active_tab().filter(|_| !asking) else {
            return;
        };
        let Some(bubble) = self.addresses.flow.take(tab) else {
            return;
        };
        if automation_enabled() {
            eprintln!("{}", bubble.marker());
        }
        self.addresses.bubble = Some(bubble);
        self.addresses.hover = None;
        self.request_redraw();
    }

    /// The form's field with the keys.
    pub(super) fn address_field_focused(&self) -> bool {
        !self.omnibox.is_focused()
            && self
                .shown_address()
                .filter(|b| b.open)
                .and_then(|b| b.form.as_ref())
                .is_some_and(|f| f.focused.is_some())
    }

    /// Text for the focused field; `true` = taken.
    pub(super) fn address_insert(&mut self, text: &str) -> bool {
        if !self.address_field_focused() {
            return false;
        }
        if let Some(form) = self.shown_address_mut().and_then(|b| b.form.as_mut())
            && let Some(field) = form.focused.and_then(|i| form.fields.get_mut(i))
        {
            field.insert(text, None);
            form.problem = None;
        }
        self.request_redraw();
        true
    }

    /// A key while the form has a focused field: Tab moves on, Enter saves,
    /// Escape goes back to the question; none reaches the page.
    pub(super) fn address_key(&mut self, key: &msg::Key, m: Modifiers) -> bool {
        if !self.address_field_focused() {
            return false;
        }
        self.request_redraw();
        match key {
            msg::Key::Named(msg::NamedKey::Enter) => {
                self.answer_address(AddressAnswer::Save);
                return true;
            }
            msg::Key::Named(msg::NamedKey::Escape) => {
                self.answer_address(AddressAnswer::Dismiss);
                return true;
            }
            _ => {}
        }
        let text = match key {
            msg::Key::Character(c) if !(m.ctrl || m.alt || m.meta) => Some(c.to_string()),
            _ => None,
        };
        let Some(form) = self.shown_address_mut().and_then(|b| b.form.as_mut()) else {
            return true;
        };
        if *key == msg::Key::Named(msg::NamedKey::Tab) {
            form.step(m.shift);
            return true;
        }
        form.problem = None;
        let Some(field) = form.focused.and_then(|i| form.fields.get_mut(i)) else {
            return true;
        };
        match field.edit_key(*key, m, text.as_deref(), None) {
            Edit::Copy(s) => crate::clipboard::copy(&s),
            Edit::Paste => self.paste(),
            Edit::Handled | Edit::Unhandled => {}
        }
        true
    }

    /// The pin icon, left of the password key when that is there, too.
    pub(super) fn address_icon_rect(&self) -> Option<Rect> {
        self.shown_address()?;
        // (The password's key is right next to the star.)
        Some(
            self.layout()
                .offer(1 + usize::from(self.shown_bubble().is_some())),
        )
    }

    fn address_layout(&mut self) -> Option<AddressLayout> {
        let icon = self.address_icon_rect()?;
        let window = self.window_rect();
        let (accept, decline) = self.shown_address().filter(|b| b.open)?.buttons();
        let width = |s: &str, font| self.text.shape(s, font).width.ceil();
        let widths = (
            width(accept, &self.fonts.omnibox),
            width(decline, &self.fonts.omnibox),
            width(chrome::NEVER_FOR_SITE, &self.fonts.small),
        );
        let bubble = self.shown_address_mut()?;
        let size = (window.width, window.max_y());
        Some(AddressLayout::new(bubble, icon, size, widths))
    }

    pub(super) fn address_overlays(&mut self, out: &mut Vec<(DisplayList, Rect)>) {
        if let Some(icon) = self.address_icon_rect() {
            let open = self.shown_address().is_some_and(|b| b.open);
            let list = chrome::build_pin_icon(icon, open, self.addresses.icon_hover, &self.theme);
            out.push((list, icon));
        }
        if let Some(layout) = self.address_layout()
            && let Some(bubble) = self.shown_address()
        {
            let list = chrome::build_address_bubble(
                bubble,
                &layout,
                self.addresses.hover,
                &*self.text,
                &self.theme,
                &self.fonts,
            );
            out.push((list, layout.rect));
        }
    }

    /// The part of the bubble or icon under the pointer: whether there is
    /// one, and whether it is a text field.
    pub(super) fn address_pointer(&mut self, p: lumen_common::Point) -> Option<bool> {
        let icon = self.address_icon_rect().is_some_and(|r| r.contains(p));
        let hit = self.address_layout().and_then(|l| l.hit(p));
        if icon != self.addresses.icon_hover || hit != self.addresses.hover {
            self.addresses.icon_hover = icon;
            self.addresses.hover = hit;
            self.request_redraw();
        }
        (icon || hit.is_some()).then_some(matches!(hit, Some(AddressHit::Field(_))))
    }

    /// A press; `true` = taken. One beside the bubble folds it to its icon
    /// and still acts.
    pub(super) fn address_press(&mut self, button: MouseButton) -> bool {
        let Some(p) = self.pointer else { return false };
        if self.address_icon_rect().is_some_and(|r| r.contains(p)) {
            self.addresses.icon_pressed = true;
            return true;
        }
        let layout = self.address_layout();
        let Some((layout, hit)) = layout.and_then(|l| l.hit(p).map(|h| (l, h))) else {
            if let Some(b) = self.shown_address_mut().filter(|b| b.open) {
                b.open = false;
                self.request_redraw();
            }
            return false;
        };
        self.addresses.pressed = Some(hit);
        if let AddressHit::Field(i) = hit
            && button == MouseButton::Left
            && let Some((_, _, rect)) = layout.fields.iter().find(|f| f.0 == i)
        {
            let area = AddressLayout::field_area(*rect);
            let extend = self.modifiers().shift;
            let (text, font) = (
                std::sync::Arc::clone(&self.text),
                self.fonts.omnibox.clone(),
            );
            self.omnibox.blur();
            self.find_focus = false;
            if let Some(form) = self.shown_address_mut().and_then(|b| b.form.as_mut()) {
                let extend = extend && form.focused == Some(i);
                form.focused = Some(i);
                let field = &mut form.fields[i];
                let shaped = text.shape(field.text(), &font);
                let shift = chrome::omnibox_shift(&shaped, field.caret(), area.width);
                let offset = offset_at_x(&shaped, field.text(), p.x - area.x + shift);
                field.move_to(offset, extend);
            }
            self.request_redraw();
        }
        true
    }

    /// A release; `true` = it ends a press on the bubble or icon.
    pub(super) fn address_release(&mut self, button: MouseButton) -> bool {
        let Some(p) = self.pointer else { return false };
        let left = button == MouseButton::Left;
        if std::mem::take(&mut self.addresses.icon_pressed) {
            if left && self.address_icon_rect().is_some_and(|r| r.contains(p)) {
                let open = self.shown_address_mut().is_some_and(|b| {
                    b.open = !b.open;
                    b.open
                });
                if open && self.shown_bubble().is_some_and(|b| b.open) {
                    self.answer_bubble(BubbleAnswer::Dismiss);
                }
                self.request_redraw();
            }
            return true;
        }
        let Some(pressed) = self.addresses.pressed.take() else {
            return false;
        };
        let over = self.address_layout().and_then(|l| l.hit(p));
        if left && over == Some(pressed) {
            let form = self.shown_address().is_some_and(|b| b.form.is_some());
            let answer = match pressed {
                AddressHit::Accept => AddressAnswer::Save,
                AddressHit::Edit => AddressAnswer::Edit,
                AddressHit::Never => AddressAnswer::Never,
                AddressHit::Decline if form => AddressAnswer::Dismiss,
                AddressHit::Decline => AddressAnswer::No,
                AddressHit::Close => {
                    // (Closes the form with the bubble.)
                    if let Some(b) = self.shown_address_mut() {
                        b.form = None;
                    }
                    AddressAnswer::Dismiss
                }
                AddressHit::Field(_) | AddressHit::Body => return true,
            };
            self.answer_address(answer);
        }
        true
    }

    /// Answer the active tab's bubble; `false` when none is shown.
    pub(super) fn answer_address(&mut self, answer: AddressAnswer) -> bool {
        let stores = std::sync::Arc::clone(&self.autofill_stores);
        let store = &stores.addresses;
        let Some(bubble) = self.shown_address_mut() else {
            return false;
        };
        let (done, result) = match answer {
            AddressAnswer::Edit => {
                bubble.open = true;
                bubble.edit();
                self.omnibox.blur();
                self.find_focus = false;
                (false, "edit")
            }
            AddressAnswer::Dismiss => {
                if bubble.form.take().is_none() {
                    bubble.open = false;
                }
                (false, "dismissed")
            }
            AddressAnswer::Save if !bubble.commit_form() => (false, "incomplete"),
            AddressAnswer::Save => {
                let address = bubble.address.clone();
                store.save(address, bubble.saved.as_ref(), now_secs());
                (true, "saved")
            }
            AddressAnswer::No => {
                store.decline(&bubble.origin);
                (true, "declined")
            }
            AddressAnswer::Never => {
                store.add_never(&bubble.origin);
                (true, "never")
            }
        };
        if done {
            self.addresses.bubble = None;
        }
        self.addresses.hover = None;
        if automation_enabled() {
            eprintln!("lumen-address-bubble: {result}");
        }
        self.request_redraw();
        true
    }

    /// Automation `address save|edit|no|never|dismiss`.
    pub(super) fn automation_address(&mut self, answer: AddressAnswer) {
        if !self.answer_address(answer) {
            eprintln!("lumen-automation: no address bubble");
        }
    }

    /// Automation `address-field <token> <text>`: the user retypes a field of
    /// the bubble's form.
    pub(super) fn automation_address_field(&mut self, token: &str, text: &str) {
        let field = FORM.iter().position(|(f, _)| f.token() == token);
        let form = self.shown_address_mut().and_then(|b| b.form.as_mut());
        let (Some(i), Some(form)) = (field, form) else {
            eprintln!("lumen-automation: no such address field");
            return;
        };
        form.focused = Some(i);
        form.fields[i].focus(text);
        form.fields[i].end(false);
        self.request_redraw();
    }

    /// The bubble for assistive technology.
    pub(super) fn address_parts(&mut self, p: &mut Parts) {
        let Some(l) = self.address_layout() else {
            return;
        };
        let Some(bubble) = self.shown_address() else {
            return;
        };
        let at = p.add(
            0,
            (Part::Bubble, 0x100),
            Role::Dialog,
            bubble.title(),
            l.rect,
        );
        for (i, (line, rect)) in bubble.lines().iter().zip(&l.lines).enumerate() {
            let which = (Part::Bubble, 0x110 + i);
            p.add(at, which, Role::Text, line.text.clone(), *rect);
        }
        let (accept, decline) = bubble.buttons();
        p.button(at, (Part::Bubble, 0x101), accept, l.accept);
        p.button(at, (Part::Bubble, 0x102), decline, l.decline);
        if let Some(rect) = l.edit {
            p.button(at, (Part::Bubble, 0x103), "Edit", rect);
        }
        p.button(at, (Part::Bubble, 0x104), "Close", l.close);
    }
}
