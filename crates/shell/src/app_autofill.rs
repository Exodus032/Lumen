//! `App` glue for form autofill (`autofill.rs` holds the stores and the
//! list/bubble models): engine events (suggestion queries, submissions,
//! login forms), the suggestion list's keys and pointer, the "Save
//! password?" bubble under the omnibox key icon, drawing and automation.
//! A child module of `app`, so it sees `App`'s fields; `app.rs` only calls
//! the hooks below.
//!
//! Save flow (Chrome's provisional save): a submission with a credential
//! the store does not hold yet waits for that tab's navigation to commit
//! and finish loading; a login form of the same origin reported before the
//! load ends means the sign-in failed (no offer). Sign-ins done by script
//! without a navigation are judged by the engine and offered at once.

use crate::a11y::{Part, Parts};
use lumen_common::a11y::{Role, States};
use std::time::Instant;

use lumen_common::autofill::{
    AutofillCommand, AutofillEvent, AutofillQuery, Fill, LoginRole, Trigger,
};
use lumen_common::display::DisplayList;
use lumen_common::msg::{self, EngineCommand, EngineEvent, InputEvent, Modifiers, TabId};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::window::CursorIcon;

use super::{App, Hit, automation_enabled};
use crate::autofill::{
    BubbleAnswer, BubbleHit, BubbleLayout, Row, RowKind, SaveBubble, SaveFlow, SaveOffer,
    SuggestGeometry, SuggestInput, Suggestions, build_rows, now_secs, suggest_password,
};
use crate::automation::Suggestion;
use crate::chrome;
use crate::internal::SETTINGS_URL;
use crate::omnibox::{Edit, Omnibox};
use crate::tabs::OpenMode;

/// The window's autofill UI state.
#[derive(Debug, Default)]
pub(super) struct AutofillUi {
    list: Option<Suggestions>,
    /// A left press started on this list row (its release accepts).
    list_pressed: Option<usize>,
    bubble: Option<SaveBubble>,
    bubble_hover: Option<BubbleHit>,
    bubble_pressed: Option<BubbleHit>,
    /// The pointer is over the key icon.
    key_hover: bool,
    /// A press on the key icon (its release toggles the bubble).
    key_pressed: bool,
    /// Submitted credentials waiting for their navigation.
    saves: SaveFlow,
    /// The bubble's editable username.
    username: Omnibox,
    /// The username field has the keys.
    username_focused: bool,
    /// The bubble shows the password in clear.
    reveal: bool,
    /// The pointer is over the list.
    list_hover: bool,
    /// The list row the page previews.
    previewed: Option<usize>,
    /// The password made up for the field of this query.
    suggested: Option<(u64, String)>,
}

impl App {
    pub(super) fn active_tab(&self) -> Option<TabId> {
        self.tabs.active().map(|t| t.id())
    }

    /// The suggestion list, if it belongs to the active tab.
    fn shown_list(&self) -> Option<&Suggestions> {
        let active = self.active_tab()?;
        self.autofill.list.as_ref().filter(|l| l.tab == active)
    }

    /// The save bubble of the active tab.
    pub(super) fn shown_bubble(&self) -> Option<&SaveBubble> {
        let active = self.active_tab()?;
        self.autofill.bubble.as_ref().filter(|b| b.tab == active)
    }

    fn send_to(&self, tab: TabId, cmd: EngineCommand) {
        if let Some((engine, _)) = self.tabs.engine_of(tab) {
            let _ = engine.send(cmd);
        }
    }

    /// Close the suggestion list; whether one was open.
    pub(super) fn close_suggestions(&mut self) -> bool {
        self.autofill.list_pressed = None;
        let closed = self.autofill.list.take();
        if let Some(list) = &closed {
            self.preview_row(list, None);
            if automation_enabled() {
                eprintln!("lumen-suggestions-closed");
            }
            self.request_redraw();
        }
        closed.is_some()
    }

    /// Have the page draw what row `row` of `list` would fill in (`None`:
    /// its own values again).
    fn preview_row(&mut self, list: &Suggestions, row: Option<usize>) {
        if self.autofill.previewed == row {
            return;
        }
        self.autofill.previewed = row;
        self.send_to(
            list.tab,
            EngineCommand::Autofill(AutofillCommand::Preview {
                origin: list.origin.clone(),
                token: list.token,
                fill: row.and_then(|i| list.rows.get(i)?.fill()),
            }),
        );
    }

    /// The list's highlight or rows changed: preview the highlighted row.
    fn preview_highlight(&mut self) {
        if let Some(list) = self.autofill.list.take() {
            self.preview_row(&list, list.highlighted());
            self.autofill.list = Some(list);
        }
    }

    /// Engine events this module handles; `true` = consumed.
    pub(super) fn autofill_event(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        self.address_event(tab, event);
        match event {
            EngineEvent::Autofill(event) => {
                match event {
                    AutofillEvent::Query(query) => self.suggest(tab, query),
                    AutofillEvent::Hide => {
                        if self.autofill.list.as_ref().is_some_and(|l| l.tab == tab) {
                            self.close_suggestions();
                        }
                    }
                    AutofillEvent::Submitted(form) => {
                        self.autofill_stores
                            .entries
                            .record(&form.entries, now_secs());
                        self.address_submitted(tab, form);
                        // Incognito windows fill saved passwords but never
                        // write the profile: no save offers there.
                        let save = !self.incognito && self.settings.save_passwords;
                        if let Some(c) = form.credential.as_ref().filter(|_| save) {
                            let offer = self.autofill_stores.passwords.offer(
                                &form.origin,
                                &c.username,
                                &c.password,
                            );
                            self.autofill.saves.submitted(tab, &form.origin, c, offer);
                        }
                    }
                    AutofillEvent::ScriptLogin { origin, credential } => {
                        if !self.incognito && self.settings.save_passwords {
                            let offer = self.autofill_stores.passwords.offer(
                                origin,
                                &credential.username,
                                &credential.password,
                            );
                            if offer != SaveOffer::Nothing {
                                self.show_bubble(SaveBubble {
                                    tab,
                                    origin: origin.clone(),
                                    username: credential.username.clone(),
                                    password: credential.password.clone(),
                                    update: offer == SaveOffer::Update,
                                    open: true,
                                });
                            }
                        }
                    }
                    AutofillEvent::LoginForm { origin } => {
                        // The login form is back after the submission: the
                        // sign-in failed.
                        self.autofill.saves.login_form(tab, origin);
                        if let Some(one) = self
                            .autofill_stores
                            .passwords
                            .fill_on_load(origin, self.incognito)
                        {
                            if automation_enabled() {
                                eprintln!("lumen-autofill: filled {}", one.origin);
                            }
                            self.send_to(
                                tab,
                                EngineCommand::Autofill(AutofillCommand::FillLogin {
                                    origin: one.origin,
                                    username: one.username,
                                    password: one.password,
                                }),
                            );
                        }
                    }
                }
                true
            }
            EngineEvent::LoadStarted { .. } => {
                if self.autofill.list.as_ref().is_some_and(|l| l.tab == tab) {
                    self.close_suggestions();
                }
                false
            }
            EngineEvent::NavigationCommitted { .. } => {
                if self.autofill.bubble.as_ref().is_some_and(|b| b.tab == tab)
                    && !self.autofill.saves.has(tab)
                {
                    self.autofill.bubble = None;
                    self.request_redraw();
                }
                self.autofill.saves.committed(tab);
                false
            }
            EngineEvent::LoadFinished => {
                if let Some(bubble) = self.autofill.saves.load_finished(tab) {
                    self.show_bubble(bubble);
                }
                false
            }
            EngineEvent::LoadFailed { .. } => {
                self.autofill.saves.failed(tab);
                false
            }
            // The tab closed (or was discarded): its offer goes with it.
            EngineEvent::Exited => {
                self.autofill.saves.failed(tab);
                if self.autofill.bubble.as_ref().is_some_and(|b| b.tab == tab) {
                    self.autofill.bubble = None;
                    self.autofill.username_focused = false;
                    self.request_redraw();
                }
                false
            }
            _ => false,
        }
    }

    /// Once per event batch: a closed tab's credentials are not kept.
    /// Then an address waiting for its page (or for the password question to
    /// be answered) is asked about.
    pub(super) fn sweep_autofill(&mut self) {
        self.sweep_addresses();
        self.ask_address();
        let tabs = &self.tabs;
        self.autofill.saves.sweep(|t| tabs.has_tab(t));
        if self
            .autofill
            .bubble
            .as_ref()
            .is_some_and(|b| !tabs.has_tab(b.tab))
        {
            self.autofill.bubble = None;
            self.autofill.username_focused = false;
            self.request_redraw();
        }
        if self
            .autofill
            .list
            .as_ref()
            .is_some_and(|l| !self.tabs.has_tab(l.tab))
        {
            self.close_suggestions();
        }
    }

    /// A field of a save bubble takes the keys.
    pub(super) fn bubble_field_focused(&self) -> bool {
        self.password_field_focused() || self.address_field_focused()
    }

    fn password_field_focused(&self) -> bool {
        self.autofill.username_focused
            && !self.omnibox.is_focused()
            && self.shown_bubble().is_some_and(|b| b.open)
    }

    /// Committed text (IME, clipboard, automation) for the bubble's focused
    /// field; `true` = taken.
    pub(super) fn bubble_field_insert(&mut self, text: &str) -> bool {
        if self.address_insert(text) {
            return true;
        }
        if !self.password_field_focused() {
            return false;
        }
        self.autofill.username.insert(text, None);
        self.request_redraw();
        true
    }

    /// Open `bubble` (replacing any other offer) with its username in the
    /// editable field and the password hidden.
    fn show_bubble(&mut self, bubble: SaveBubble) {
        if automation_enabled() {
            eprintln!("{}", bubble.marker());
        }
        let mut field = Omnibox::new();
        field.focus(&bubble.username);
        field.end(false);
        self.autofill.username = field;
        self.autofill.username_focused = false;
        self.autofill.reveal = false;
        self.autofill.bubble = Some(bubble);
        self.autofill.bubble_hover = None;
        self.request_redraw();
    }

    /// Show, update or hide the list for `query` of `tab`.
    fn suggest(&mut self, tab: TabId, query: &AutofillQuery) {
        if self.active_tab() != Some(tab) {
            return;
        }
        let same = self
            .autofill
            .list
            .as_ref()
            .is_some_and(|l| l.tab == tab && l.token == query.token);
        // A refreshed datalist never reopens a list the user closed.
        if query.trigger == Trigger::Refresh && !same {
            return;
        }
        // "Save and fill addresses" off: such a field has its own entries.
        let plain;
        let query = if query.address.is_some() && !self.settings.save_addresses {
            plain = AutofillQuery {
                address: None,
                ..query.clone()
            };
            &plain
        } else {
            query
        };
        let mut rows = build_rows(query, &self.autofill_stores);
        if rows.is_empty()
            && query.login == Some(LoginRole::NewPassword)
            && query.trigger != Trigger::Typing
            && self.settings.save_passwords
            && !self.incognito
        {
            // (The same one for the field, however often it asks.)
            let known = self.autofill.suggested.take();
            let (_, password) = known
                .filter(|(token, _)| *token == query.token)
                .unwrap_or_else(|| (query.token, suggest_password()));
            self.autofill.suggested = Some((query.token, password.clone()));
            rows.push(Row {
                value: "Use suggested password".to_owned(),
                label: password,
                kind: RowKind::NewPassword,
            });
        }
        if rows.is_empty() {
            self.close_suggestions();
            return;
        }
        let before = self.autofill.list.as_ref().map(Suggestions::marker);
        // Other rows: the page shows its own values until one is
        // highlighted again.
        if let Some(list) = self.autofill.list.take() {
            self.preview_row(&list, None);
            self.autofill.list = Some(list);
        }
        match self.autofill.list.as_mut().filter(|_| same) {
            Some(list) => list.update(query, rows),
            None => {
                self.autofill.list = Some(Suggestions::new(tab, query, rows, Instant::now()));
            }
        }
        let list = self.autofill.list.as_ref().expect("just set");
        if automation_enabled() && before.as_ref() != Some(&list.marker()) {
            eprintln!("{}", list.marker());
        }
        self.preview_highlight();
        self.request_redraw();
    }

    /// Where the list is drawn (window CSS px).
    fn suggestions_geometry(&mut self) -> Option<SuggestGeometry> {
        let active = self.active_tab()?;
        let map = self.page_map();
        let window = self.window_rect();
        let page_top = self.page_top();
        let text = &*self.text;
        let list = self.autofill.list.as_mut().filter(|l| l.tab == active)?;
        let anchor = map.to_window(list.anchor);
        let content_w = chrome::suggestions_content_width(list, text);
        let area = Rect::new(window.x, page_top, window.width, window.max_y() - page_top);
        Some(list.place(anchor, area, content_w))
    }

    /// Fill row `row` of the open list.
    fn accept_suggestion(&mut self, row: usize) {
        let Some(list) = self.autofill.list.take() else {
            return;
        };
        self.autofill.list_pressed = None;
        if automation_enabled() {
            eprintln!("lumen-suggestions-closed");
        }
        self.request_redraw();
        let Some(r) = list.rows.get(row) else { return };
        let Some((value, fill)) = r.fill() else {
            self.preview_row(&list, None);
            let section = if r.kind == RowKind::ManagePasswords {
                "passwords"
            } else {
                "addresses"
            };
            if let Ok(url) = lumen_common::Url::parse(&format!("{SETTINGS_URL}#{section}")) {
                self.tabs
                    .open_tab(url, OpenMode::Foreground, None, Instant::now());
            }
            return;
        };
        // (Filling ends the page's preview.)
        self.autofill.previewed = None;
        if !self.incognito {
            match &fill {
                Fill::Credential { .. } => {
                    self.autofill_stores
                        .passwords
                        .touch(&list.origin, &r.value, now_secs());
                }
                Fill::Address(address) => {
                    self.autofill_stores.addresses.touch(address, now_secs());
                }
                Fill::Entry | Fill::Datalist | Fill::NewPassword => {}
            }
        }
        self.send_to(
            list.tab,
            EngineCommand::Autofill(AutofillCommand::Accept {
                origin: list.origin,
                token: list.token,
                value,
                fill,
            }),
        );
    }

    /// Forget entry row `row` (Shift+Delete).
    fn delete_suggestion(&mut self, row: usize) {
        let Some(list) = self.autofill.list.as_mut() else {
            return;
        };
        let Some(r) = list.rows.get(row) else { return };
        if r.kind != RowKind::Entry {
            return;
        }
        self.autofill_stores.entries.remove(&list.name, &r.value);
        if list.remove_row(row) {
            if automation_enabled() {
                eprintln!("{}", list.marker());
            }
            // The highlight now names another value.
            let list = self.autofill.list.take().expect("still open");
            self.preview_row(&list, None);
            self.autofill.list = Some(list);
            self.preview_highlight();
            self.request_redraw();
        } else {
            self.close_suggestions();
        }
    }

    /// A key for the page while the list may be shown; `true` = consumed
    /// (the page does not get it).
    pub(super) fn autofill_key(&mut self, key: &msg::Key, m: Modifiers) -> bool {
        if self.address_key(key, m) || self.bubble_field_key(key, m) {
            return true;
        }
        let active = self.active_tab();
        let Some(list) = self
            .autofill
            .list
            .as_mut()
            .filter(|l| Some(l.tab) == active)
        else {
            return false;
        };
        match list.key(key, m, Instant::now()) {
            SuggestInput::Pass => false,
            SuggestInput::Changed => {
                self.preview_highlight();
                self.request_page_redraw();
                true
            }
            SuggestInput::Accept { row, pass } => {
                self.accept_suggestion(row);
                !pass
            }
            SuggestInput::TooEarly { pass } => !pass,
            SuggestInput::Hide { pass } => {
                self.close_suggestions();
                !pass
            }
            SuggestInput::Delete(row) => {
                self.delete_suggestion(row);
                true
            }
        }
    }

    /// Keys for the bubble's username field while it has focus: editing,
    /// Enter saves, Escape collapses the bubble; nothing reaches the page.
    fn bubble_field_key(&mut self, key: &msg::Key, m: Modifiers) -> bool {
        if !self.password_field_focused() {
            return false;
        }
        match key {
            msg::Key::Named(msg::NamedKey::Enter) => {
                self.answer_bubble(BubbleAnswer::Save);
            }
            msg::Key::Named(msg::NamedKey::Escape) => {
                self.answer_bubble(BubbleAnswer::Dismiss);
            }
            msg::Key::Named(msg::NamedKey::Tab) => {
                self.autofill.username_focused = false;
            }
            _ => {
                let text = match key {
                    msg::Key::Character(c) if !(m.ctrl || m.alt || m.meta) => Some(c.to_string()),
                    _ => None,
                };
                match self
                    .autofill
                    .username
                    .edit_key(*key, m, text.as_deref(), None)
                {
                    Edit::Copy(s) => crate::clipboard::copy(&s),
                    Edit::Paste => self.paste(),
                    Edit::Handled | Edit::Unhandled => {}
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Key icon rect in the omnibox (left of the star), while the active
    /// tab has a save offer.
    fn key_icon_rect(&self) -> Option<Rect> {
        self.shown_bubble()?;
        Some(self.layout().offer(1))
    }

    fn bubble_layout(&self) -> Option<BubbleLayout> {
        let bubble = self.shown_bubble().filter(|b| b.open)?;
        let icon = self.key_icon_rect()?;
        let (primary, secondary) = bubble.buttons();
        let measure = |s: &str| self.text.shape(s, &self.fonts.omnibox).width.ceil();
        Some(BubbleLayout::new(
            icon,
            self.layout().width,
            measure(primary),
            measure(secondary),
        ))
    }

    /// Overlays to draw (window CSS px): the key icon, the bubble, the list.
    pub(super) fn autofill_overlays(&mut self) -> Vec<(DisplayList, Rect)> {
        let mut out = Vec::new();
        if let Some(icon) = self.key_icon_rect() {
            let open = self.shown_bubble().is_some_and(|b| b.open);
            out.push((
                chrome::build_key_icon(icon, open, self.autofill.key_hover, &self.theme),
                icon,
            ));
        }
        self.address_overlays(&mut out);
        if let (Some(layout), Some(bubble)) = (self.bubble_layout(), self.shown_bubble()) {
            out.push((
                chrome::build_password_bubble(
                    bubble,
                    &layout,
                    &self.autofill.username,
                    self.autofill.username_focused,
                    self.autofill.reveal,
                    self.autofill.bubble_hover,
                    &*self.text,
                    &self.theme,
                    &self.fonts,
                ),
                layout.rect,
            ));
        }
        if let Some(g) = self.suggestions_geometry()
            && let Some(list) = self.shown_list()
        {
            out.push((
                chrome::build_suggestions(list, &g, &*self.text, &self.theme),
                g.rect,
            ));
        }
        self.suggest_overlay(&mut out);
        out
    }

    /// A pointer move; `true` when the list, bubble or key icon takes it.
    pub(super) fn autofill_pointer(&mut self, p: Point) -> bool {
        if self.page_pressed {
            return false;
        }
        let listed = self.suggest_pointer(p);
        let key_hover = !listed && self.key_icon_rect().is_some_and(|r| r.contains(p));
        if key_hover != self.autofill.key_hover {
            self.autofill.key_hover = key_hover;
            self.request_redraw();
        }
        let bubble_hit = self.bubble_layout().and_then(|l| l.hit(p));
        if bubble_hit != self.autofill.bubble_hover {
            self.autofill.bubble_hover = bubble_hit;
            self.request_redraw();
        }
        let address = self.address_pointer(p);
        let mut taken = listed || key_hover || bubble_hit.is_some() || address.is_some();
        if let Some(g) = self.suggestions_geometry() {
            let over = !taken && g.rect.contains(p);
            // Off the list no row is previewed (the highlight stays for the
            // keys), as in Chrome.
            let row = Suggestions::row_at(&g, p).filter(|_| over);
            if over {
                taken = true;
                if let Some(list) = self.autofill.list.as_mut()
                    && list.hover(row)
                {
                    self.request_page_redraw();
                }
            }
            if (over || self.autofill.list_hover)
                && let Some(list) = self.autofill.list.take()
            {
                self.preview_row(&list, row);
                self.autofill.list = Some(list);
            }
            self.autofill.list_hover = over;
        }
        if !taken {
            return false;
        }
        if self.pointer_in_page {
            self.pointer_in_page = false;
            self.tabs.send_input(InputEvent::MouseLeave);
        }
        if self.hover != Hit::None {
            self.hover = Hit::None;
            self.request_redraw();
        }
        self.set_cursor(
            if bubble_hit == Some(BubbleHit::Username) || address == Some(true) {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            },
        );
        true
    }

    /// A mouse button; `true` = consumed. Presses outside the list close
    /// it and outside the bubble collapse it to the key icon (the press
    /// still acts); rows, buttons and the icon act on release over the
    /// part they were pressed on.
    pub(super) fn autofill_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let Some(p) = self.pointer else { return false };
        let left = button == MouseButton::Left;
        if state == ElementState::Released {
            if self.suggest_release(button) || self.address_release(button) {
                return true;
            }
            if std::mem::take(&mut self.autofill.key_pressed) {
                if left
                    && self.key_icon_rect().is_some_and(|r| r.contains(p))
                    && let Some(b) = self.autofill.bubble.as_mut()
                {
                    b.open = !b.open;
                    if b.open {
                        self.fold_address();
                    }
                    self.request_redraw();
                }
                return true;
            }
            if let Some(pressed) = self.autofill.bubble_pressed.take() {
                let over = self.bubble_layout().and_then(|l| l.hit(p));
                if left && over == Some(pressed) {
                    match pressed {
                        BubbleHit::Primary => self.answer_bubble(BubbleAnswer::Save),
                        BubbleHit::Secondary => self.answer_bubble(BubbleAnswer::Never),
                        BubbleHit::Close => self.answer_bubble(BubbleAnswer::Dismiss),
                        BubbleHit::Reveal => {
                            self.autofill.reveal = !self.autofill.reveal;
                            self.request_redraw();
                            false
                        }
                        BubbleHit::Username | BubbleHit::Body => false,
                    };
                }
                return true;
            }
            if let Some(row) = self.autofill.list_pressed.take() {
                let over = self
                    .suggestions_geometry()
                    .and_then(|g| Suggestions::row_at(&g, p));
                if left && over == Some(row) {
                    self.accept_suggestion(row);
                }
                return true;
            }
            return false;
        }
        if self.suggest_press(button) {
            return true;
        }
        if self.key_icon_rect().is_some_and(|r| r.contains(p)) {
            self.autofill.key_pressed = true;
            return true;
        }
        if let Some((layout, hit)) = self.bubble_layout().and_then(|l| Some((l, l.hit(p)?))) {
            // A press in the username field focuses it at the pointer.
            let field = hit == BubbleHit::Username && left;
            if field {
                let area = chrome::bubble_field_area(&layout);
                let shaped = self
                    .text
                    .shape(self.autofill.username.text(), &self.fonts.omnibox);
                let shift =
                    chrome::omnibox_shift(&shaped, self.autofill.username.caret(), area.width);
                let offset = crate::omnibox::offset_at_x(
                    &shaped,
                    self.autofill.username.text(),
                    p.x - area.x + shift,
                );
                self.autofill
                    .username
                    .move_to(offset, self.modifiers().shift);
                self.omnibox.blur();
                self.find_focus = false;
            }
            if field != self.autofill.username_focused || field {
                self.autofill.username_focused = field;
                self.request_redraw();
            }
            self.autofill.bubble_pressed = Some(hit);
            return true;
        }
        self.autofill.username_focused = false;
        if self.address_press(button) {
            return true;
        }
        if let Some(g) = self.suggestions_geometry() {
            if g.rect.contains(p) {
                self.autofill.list_pressed = self
                    .autofill
                    .list
                    .as_ref()
                    .and_then(|l| l.press(&g, p, Instant::now()));
                return true;
            }
            self.close_suggestions();
        }
        if self.shown_bubble().is_some_and(|b| b.open) {
            self.answer_bubble(BubbleAnswer::Dismiss);
        }
        false
    }

    /// A wheel turn; `true` when the list took it (over it). Scrolling
    /// elsewhere closes the list, as Chrome.
    pub(super) fn autofill_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some(g) = self.suggestions_geometry() else {
            return false;
        };
        if self.pointer.is_some_and(|p| g.rect.contains(p)) {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, y) => (-y * 3.0).round() as isize,
                MouseScrollDelta::PixelDelta(p) => {
                    (-p.y / self.scale / f64::from(crate::autofill::ROW_H)).round() as isize
                }
            };
            if let Some(list) = self.autofill.list.as_mut()
                && list.scroll(rows)
            {
                self.request_page_redraw();
            }
            return true;
        }
        self.close_suggestions();
        false
    }

    /// Answer the active tab's save bubble; `false` when none is shown.
    pub(super) fn answer_bubble(&mut self, answer: BubbleAnswer) -> bool {
        let Some(active) = self.active_tab() else {
            return false;
        };
        self.request_redraw();
        self.autofill.bubble_hover = None;
        let Some(bubble) = self.autofill.bubble.as_mut().filter(|b| b.tab == active) else {
            return false;
        };
        let store = &self.autofill_stores.passwords;
        let result = match answer {
            BubbleAnswer::Dismiss => {
                bubble.open = false;
                self.autofill.username_focused = false;
                self.autofill.reveal = false;
                "dismissed"
            }
            BubbleAnswer::Save => {
                // The (possibly edited) username of the bubble's field.
                let username = self.autofill.username.text().trim();
                store.save(&bubble.origin, username, &bubble.password, now_secs());
                self.autofill.bubble = None;
                self.autofill.username_focused = false;
                "saved"
            }
            BubbleAnswer::Never => {
                // "Not now" on an update offer only drops it.
                if !bubble.update {
                    store.add_never(&bubble.origin);
                }
                self.autofill.bubble = None;
                self.autofill.username_focused = false;
                "never"
            }
        };
        if automation_enabled() {
            eprintln!("lumen-password-bubble: {result}");
        }
        true
    }

    /// Automation `suggest <N>|<value>`.
    pub(super) fn automation_suggest(&mut self, pick: Suggestion) {
        let row = self.shown_list().and_then(|l| match &pick {
            Suggestion::Index(i) => (*i < l.rows.len()).then_some(*i),
            Suggestion::Value(v) => l.rows.iter().position(|r| r.value == *v),
        });
        match row {
            Some(row) => self.accept_suggestion(row),
            None => eprintln!("lumen-automation: no such suggestion"),
        }
    }

    /// Automation `suggest-delete <N>`.
    pub(super) fn automation_suggest_delete(&mut self, row: usize) {
        if self.shown_list().is_some_and(|l| row < l.rows.len()) {
            self.delete_suggestion(row);
        } else {
            eprintln!("lumen-automation: no such suggestion");
        }
    }

    /// Automation `password-username <text>`: the user retypes the
    /// bubble's username.
    pub(super) fn automation_password_username(&mut self, text: &str) {
        if !self.shown_bubble().is_some_and(|b| b.open) {
            eprintln!("lumen-automation: no password bubble");
            return;
        }
        self.autofill.username.focus(text);
        self.autofill.username.end(false);
        self.autofill.username_focused = true;
        self.omnibox.blur();
        self.request_redraw();
    }

    /// Automation `password-reveal`: the Show/Hide toggle.
    pub(super) fn automation_password_reveal(&mut self) {
        if !self.shown_bubble().is_some_and(|b| b.open) {
            eprintln!("lumen-automation: no password bubble");
            return;
        }
        self.autofill.reveal = !self.autofill.reveal;
        eprintln!(
            "lumen-password-bubble: {}",
            if self.autofill.reveal {
                "shown"
            } else {
                "hidden"
            }
        );
        self.request_redraw();
    }

    /// Automation `password save|never|dismiss`.
    pub(super) fn automation_password(&mut self, answer: BubbleAnswer) {
        if !self.answer_bubble(answer) {
            eprintln!("lumen-automation: no password bubble");
        }
    }

    /// The list and the bubbles for assistive technology.
    pub(super) fn autofill_parts(&mut self, p: &mut Parts) {
        self.address_parts(p);
        if let (Some(l), Some(bubble)) = (self.bubble_layout(), self.shown_bubble()) {
            let at = p.add(0, (Part::Bubble, 0), Role::Dialog, bubble.title(), l.rect);
            let user = &self.autofill.username;
            let focused = self.autofill.username_focused;
            let which = (Part::Bubble, 1);
            p.field(at, which, "Username", user, focused, l.user_value);
            let reveal = match self.autofill.reveal {
                true => "Hide password",
                false => "Show password",
            };
            p.button(at, (Part::Bubble, 2), reveal, l.reveal);
            let (primary, secondary) = bubble.buttons();
            p.button(at, (Part::Bubble, 3), primary, l.primary);
            p.button(at, (Part::Bubble, 4), secondary, l.secondary);
            p.button(at, (Part::Bubble, 5), "Close", l.close);
        }
        if let Some(g) = self.suggestions_geometry()
            && let Some(list) = &self.autofill.list
        {
            let at = p.add(0, (Part::List, 0x100), Role::ListBox, "Suggestions", g.rect);
            for &(i, rect) in &g.rows {
                let row = &list.rows[i];
                let name = match row.label.is_empty() {
                    true => row.value.clone(),
                    false => format!("{}, {}", row.value, row.label),
                };
                let at = p.add(at, (Part::List, 0x101 + i), Role::Option, name, rect);
                let chosen = list.highlighted() == Some(i);
                let states = &mut p.node(at).states;
                states.set(States::CLICKABLE, true);
                states.set(States::SELECTED, chosen);
                if chosen {
                    p.focus(at);
                }
            }
        }
    }
}
