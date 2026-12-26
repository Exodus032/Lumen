//! Downloads in a window: starting them, the toolbar button's bubble, and what
//! its buttons and `about:downloads` do. (The list and its workers are in
//! `downloads`.)

use super::*;
use crate::a11y::{Part, Parts};
use crate::downloads::DownloadAction;
use lumen_common::a11y::Role;

/// The rows of the bubble, newest first.
pub(super) fn shown_downloads(list: &Downloads, incognito: bool) -> Vec<&Download> {
    list.items()
        .iter()
        .rev()
        .filter(|d| d.private == incognito)
        .take(downloads::MAX_ROWS)
        .collect()
}

impl App {
    /// Save `req` (any tab): a unique file in the download directory,
    /// written (and fetched, without a body) on a worker thread through the
    /// engines' fetcher; the bubble opens for a few seconds.
    pub(super) fn start_download(&mut self, req: &msg::DownloadRequest) {
        if self.settings.ask_download {
            self.save_as(req.clone(), ("All files", "*.*"));
            return;
        }
        let Some(dir) = self.download_dir() else {
            eprintln!("lumen: download: no download directory");
            return;
        };
        let known = self.known_site(&req.url);
        let mut list = self.downloads.borrow_mut();
        let mut job = list.start(req, &dir);
        let danger = downloads::dangerous(&req.filename, known);
        list.guard(&mut job, danger, self.incognito);
        drop(list);
        self.run_download(job);
    }

    /// The folder downloads go to: the chosen one, else the system's.
    pub(super) fn download_dir(&self) -> Option<std::path::PathBuf> {
        let chosen = &self.settings.download_folder;
        if !chosen.is_empty() && std::env::var_os("LUMEN_DOWNLOAD_DIR").is_none() {
            return Some(chosen.into());
        }
        downloads::download_dir(|k| std::env::var_os(k))
    }

    /// Whether the user has been to the site of `url`, or of the page shown,
    /// before today.
    fn known_site(&self, url: &Url) -> bool {
        let day = crate::history::today_start();
        let history = self.tabs.history();
        let page = self.tabs.active().map(|t| t.url());
        [Some(url), page]
            .into_iter()
            .flatten()
            .filter_map(Url::host_str)
            .any(|host| history.visited_before(host, day))
    }

    /// Do what a button of a download says.
    pub(super) fn download_action(&mut self, id: u64, action: DownloadAction) {
        let job = self.downloads.borrow_mut().act(id, action);
        match job {
            Some(job) => self.run_download(job),
            None => {
                self.update_downloads_page();
                self.request_redraw();
            }
        }
    }

    /// Run a download job on a worker thread (listed, bubble shown).
    pub(super) fn run_download(&mut self, job: downloads::Job) {
        if automation_enabled() {
            eprintln!("lumen-download: started {}", job.path.display());
        }
        self.update_downloads_page();
        let fetcher: Arc<dyn lumen_common::net::Fetcher> = self.pages.clone();
        let proxy = Arc::clone(&self.proxy);
        let spawned = std::thread::Builder::new()
            .name("lumen-download".into())
            .spawn(move || {
                let report = |event| {
                    if let Ok(p) = proxy.lock() {
                        let _ = p.send_event(UserEvent::Download(event));
                    }
                };
                downloads::run(job, &*fetcher, &report);
            });
        if let Err(e) = spawned {
            eprintln!("lumen: download: {e}");
        }
        self.downloads_open = true;
        self.downloads_close_at = Some(Instant::now() + DOWNLOADS_BUBBLE_TIME);
        self.request_redraw();
    }

    /// Ctrl+S: save the active page ("Webpage, HTML only"). `to`: the
    /// automation path; otherwise the native Save As dialog asks on a helper
    /// thread (its answer comes back as `UserEvent::SavePage`). Automation
    /// runs never open the dialog.
    pub(super) fn save_page(&mut self, to: Option<std::path::PathBuf>) {
        let Some(req) = self
            .tabs
            .active()
            .filter(|t| t.url().as_str() != NEW_TAB_URL)
            .map(|t| downloads::save_page_request(t.url(), t.display_title()))
        else {
            return;
        };
        if let Some(path) = to {
            self.save_page_to(req, path);
            return;
        }
        self.save_as(req, ("Webpage, HTML only", "*.html"));
    }

    /// "Save as PDF…": ask where, then write the pages of the active tab there.
    pub(super) fn save_pdf(&mut self) {
        let Some((tab, title)) = self.tabs.active().map(|t| (t.id(), t.display_title())) else {
            return;
        };
        let name = msg::DownloadRequest::sanitize_name(&title.replace(['/', '\\'], "_"));
        let name = format!("{name}.pdf");
        if automation_enabled() {
            eprintln!("lumen-save-page: dialog {name}");
            self.start_print(tab, false, None);
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let (id, proxy, dir) = (
            self.window_id(),
            Arc::clone(&self.proxy),
            self.download_dir(),
        );
        let spawned = std::thread::Builder::new()
            .name("lumen-save-as".into())
            .spawn(move || {
                let filter = ("PDF", "*.pdf");
                if let Some(path) = sys::pick_save_path(owner, dir.as_deref(), &name, filter)
                    && let Ok(p) = proxy.lock()
                {
                    let _ = p.send_event(UserEvent::SavePdf(id, tab, path));
                }
            });
        if let Err(e) = spawned {
            eprintln!("lumen: save as PDF: {e}");
        }
    }

    /// Ask on a helper thread where to save `req` (`filter`: the kind of file
    /// the dialog names).
    pub(super) fn save_as(
        &mut self,
        req: msg::DownloadRequest,
        filter: (&'static str, &'static str),
    ) {
        if automation_enabled() {
            eprintln!("lumen-save-page: dialog {}", req.filename);
            self.save_asked = Some(req);
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let id = self.window_id();
        let proxy = Arc::clone(&self.proxy);
        let dir = self.download_dir();
        let spawned = std::thread::Builder::new()
            .name("lumen-save-as".into())
            .spawn(move || {
                if let Some(path) =
                    sys::pick_save_path(owner, dir.as_deref(), &req.filename, filter)
                    && let Ok(p) = proxy.lock()
                {
                    let _ = p.send_event(UserEvent::SavePage(id, Box::new(req), path));
                }
            });
        if let Err(e) = spawned {
            eprintln!("lumen: save page: {e}");
        }
    }

    /// Write the page of `req` to `path` (a download job: listed and shown
    /// in the bubble like any download).
    pub(super) fn save_page_to(&mut self, req: msg::DownloadRequest, path: std::path::PathBuf) {
        if automation_enabled() {
            eprintln!("lumen-save-page: {}", path.display());
        }
        let known = self.known_site(&req.url);
        let mut list = self.downloads.borrow_mut();
        let mut job = list.start_at(&req, path);
        let danger = downloads::dangerous(&req.filename, known);
        list.guard(&mut job, danger, self.incognito);
        drop(list);
        self.run_download(job);
    }

    /// Hand the downloads to `about:downloads` and reload the tabs showing
    /// it (after a download starts, ends or the list is cleared).
    pub(super) fn update_downloads_page(&mut self) {
        let rows = self
            .downloads
            .borrow()
            .items()
            .iter()
            .rev()
            .filter(|d| d.private == self.incognito)
            .map(|d| DownloadRow {
                id: d.id,
                name: d.name.clone(),
                path: d.path.clone(),
                from: d.url.clone(),
                status: d.status_text(),
                complete: d.state == DownloadState::Complete,
                actions: d.actions(),
            })
            .collect();
        self.pages.set_downloads(rows);
        self.tabs.reload_where(|t| {
            t.is_live() && t.url().scheme() == "about" && t.url().path() == "downloads"
        });
    }

    /// A worker's report: update the list (and the button's ring).
    pub(super) fn download_event(&mut self, event: &DownloadEvent) {
        let mut list = self.downloads.borrow_mut();
        let Some(d) = list.update(event) else {
            return;
        };
        if automation_enabled() {
            let path = d.path.display();
            match event {
                DownloadEvent::Complete { bytes, .. } => {
                    eprintln!("lumen-download: complete {path} {bytes}");
                }
                DownloadEvent::Failed { reason, .. } => {
                    eprintln!("lumen-download: failed {path} {reason}");
                }
                DownloadEvent::Canceled { .. } => {
                    eprintln!("lumen-download: failed {path} Canceled");
                }
                DownloadEvent::Progress { .. } | DownloadEvent::Head { .. } => {}
            }
        }
        drop(list);
        if event.ends() {
            self.update_downloads_page();
        }
        self.request_redraw();
    }

    /// Where the downloads bubble is drawn, while open.
    pub(super) fn downloads_layout(&self) -> Option<BubbleLayout> {
        if !self.downloads_open {
            return None;
        }
        let layout = self.layout();
        let list = self.downloads.borrow();
        let shown = shown_downloads(&list, self.incognito);
        Some(BubbleLayout::new(
            layout.downloads?,
            layout.width,
            shown.iter().map(|d| d.actions()),
        ))
    }

    pub(super) fn close_downloads(&mut self) {
        if self.downloads_open {
            self.downloads_open = false;
            self.downloads_close_at = None;
            self.downloads_hover = None;
            self.request_redraw();
        }
    }

    /// The toolbar button: open (until dismissed) or close the bubble.
    pub(super) fn toggle_downloads(&mut self) {
        if self.downloads_open {
            self.close_downloads();
        } else {
            self.downloads_open = true;
            self.downloads_close_at = None;
            self.request_redraw();
        }
    }

    /// Close the bubble opened by a download once its time is up (kept
    /// while hovered).
    pub(super) fn expire_downloads(&mut self, now: Instant) {
        if self.downloads_close_at.is_none_or(|at| now < at) {
            return;
        }
        let hovered = self
            .downloads_layout()
            .zip(self.pointer)
            .is_some_and(|(l, p)| l.rect.contains(p));
        if hovered {
            self.downloads_close_at = Some(now + DOWNLOADS_BUBBLE_TIME);
        } else {
            self.close_downloads();
        }
    }

    /// A mouse button with the downloads bubble open; returns whether it
    /// was consumed. Presses on the bubble act on release over the same
    /// part; a press elsewhere closes it (on the toolbar button that is the
    /// toggle, so that press is consumed; elsewhere it reaches its target).
    pub(super) fn downloads_button(
        &mut self,
        state: ElementState,
        button: winit::event::MouseButton,
    ) -> bool {
        if state == ElementState::Released {
            let Some(pressed) = self.downloads_pressed.take() else {
                return false;
            };
            let over = self
                .downloads_layout()
                .zip(self.pointer)
                .and_then(|(l, p)| l.hit(p));
            if button == winit::event::MouseButton::Left && over == Some(pressed) {
                self.downloads_click(pressed);
            }
            return true;
        }
        let (Some(layout), Some(p)) = (self.downloads_layout(), self.pointer) else {
            return false;
        };
        if let Some(hit) = layout.hit(p) {
            self.downloads_pressed = Some(hit);
            return true;
        }
        self.close_downloads();
        if self.layout().hit(p, self.tabs.active_index()) == Hit::Downloads {
            self.downloads_pressed = Some(BubbleHit::Bubble);
            return true;
        }
        false
    }

    /// A click on the bubble: a finished row opens its file, a button does
    /// what it says.
    pub(super) fn downloads_click(&mut self, hit: BubbleHit) {
        let target = {
            let list = self.downloads.borrow();
            let shown = shown_downloads(&list, self.incognito);
            let row = |i: usize| {
                shown
                    .get(i)
                    .map(|d| (d.id, d.state.clone(), d.path.clone()))
            };
            match hit {
                BubbleHit::Row(i) => row(i).map(|r| (r, None)),
                BubbleHit::Button(i, action) => row(i).map(|r| (r, Some(action))),
                BubbleHit::Bubble => None,
            }
        };
        match target {
            Some(((_, DownloadState::Complete, path), None)) => {
                downloads::open_file(&path);
                self.close_downloads();
            }
            Some(((id, ..), Some(action))) => {
                // (It stays open while there is something to do in it.)
                self.downloads_close_at = None;
                self.download_action(id, action);
            }
            _ => {}
        }
    }

    /// The bubble for assistive technology.
    pub(super) fn downloads_parts(&self, p: &mut Parts) {
        let Some(l) = self.downloads_layout() else {
            return;
        };
        let at = p.add(0, (Part::Downloads, 0), Role::Dialog, "Downloads", l.rect);
        let list = self.downloads.borrow();
        let shown = shown_downloads(&list, self.incognito);
        for (i, (item, row)) in shown.iter().zip(&l.rows).enumerate() {
            let name = format!("{}, {}", item.name, item.status_text());
            let which = (Part::Downloads, (i + 1) * 8);
            let at = p.add(at, which, Role::ListItem, name, row.rect);
            for (k, (action, rect)) in row.buttons.iter().enumerate() {
                let which = (Part::Downloads, (i + 1) * 8 + k + 1);
                p.button(at, which, action.label(), *rect);
            }
        }
    }
}
