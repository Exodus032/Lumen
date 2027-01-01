//! What was open: the tabs of the last time at startup, what is written down
//! while Lumen runs, and the offer to open it again when Lumen did not end
//! properly. (The files are in `settings`.)

use crate::a11y::{Part, Parts};
use lumen_common::a11y::Role;
use std::time::Instant;

use lumen_common::display::DisplayList;
use lumen_common::msg::TabId;
use lumen_common::web_storage::SessionStorage;
use lumen_common::{Point, Rect, Url};
use winit::event::{ElementState, MouseButton};
use winit::window::CursorIcon;

use super::app_windows::WindowRequest;
use super::{App, automation_enabled};
use crate::chrome;
use crate::discard::Live;
use crate::permissions::PromptHit;
use crate::settings::{SavedSession, SavedStorage, SavedTab, SavedWindows, Startup};

/// "Restore pages?" in the window that starts after a crash.
#[derive(Debug, Default)]
pub(super) struct RestoreUi {
    offer: Option<SavedWindows>,
    hover: Option<PromptHit>,
    pressed: Option<PromptHit>,
}

const TITLE: &str = "Restore pages?";
const TEXT: &str = "Lumen didn\u{2019}t shut down correctly.";
const BUTTON: &str = "Restore";

/// Where its parts are: the whole, the title, the text, the close mark, the
/// button.
struct RestoreLayout {
    rect: Rect,
    title: Rect,
    text: Rect,
    close: Rect,
    button: Rect,
}

impl RestoreLayout {
    fn hit(&self, p: Point) -> Option<PromptHit> {
        Some(match p {
            p if self.close.contains(p) => PromptHit::Close,
            p if self.button.contains(p) => PromptHit::Button(0),
            p if self.rect.contains(p) => PromptHit::Bubble,
            _ => return None,
        })
    }
}

impl App {
    /// Open the startup tabs when the command line names none
    /// (`Settings::startup`); `false` = nothing opened (one new tab).
    /// `unfinished`: Lumen did not end properly, and these are offered.
    pub(super) fn open_startup_tabs(&mut self, now: Instant) -> bool {
        let storages = SavedStorage::default_path().map(|p| SavedStorage::take(&p));
        let mut storages = storages.unwrap_or_default();
        if self.settings.startup != Startup::Continue {
            storages.clear();
        }
        let last = self.last_windows.take().unwrap_or_default();
        match self.settings.startup {
            Startup::NewTab => false,
            Startup::Pages => {
                let pages = self.settings.startup_pages.iter();
                let urls = pages.filter_map(|u| Url::parse(u).ok());
                let tabs: Vec<_> = urls.map(SavedTab::of_user).collect();
                if tabs.is_empty() {
                    return false;
                }
                let session = SavedSession {
                    tabs,
                    ..SavedSession::default()
                };
                self.open_session(session, storages, now);
                true
            }
            // (What brought it down could do so again.)
            Startup::Continue if self.restore.offer.is_some() => false,
            Startup::Continue => self.open_windows(last.windows, storages, now),
        }
    }

    /// Look at what was open the last time, before anything is written over
    /// it.
    pub(super) fn read_last_session(&mut self) {
        let last = self.sessions.borrow_mut().begin();
        if last.running && last.worth_restoring() {
            if automation_enabled() {
                eprintln!("lumen-restore: offered {}", last.windows.len());
            }
            self.restore.offer = Some(last);
        } else {
            self.last_windows = Some(last);
        }
    }

    /// The first of `windows` here, a new window for each of the others.
    fn open_windows(
        &mut self,
        windows: Vec<SavedSession>,
        mut storages: Vec<SessionStorage>,
        now: Instant,
    ) -> bool {
        let tabs: usize = windows.iter().map(|w| w.tabs.len()).sum();
        if storages.len() != tabs {
            storages.clear();
        }
        let mut windows = windows.into_iter();
        let mut own = |session: &SavedSession| {
            let rest = storages.split_off(session.tabs.len().min(storages.len()));
            std::mem::replace(&mut storages, rest)
        };
        let Some(first) = windows.next() else {
            return false;
        };
        let here = own(&first);
        self.open_session(first, here, now);
        for session in windows {
            let storages = own(&session);
            self.requests
                .push(WindowRequest::Restore { session, storages });
        }
        true
    }

    /// Open `session` here. Only its active tab loads now: with the
    /// live-engine cap at one, background tabs stay unloaded snapshots until
    /// activated.
    pub(super) fn open_session(
        &mut self,
        session: SavedSession,
        storages: Vec<SessionStorage>,
        now: Instant,
    ) {
        let (live, timeout) = self.settings.discard_policy();
        self.tabs.set_discard_policy(Live::AtMost(1), timeout);
        self.tabs.open_session(session, storages, now);
        self.tabs.set_discard_policy(live, timeout);
    }

    /// The tabs open here, as they are written down.
    pub(super) fn saved_session(&self) -> SavedSession {
        self.tabs.saved()
    }

    /// The offer was answered: open what was open, or leave it.
    pub(super) fn answer_restore(&mut self, restore: bool) {
        let Some(last) = self.restore.offer.take() else {
            return;
        };
        self.restore.hover = None;
        self.request_redraw();
        if !restore {
            return;
        }
        // The new-tab page it is offered on makes room.
        let blank = self.only_blank();
        if self.open_windows(last.windows, Vec::new(), Instant::now())
            && let Some(blank) = blank
        {
            self.make_room(blank);
        }
    }

    /// The new-tab page that is all there is in this window.
    fn only_blank(&self) -> Option<TabId> {
        match self.tabs.tabs() {
            [only] if only.is_untouched() => Some(only.id()),
            _ => None,
        }
    }

    fn make_room(&mut self, blank: TabId) {
        self.tabs.discard_blank(blank, Instant::now());
        self.omnibox.blur();
    }

    /// Open an earlier session again, each of its windows as one (or only its
    /// window number `only`). Their tabs sleep until they are used.
    pub(super) fn restore_backup(&mut self, id: &str, only: Option<usize>) {
        if self.incognito {
            return;
        }
        let backups = self.sessions.borrow().list();
        let Some(backup) = backups.into_iter().find(|b| b.id == id) else {
            self.show_message("That session is no longer there");
            return;
        };
        let mut windows = backup.saved.windows;
        if let Some(n) = only {
            windows = windows.into_iter().skip(n).take(1).collect();
        }
        if automation_enabled() {
            let tabs: usize = windows.iter().map(|w| w.tabs.len()).sum();
            eprintln!("lumen-restore: {} windows {tabs} tabs", windows.len());
        }
        if let Some(blank) = self.only_blank() {
            if self.open_windows(windows, Vec::new(), Instant::now()) {
                self.make_room(blank);
            }
        } else {
            let storages = Vec::new;
            self.requests
                .extend(windows.into_iter().map(|session| WindowRequest::Restore {
                    session,
                    storages: storages(),
                }));
        }
        self.request_redraw();
    }

    /// The history since `from` (Unix seconds) was cleared: no tab, window or
    /// session of then comes back.
    pub(super) fn forget_sessions(&mut self, from: u64) {
        self.closed_cleared = true;
        self.forget_closed();
        if !self.incognito {
            self.closed_windows.borrow_mut().clear();
            self.sessions.borrow_mut().forget(from);
        }
    }

    pub(super) fn forget_closed(&mut self) {
        self.tabs.forget_closed();
        // (What a crash left is a session before this one.)
        if self.restore.offer.take().is_some() {
            self.request_redraw();
        }
    }

    fn restore_layout(&self) -> Option<RestoreLayout> {
        self.restore.offer.as_ref()?;
        const PAD: f32 = 16.0;
        let layout = self.layout();
        let measure = |s: &str| self.text.shape(s, &self.fonts.omnibox).width.ceil();
        let w = (measure(TEXT) + 2.0 * PAD).max(300.0);
        let button_w = measure(BUTTON) + 32.0;
        let x = (layout.width - w - 8.0).max(0.0);
        let y = (layout.omnibox.max_y() + 8.0).round();
        let title = Rect::new(x + PAD, y + PAD, w - 2.0 * PAD - 28.0, 20.0);
        let text = Rect::new(x + PAD, title.max_y() + 8.0, w - 2.0 * PAD, 20.0);
        let button = Rect::new(x + w - PAD - button_w, text.max_y() + 16.0, button_w, 32.0);
        Some(RestoreLayout {
            rect: Rect::new(x, y, w, button.max_y() + PAD - y),
            title,
            text,
            close: Rect::new(x + w - 12.0 - 24.0, y + 12.0, 24.0, 24.0),
            button,
        })
    }

    pub(super) fn restore_overlay(&self) -> Option<(DisplayList, Rect)> {
        let layout = self.restore_layout()?;
        let list = chrome::build_question(
            layout.rect,
            (TITLE, layout.title),
            layout.close,
            &[(TEXT, layout.text)],
            &[(BUTTON, layout.button)],
            self.restore.hover,
            &*self.text,
            &self.theme,
            &self.fonts,
        );
        Some((list, layout.rect))
    }

    pub(super) fn restore_pointer(&mut self, p: Point) -> bool {
        let hit = self.restore_layout().and_then(|l| l.hit(p));
        if hit != self.restore.hover {
            self.restore.hover = hit;
            self.request_redraw();
        }
        if hit.is_some() {
            self.set_cursor(CursorIcon::Default);
        }
        hit.is_some()
    }

    pub(super) fn restore_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        let over = self
            .restore_layout()
            .zip(self.pointer)
            .and_then(|(l, p)| l.hit(p));
        if state == ElementState::Pressed {
            self.restore.pressed = over;
            return over.is_some();
        }
        let Some(pressed) = self.restore.pressed.take() else {
            return false;
        };
        if button == MouseButton::Left && over == Some(pressed) {
            match pressed {
                PromptHit::Close => self.answer_restore(false),
                PromptHit::Button(_) => self.answer_restore(true),
                PromptHit::Bubble => {}
            }
        }
        true
    }

    /// The question for assistive technology.
    pub(super) fn restore_parts(&self, p: &mut Parts) {
        let Some(l) = self.restore_layout() else {
            return;
        };
        let at = p.dialog(Part::Prompt, TITLE, l.rect);
        p.add(at, (Part::Prompt, 0x10), Role::Text, TEXT, l.text);
        p.button(at, (Part::Prompt, 1), BUTTON, l.button);
        p.button(at, (Part::Prompt, 0x20), "Close", l.close);
    }
}
