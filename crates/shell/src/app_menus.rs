//! `App` glue for the browser's own menus (`menus.rs` says what is in them):
//! the toolbar's, a tab's, the omnibox's and the site information. They open
//! as the page's context menu does and share its input. A child module of
//! `app`.

use std::time::Instant;

use lumen_common::msg::{self, Disposition, DownloadRequest, EngineEvent, TabId};
use lumen_common::net::{Client, Initiator};
use lumen_common::permissions::{PermissionName, switch_key};
use lumen_common::{Point, Rect, Url};
use winit::window::CursorIcon;

use super::{App, Hit, WindowRequest, automation_enabled};
use crate::chrome;
use crate::context_menu::{ContextMenu, MenuAction, MenuEntry, TabAction};
use crate::internal::SETTINGS_URL;
use crate::keys::Action;
use crate::menus;
use crate::omnibox::{self, NEW_TAB_URL};
use crate::tabs::{OpenMode, Tab};

/// How the page of `tab` came here: one the user went on to in spite of its
/// certificate is not secure.
pub(super) fn connection(fetcher: &lumen_net::NetFetcher, tab: &Tab) -> menus::Connection {
    let url = tab.url();
    let shown = url.host_str().and_then(|h| fetcher.certificate(h));
    match menus::Connection::of(url) {
        _ if tab.failed() => menus::Connection::Failed,
        menus::Connection::Secure
            if tab.shows_insecure() || shown.is_some_and(|c| c.problem.is_some()) =>
        {
            menus::Connection::NotSecure
        }
        connection => connection,
    }
}

impl App {
    /// Show `entries` at `at`.
    pub(super) fn open_menu(&mut self, entries: Vec<MenuEntry>, at: Point) {
        self.tabs.close_popup();
        self.close_suggestions();
        let width = chrome::context_menu_width(&entries, &*self.text, &self.fonts.omnibox);
        let menu = ContextMenu::new(entries, at, width);
        if automation_enabled() {
            eprintln!("lumen-context-menu: {}", menu.summary());
        }
        self.context_menu = Some(menu);
        self.menu_pressed = false;
        self.hover = Hit::None;
        self.set_cursor(CursorIcon::Default);
        self.request_redraw();
    }

    /// Below `button`: from its left edge or up to its right one.
    fn open_menu_below(&mut self, entries: Vec<MenuEntry>, button: Rect, right: bool) {
        let width = chrome::context_menu_width(&entries, &*self.text, &self.fonts.omnibox);
        let x = if right {
            button.max_x() - width
        } else {
            button.x
        };
        self.open_menu(entries, Point::new(x, button.max_y() + 4.0));
    }

    /// The toolbar's menu button; also Alt+F.
    pub(super) fn open_app_menu(&mut self) {
        let web = self
            .tabs
            .active()
            .is_some_and(|t| omnibox::view_source_url(t.url()).is_some());
        let entries = menus::app(web, self.can_reopen());
        self.open_menu_below(entries, self.layout().menu, true);
    }

    /// "Recently closed…" of that menu: what can be opened again, in its place.
    fn open_closed_menu(&mut self) {
        let tabs: Vec<_> = self.tabs.closed_tabs().collect();
        let tabs: Vec<_> = tabs
            .into_iter()
            .map(|t| (t.title().to_owned(), t.at))
            .collect();
        let (mut windows, mut sessions) = (Vec::new(), Vec::new());
        if !self.incognito {
            let closed = self.closed_windows.borrow();
            windows.extend(closed.iter().rev().map(|w| {
                let title = w.active().map_or("", |t| t.title());
                (title.to_owned(), w.tabs().len(), w.at)
            }));
            sessions = self.sessions.borrow().list();
        }
        let (now, offset) = (crate::autofill::now_secs(), crate::sys::local_utc_offset());
        let entries = menus::recently_closed(&tabs, &windows, &sessions, now, offset);
        self.open_menu_below(entries, self.layout().menu, true);
    }

    /// The warning about a certificate was answered: `proceed` with what it
    /// is for, else back to where the user was.
    pub(super) fn certificate_answer(&mut self, tab: TabId, proceed: Option<(&str, [u8; 32])>) {
        if self.active_tab() != Some(tab) {
            return;
        }
        match proceed {
            Some((host, fingerprint)) => {
                self.fetcher.allow_certificate(host, fingerprint);
                self.run_action(Action::Reload);
            }
            None if self.tabs.active().is_some_and(|t| t.can_go_back()) => {
                self.run_action(Action::Back)
            }
            None => {
                self.tabs
                    .navigate(Url::parse(NEW_TAB_URL).expect("static URL"));
                self.request_redraw();
            }
        }
    }

    /// Whether Ctrl+Shift+T has a tab or window to open.
    fn can_reopen(&self) -> bool {
        self.tabs.can_reopen() || (!self.incognito && !self.closed_windows.borrow().is_empty())
    }

    /// The icon in front of the address: what is known about the site.
    pub(super) fn open_site_info(&mut self) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let url = tab.url().clone();
        let connection = connection(&self.fetcher, tab);
        let answered = tab.cookies_rejected();
        if url.as_str() == NEW_TAB_URL {
            self.focus_omnibox();
            return;
        }
        let origin = switch_key(&url);
        let decisions: Vec<_> = self
            .script
            .as_ref()
            .zip(origin.as_deref())
            .and_then(|(s, origin)| {
                let row = s.permissions().sites();
                row.into_iter().find(|row| row.origin == origin)
            })
            .map(|row| row.permissions)
            .unwrap_or_default()
            .into_iter()
            .filter(|&(name, _, automatic)| !automatic && !name.is_switch())
            .map(|(name, setting, _)| (name, setting))
            .collect();
        let usual = self.prefs.get();
        let store = self.script.as_ref().filter(|_| origin.is_some());
        let switches: Vec<_> = store
            .into_iter()
            .flat_map(|script| {
                PermissionName::SWITCHES
                    .iter()
                    .map(move |&name| (script, name))
            })
            .map(|(script, name)| {
                let usual = match name {
                    PermissionName::Ads => usual.block_ads,
                    PermissionName::DarkPages => usual.dark_pages,
                    _ => usual.answer_cookie_windows,
                };
                let on = script.permissions().switched(&url, name, usual);
                let mut switch = menus::Switch::new(name, on, usual);
                if name == PermissionName::Ads && on {
                    switch.news = Some(self.ads_news(&url));
                }
                if name == PermissionName::CookieWindows && answered {
                    switch.news = Some("Cookie window answered: rejected".to_owned());
                }
                switch
            })
            .collect();
        let entries = menus::site(&url, connection, origin.as_deref(), &decisions, &switches);
        self.open_menu_below(entries, self.layout().site_icon(), false);
    }

    /// What the blocker did on the page at `url`.
    fn ads_news(&self, url: &Url) -> String {
        let here = self.fetcher.blocker().is_some_and(|b| b.list().is_some());
        match self.fetcher.blocked_on(url) {
            _ if !here => "Filter lists are not here yet".to_owned(),
            0 => "No ads or trackers on this page".to_owned(),
            1 => "1 request blocked on this page".to_owned(),
            n => format!("{n} requests blocked on this page"),
        }
    }

    /// Whether `event` of `tab` is a window with an advert: it is not opened,
    /// or closed again if it began empty.
    pub(super) fn blocks_popup(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        let web = |url: &Url| matches!(url.scheme(), "http" | "https");
        let url = match event {
            EngineEvent::OpenPopup { url, window, .. } if !url.as_ref().is_some_and(web) => {
                let opener = self.tabs.tabs().iter().find(|t| t.id() == tab);
                if let Some(opener) = opener.map(|t| t.url().clone()) {
                    self.empty_windows.retain(|(t, _)| self.tabs.has_tab(*t));
                    self.empty_windows.push((window.tab, opener));
                }
                return false;
            }
            EngineEvent::LoadStarted { url }
            | EngineEvent::OpenUrl {
                url,
                disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
                ..
            } if web(url) => {
                let Some(i) = self.empty_windows.iter().position(|(t, _)| *t == tab) else {
                    return false;
                };
                let (_, opener) = self.empty_windows.swap_remove(i);
                let blocked = self.fetcher.blocks_popup(url, &opener);
                if blocked && let Some(i) = self.tabs.tabs().iter().position(|t| t.id() == tab) {
                    if automation_enabled() {
                        eprintln!("lumen-blocked-popup: {url}");
                    }
                    self.close_tab(i);
                }
                return blocked;
            }
            EngineEvent::OpenPopup { url: Some(url), .. } => url,
            EngineEvent::OpenUrl {
                url,
                disposition: Disposition::NewForegroundTab,
                initiator: Initiator::Origin(_),
                ..
            } => url,
            _ => return false,
        };
        let opener = self.tabs.tabs().iter().find(|t| t.id() == tab);
        let blocked = opener.is_some_and(|t| self.fetcher.blocks_popup(url, t.url()));
        if blocked && automation_enabled() {
            eprintln!("lumen-blocked-popup: {url}");
        }
        blocked
    }

    /// A right click on the browser's own parts at `p`.
    pub(super) fn chrome_menu(&mut self, hit: Hit, p: Point) {
        match hit {
            Hit::Tab(i) | Hit::CloseTab(i) => {
                if i >= self.tabs.tabs().len() {
                    return;
                }
                let groups = self.tabs.groups().len();
                let entries = menus::tab(self.tabs.tabs(), i, groups, self.can_reopen());
                self.open_menu(entries, p);
            }
            Hit::Group(i) => {
                if let Some(id) = self.group_at(i) {
                    self.open_group_menu(id, p);
                }
            }
            Hit::Omnibox => {
                if !self.omnibox.is_focused() {
                    self.focus_omnibox();
                }
                let entries = menus::omnibox(!self.omnibox.selection().is_empty());
                self.open_menu(entries, p);
            }
            _ => {}
        }
    }

    /// Run an item only the browser's menus and links have.
    pub(super) fn run_menu_action(&mut self, action: MenuAction) {
        let now = Instant::now();
        match action {
            MenuAction::Run(action) => self.run_action(action),
            MenuAction::OpenSettings => self.open_settings(),
            MenuAction::RecentlyClosed => self.open_closed_menu(),
            MenuAction::ReopenTab(n) => {
                if self.tabs.reopen_closed_at(n, now) {
                    self.omnibox.blur();
                    self.find_focus = false;
                    self.request_redraw();
                }
            }
            MenuAction::ReopenWindow(n) => {
                let mut closed = self.closed_windows.borrow_mut();
                if let Some(at) = closed.len().checked_sub(n + 1) {
                    let window = closed.remove(at);
                    self.requests.push(WindowRequest::Reopen(window));
                }
            }
            MenuAction::RestoreSession(id) => self.restore_backup(&id, None),
            MenuAction::SiteInformation => self.open_site_info(),
            MenuAction::SiteSettings => {
                let url = Url::parse(&format!("{SETTINGS_URL}#sites")).expect("static URL");
                self.tabs.open_tab(url, OpenMode::Foreground, None, now);
                self.request_redraw();
            }
            MenuAction::Certificate(host) => {
                self.pages.set_certificate(self.fetcher.certificate(&host));
                let url = crate::certificate::page_url(&host);
                let url = Url::parse(&url).expect("an escaped host");
                self.tabs.open_tab(url, OpenMode::Foreground, None, now);
                self.request_redraw();
            }
            MenuAction::Omnibox(c) => {
                let modifiers = msg::Modifiers {
                    ctrl: true,
                    ..msg::Modifiers::default()
                };
                self.omnibox_key(msg::Key::Character(c), modifiers, None);
            }
            MenuAction::Permission {
                origin,
                name,
                setting,
            } => {
                if let Some(script) = &self.script {
                    script.permissions().set(&origin, name, setting);
                    // (What was left out is asked for now, or the other way
                    // round.)
                    if name == PermissionName::Ads {
                        self.run_action(Action::Reload);
                    }
                }
                self.switches_changed = true;
            }
            MenuAction::ResetPermissions(origin) => {
                if let Some(script) = &self.script {
                    script.permissions().reset_origin(&origin);
                }
                self.switches_changed = true;
            }
            MenuAction::OpenInWindow {
                url,
                initiator,
                sandbox,
                incognito,
            } => {
                if self.tabs.may_open(&initiator, &url) {
                    self.requests.push(WindowRequest::Link {
                        url,
                        initiator,
                        sandbox,
                        incognito,
                    });
                }
            }
            MenuAction::SaveAs { url, initiator } => self.save_target(url, *initiator),
            MenuAction::Tab(id, action) => self.tab_action(id, action, now),
            MenuAction::Group(id, action) => self.group_action(id, action),
            _ => {}
        }
    }

    /// "Save link as…": what is at `url`, fetched for the page's document.
    fn save_target(&mut self, url: Url, initiator: Initiator) {
        let Some(page) = self.tabs.active().map(|t| t.url().clone()) else {
            return;
        };
        // (The menu offers this for web and `data:` addresses only.)
        let mut client = Client::top(page);
        client.initiator = initiator;
        let filename = match url.as_str().strip_prefix("data:image/") {
            Some(rest) => {
                let kind = rest.split([';', ',', '+']).next().unwrap_or_default();
                format!("image.{}", if kind == "jpeg" { "jpg" } else { kind })
            }
            None => DownloadRequest::name_from_url(&url),
        };
        let filename = DownloadRequest::sanitize_name(&filename);
        self.save_as(
            DownloadRequest {
                url,
                filename,
                mime: None,
                body: None,
                stream: None,
                client: Some(Box::new(client)),
                gesture: true,
            },
            ("All files", "*.*"),
        );
    }

    /// Close these tabs, as far as their pages agree.
    pub(super) fn close_tabs(&mut self, gone: &[TabId]) {
        let now = Instant::now();
        self.as_tabs_close(|tabs| {
            for id in gone {
                if let Some(i) = tabs.tabs().iter().position(|t| t.id() == *id) {
                    tabs.close_tab(i, now);
                }
            }
        });
        self.request_redraw();
    }

    fn tab_action(&mut self, id: TabId, action: TabAction, now: Instant) {
        let Some(idx) = self.tabs.tabs().iter().position(|t| t.id() == id) else {
            return;
        };
        let close = |app: &mut App, keep: &dyn Fn(usize) -> bool| {
            let tabs = app.tabs.tabs().iter().enumerate();
            let gone: Vec<TabId> = tabs
                .filter(|(i, _)| !keep(*i))
                .map(|(_, t)| t.id())
                .collect();
            app.close_tabs(&gone);
        };
        match action {
            TabAction::NewRight => {
                let url = Url::parse(NEW_TAB_URL).expect("static URL");
                self.tabs
                    .open_tab(url, OpenMode::Foreground, Some(idx + 1), now);
                self.omnibox.focus("");
            }
            TabAction::Reload => self.tabs.reload_at(idx),
            TabAction::Duplicate => {
                self.tabs.duplicate(idx, now);
                self.omnibox.blur();
            }
            TabAction::Pin(on) => self.tabs.pin(idx, on),
            TabAction::Mute(on) => self.tabs.mute(idx, on),
            TabAction::NewWindow => self.requests.push(WindowRequest::DropTab {
                index: idx,
                stays: false,
                on: None,
                at: None,
            }),
            TabAction::Close => self.close_tab(idx),
            TabAction::CloseOthers => {
                // (Its neighbours would take turns being shown.)
                self.activate(idx);
                let pins = self.tabs.pins();
                close(self, &|i| i == idx || i < pins);
            }
            TabAction::CloseRight => {
                if self.tabs.active_index() > idx {
                    self.activate(idx);
                }
                close(self, &|i| i <= idx);
            }
            TabAction::NewGroup => self.group_tab(idx),
            TabAction::ChooseGroup => self.open_groups_menu(idx),
            TabAction::ToGroup(group) => self.tabs.add_to_group(idx, group),
            TabAction::LeaveGroup => self.tabs.ungroup_tab(idx),
        }
        self.request_redraw();
    }
}
