//! `App` glue for site permissions (`permissions.rs` holds the prompt
//! model, layout, toasts and platform services): queueing prompts from
//! engine events, drawing and answering the active tab's prompt, page
//! notifications, and the automation commands. A child module of `app`, so
//! it sees `App`'s fields; `app.rs` only calls the hooks below.

use crate::a11y::{Part, Parts};
use lumen_common::a11y::Role;
use std::sync::Arc;
use std::time::Instant;

use lumen_common::display::DisplayList;
use lumen_common::msg::{EngineEvent, InputEvent, TabId};
use lumen_common::net::{Destination, Request};
use lumen_common::permissions::{Answer, NotificationAction, NotificationRequest, PermissionStore};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton};
use winit::window::CursorIcon;

use super::{App, Hit, UserEvent, automation_enabled};
use crate::chrome;
use crate::permissions::{self, PromptHit, PromptLayout, PromptQueue, Queued};

/// The window's permission prompts and the pointer state on the shown one.
#[derive(Debug, Default)]
pub(super) struct PromptUi {
    queue: PromptQueue,
    hover: Option<PromptHit>,
    pressed: Option<PromptHit>,
}

impl App {
    /// The profile's permission store (none without JavaScript: nothing
    /// asks then).
    fn permission_store(&self) -> Option<Arc<PermissionStore>> {
        self.script.as_ref().map(|s| s.permissions())
    }

    /// Engine events this module handles; `true` = consumed. A new load
    /// in a tab ignores its prompts (Chrome).
    pub(super) fn permission_event(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        match event {
            EngineEvent::PermissionPrompt(prompt) => {
                let Some(store) = self.permission_store() else {
                    return true;
                };
                if automation_enabled() {
                    eprintln!("{}", permissions::marker(prompt));
                }
                if self.prompts.queue.push(tab, prompt.clone(), store) {
                    self.request_redraw();
                }
                true
            }
            EngineEvent::Notification(action) => {
                self.notification_action(Some(tab), action);
                true
            }
            EngineEvent::LoadStarted { .. } => {
                if self.prompts.queue.ignore_tab(tab) {
                    self.prompts.hover = None;
                    self.request_redraw();
                }
                false
            }
            _ => false,
        }
    }

    /// The active tab's prompt and where it goes.
    fn prompt_layout(&self) -> Option<(PromptLayout, &Queued)> {
        let q = self.prompts.queue.current(self.tabs.active()?.id())?;
        let layout = self.layout();
        let measure = |s: &str| self.text.shape(s, &self.fonts.omnibox).width;
        let prompt = PromptLayout::new(
            layout.omnibox.x,
            (layout.omnibox.max_y() + 8.0).round(),
            layout.width,
            &q.prompt.names,
            &measure,
        );
        Some((prompt, q))
    }

    /// The prompt's display list and rect, while one is shown.
    pub(super) fn prompt_overlay(&self) -> Option<(DisplayList, Rect)> {
        let (layout, q) = self.prompt_layout()?;
        let title = permissions::title(&q.prompt.origin);
        let lines: Vec<&str> = q.prompt.names.iter().map(|n| n.prompt_text()).collect();
        let list = chrome::build_permission_prompt(
            &layout,
            &title,
            &lines,
            self.prompts.hover,
            &*self.text,
            &self.theme,
            &self.fonts,
        );
        Some((list, layout.rect))
    }

    /// A pointer move; `true` when the prompt takes it (hover only there).
    pub(super) fn prompt_pointer(&mut self, p: Point) -> bool {
        let hit = if self.page_pressed {
            None
        } else {
            self.prompt_layout().and_then(|(l, _)| l.hit(p))
        };
        if hit != self.prompts.hover {
            self.prompts.hover = hit;
            self.request_redraw();
        }
        if hit.is_none() {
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
        self.set_cursor(CursorIcon::Default);
        true
    }

    /// A mouse button over the prompt; `true` = consumed. Buttons act on
    /// release over the part they were pressed on; presses elsewhere leave
    /// the prompt open (Chrome keeps it until answered).
    pub(super) fn prompt_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        if state == ElementState::Released {
            let Some(pressed) = self.prompts.pressed.take() else {
                return false;
            };
            let over = self
                .prompt_layout()
                .zip(self.pointer)
                .and_then(|((l, _), p)| l.hit(p));
            if button == MouseButton::Left && over == Some(pressed) {
                let answer = match pressed {
                    PromptHit::Close => Some(Answer::Dismiss),
                    PromptHit::Button(i) => self
                        .prompt_layout()
                        .and_then(|(l, _)| l.buttons.get(i).map(|b| b.0)),
                    PromptHit::Bubble => None,
                };
                if let Some(answer) = answer {
                    self.answer_prompt(answer);
                }
            }
            return true;
        }
        let hit = self
            .prompt_layout()
            .zip(self.pointer)
            .and_then(|((l, _), p)| l.hit(p));
        match hit {
            Some(hit) => {
                self.prompts.pressed = Some(hit);
                true
            }
            None => false,
        }
    }

    /// Answer the active tab's prompt; `false` when it shows none.
    pub(super) fn answer_prompt(&mut self, answer: Answer) -> bool {
        let Some(tab) = self.tabs.active().map(|t| t.id()) else {
            return false;
        };
        let answered = self.prompts.queue.answer(tab, answer).is_some();
        if answered {
            self.prompts.hover = None;
            self.request_redraw();
        }
        answered
    }

    /// Once per event batch: prompts of closed tabs are ignored, prompts
    /// decided elsewhere (another tab, settings) go away.
    pub(super) fn sweep_prompts(&mut self) {
        if self.prompts.queue.is_empty() {
            return;
        }
        let tabs = &self.tabs;
        if self.prompts.queue.sweep(|t| tabs.has_tab(t)) {
            self.prompts.hover = None;
            self.request_redraw();
        }
    }

    /// Automation `permission allow|allow-once|block|dismiss`.
    pub(super) fn automation_permission(&mut self, answer: Answer) {
        if self.answer_prompt(answer) {
            eprintln!("lumen-permission: answered");
        } else {
            eprintln!("lumen-automation: no permission prompt");
        }
    }

    /// Show or close a notification of a page, or of a service worker.
    pub(super) fn notification_action(&mut self, tab: Option<TabId>, action: &NotificationAction) {
        let req = match action {
            NotificationAction::Close(id) => {
                permissions::close_notification(*id);
                return;
            }
            NotificationAction::Show(req) => req.clone(),
        };
        let Some(store) = self.permission_store() else {
            return;
        };
        let proxy = Arc::clone(&self.proxy);
        let event: permissions::NotificationListener = Arc::new(move |id, button| {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Notification(id, button));
            }
        });
        if req.icon.is_empty() || automation_enabled() {
            permissions::show_notification(tab, &req, store, None, event);
            return;
        }
        // The icon is fetched (with the profile's cookies) into a temp file
        // the toast can show.
        let fetcher = Arc::clone(&self.fetcher);
        let _ = std::thread::Builder::new()
            .name("lumen-notification".into())
            .spawn(move || {
                let icon = notification_icon(&*fetcher, &req);
                permissions::show_notification(tab, &req, store, icon, event);
            });
    }

    /// A notification of this window's tab `tab` was clicked, or its service
    /// worker wants to have it in front: show the tab
    /// and bring the window forward (not in headless runs).
    pub(super) fn focus_tab(&mut self, tab: TabId) {
        if let Some(idx) = self.tabs.tabs().iter().position(|t| t.id() == tab) {
            self.tabs.activate(idx, Instant::now());
            self.request_redraw();
        }
        if !self.options.headless
            && let Some(g) = &self.gfx
        {
            g.window.focus_window();
        }
    }

    /// The prompt for assistive technology.
    pub(super) fn prompt_parts(&self, p: &mut Parts) {
        let Some((l, q)) = self.prompt_layout() else {
            return;
        };
        let title = permissions::title(&q.prompt.origin);
        let at = p.dialog(Part::Prompt, &title, l.rect);
        for (i, (name, rect)) in q.prompt.names.iter().zip(&l.lines).enumerate() {
            let which = (Part::Prompt, 0x10 + i);
            p.add(at, which, Role::Text, name.prompt_text(), *rect);
        }
        for (i, (answer, rect)) in l.buttons.iter().enumerate() {
            let label = permissions::button_label(*answer, l.stacked);
            p.button(at, (Part::Prompt, i + 1), label, *rect);
        }
        p.button(at, (Part::Prompt, 0x20), "Close", l.close);
    }
}

/// Fetch `req.icon` into `%TEMP%/lumen-notification-<id>.<ext>`.
fn notification_icon(
    fetcher: &dyn lumen_common::net::Fetcher,
    req: &NotificationRequest,
) -> Option<std::path::PathBuf> {
    let url = lumen_common::Url::parse(&req.icon).ok()?;
    let page = lumen_common::net::Client::top(lumen_common::Url::parse(&req.origin).ok()?);
    let response = fetcher
        .fetch(&Request::from_client(url, Destination::Image, &page))
        .ok()
        .filter(|r| r.status == 200 && !r.body.is_empty())?;
    let ext = match response.header("content-type").unwrap_or("") {
        t if t.contains("jpeg") => "jpg",
        t if t.contains("gif") => "gif",
        _ => "png",
    };
    let path = std::env::temp_dir().join(format!("lumen-notification-{}.{ext}", req.id));
    std::fs::write(&path, &response.body).ok()?;
    Some(path)
}
