//! `App` glue for the print preview (`preview.rs` holds it): the engine lays
//! the document out for what is chosen, helper threads draw the pages, list
//! the printers and print. A child module of `app`; `app.rs` only calls the
//! hooks below.
//!
//! Automation: `lumen-print: preview <n>` for each layout shown,
//! `lumen-print: dialog <name>` where a file is to be chosen, answered by
//! `save-page <path>`.

use crate::a11y::Parts;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use lumen_common::display::DisplayList;
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::msg::{
    self, DownloadRequest, EngineCommand, EngineEvent, InputEvent, Modifiers, PrintJob,
    PrintSettings, TabId,
};
use lumen_common::{Point, Rect};
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::window::CursorIcon;

use super::{App, Hit, UserEvent, automation_enabled};
use crate::context_menu::{MenuAction, MenuEntry};
use crate::omnibox::Edit;
use crate::preview::{self, Choice, Choices, Control, Look, Outcome, PAPERS, Preview};
use crate::print::{self as printing, ActiveJob, PrintEvent, Status};
use crate::{listing, sys};

/// From the helper threads.
#[derive(Debug)]
pub enum PreviewEvent {
    Printers(Vec<String>, Option<String>),
    /// Page `.1` as of generation `.0`.
    Page(u64, usize, ImageRef),
    /// Where the PDF goes.
    Path(PathBuf),
}

/// The preview of the window, if one is open.
#[derive(Default)]
pub(super) struct PrintUi {
    open: Option<Open>,
    /// What was chosen last.
    choices: Option<Choices>,
}

struct Open {
    preview: Preview,
    engine: Sender<EngineCommand>,
    /// What the engine was asked for last.
    sent: PrintSettings,
    look: Look,
    /// The job as the engine made it, without headers.
    plain: Option<PrintJob>,
    /// Automation: a file is asked for.
    path_asked: bool,
}

impl App {
    pub(super) fn preview_open(&mut self) -> bool {
        // (Its tab may be closed.)
        let there = |o: &Open| self.tabs.engine_of(o.preview.tab).is_some();
        if !self.print_ui.open.as_ref().is_some_and(there) {
            self.print_ui.open = None;
        }
        self.print_ui.open.is_some()
    }

    /// Open the preview for `tab`, whose engine waits for settings if its
    /// page `requested` it.
    pub(super) fn open_preview(&mut self, tab: TabId, engine: Sender<EngineCommand>) {
        let letter = sys::letter_paper();
        let choices = self.print_ui.choices.clone();
        let choices = choices.unwrap_or_else(|| Choices::new(letter));
        let mut preview = Preview::new(tab, choices, letter);
        // (A number left wrong the last time.)
        let sent = preview.settings().unwrap_or_else(|| {
            preview.choices = Choices::new(letter);
            printing::default_settings()
        });
        preview.waiting = 1;
        let look = preview.look();
        let _ = engine.send(EngineCommand::Print(sent));
        self.print_ui.open = Some(Open {
            preview,
            engine,
            sent,
            look,
            plain: None,
            path_asked: false,
        });
        self.omnibox.blur();
        self.context_menu = None;
        let send = self.preview_sender();
        let _ = std::thread::Builder::new()
            .name("lumen-printers".into())
            .spawn(move || {
                let (all, usual) = sys::printers();
                send(PreviewEvent::Printers(all, usual));
            });
        self.request_redraw();
    }

    fn preview_sender(&self) -> impl Fn(PreviewEvent) + Send + use<> {
        let (proxy, id) = (Arc::clone(&self.proxy), self.window_id());
        move |event| {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Preview(id, event));
            }
        }
    }

    /// Whether the preview is in front: that of the active tab.
    pub(super) fn preview_shown(&self) -> bool {
        let tab = self.tabs.active().map(|t| t.id());
        self.print_ui
            .open
            .as_ref()
            .is_some_and(|o| Some(o.preview.tab) == tab)
    }

    fn shown_preview(&mut self) -> Option<&mut Open> {
        let tab = self.tabs.active()?.id();
        self.print_ui.open.as_mut().filter(|o| o.preview.tab == tab)
    }

    /// Engine events of the tab with the preview; `true` = consumed.
    pub(super) fn preview_engine_event(&mut self, tab: TabId, event: &EngineEvent) -> bool {
        let Some(open) = self.print_ui.open.as_mut().filter(|o| o.preview.tab == tab) else {
            return false;
        };
        match event {
            EngineEvent::PrintJob(job) => {
                open.preview.waiting = open.preview.waiting.saturating_sub(1);
                // (Another one is on its way.)
                if open.preview.waiting == 0 {
                    if automation_enabled() {
                        eprintln!("lumen-print: preview {}", job.pages.len());
                    }
                    open.plain = Some((**job).clone());
                    self.dress_preview();
                }
                self.request_page_redraw();
                true
            }
            // The page went away under it.
            EngineEvent::LoadStarted { .. }
            | EngineEvent::NavigationCommitted { .. }
            | EngineEvent::Exited => {
                self.close_preview();
                false
            }
            _ => false,
        }
    }

    /// The job as it looks with the headers and color chosen.
    fn dress_preview(&mut self) {
        let Some(open) = &mut self.print_ui.open else {
            return;
        };
        let Some(mut job) = open.plain.clone() else {
            return;
        };
        if open.look.headers {
            let url = self.tabs.tabs().iter().find(|t| t.id() == open.preview.tab);
            let url = url.map(|t| t.url().to_string()).unwrap_or_default();
            let date = listing::short_date(crate::autofill::now_secs(), sys::local_utc_offset());
            preview::dress(&mut job, &date, &url, &*self.text, &self.fonts.small);
        }
        open.preview.set_job(Arc::new(job));
    }

    /// Something was chosen: have the engine or the pages follow.
    fn preview_changed(&mut self) {
        let Some(open) = &mut self.print_ui.open else {
            return;
        };
        if let Some(settings) = open.preview.settings()
            && settings != open.sent
        {
            open.sent = settings;
            open.preview.waiting += 1;
            let _ = open.engine.send(EngineCommand::Print(settings));
        }
        let look = open.preview.look();
        if look != open.look {
            let gray = look.gray != open.look.gray;
            let headers = look.headers != open.look.headers;
            open.look = look;
            if headers {
                self.dress_preview();
            } else if gray {
                open.preview.outdate();
            }
        }
        self.request_page_redraw();
    }

    /// Close it without printing.
    pub(super) fn close_preview(&mut self) {
        if let Some(open) = self.print_ui.open.take() {
            self.print_ui.choices = Some(open.preview.choices);
            let _ = open.engine.send(EngineCommand::PrintDone);
            self.request_redraw();
        }
    }

    pub(super) fn preview_event(&mut self, event: PreviewEvent) {
        let Some(open) = &mut self.print_ui.open else {
            return;
        };
        match event {
            PreviewEvent::Printers(all, usual) => {
                open.preview.set_printers(all, usual);
                self.preview_changed();
            }
            PreviewEvent::Page(generation, page, picture) => {
                open.preview.set_picture(generation, page, picture);
            }
            PreviewEvent::Path(path) => self.save_preview(path),
        }
        self.request_page_redraw();
    }

    pub(super) fn preview_overlay(&mut self) -> Option<(DisplayList, Rect)> {
        if !self.preview_shown() {
            return None;
        }
        let page = self.page_rect();
        let open = self.print_ui.open.as_mut()?;
        let layout = open.preview.layout(page);
        let wanted = open.preview.wanted(&layout);
        if let (Some(job), false) = (open.preview.job(), wanted.is_empty()) {
            let (job, gray) = (Arc::clone(job), open.look.gray);
            let generation = open.preview.generation;
            let scale = self.scale as f32;
            let (rasterizer, text) = (Arc::clone(&self.rasterizer), Arc::clone(&self.text));
            let send = self.preview_sender();
            let _ = std::thread::Builder::new()
                .name("lumen-preview".into())
                .spawn(move || {
                    for (i, width) in wanted {
                        let scale = width * scale / job.paper.width;
                        let page =
                            printing::raster_page(&job, i, scale, gray, &*rasterizer, &*text);
                        let pixels = page.pixels.iter();
                        let rgba = pixels
                            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                            .collect();
                        let picture = DecodedImage::raster(page.width, page.height, rgba);
                        send(PreviewEvent::Page(generation, i, ImageRef::from(picture)));
                    }
                });
        }
        let open = self.print_ui.open.as_ref()?;
        let (text, theme, fonts) = (&*self.text, &self.theme, &self.fonts);
        let list = preview::build(&open.preview, &layout, text, theme, fonts);
        Some((list, layout.card))
    }

    fn preview_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Nothing => {}
            Outcome::Changed => self.preview_changed(),
            Outcome::Open(control) => self.open_preview_list(control),
            Outcome::Cancel => self.close_preview(),
            Outcome::System => {
                let Some(open) = self.print_ui.open.take() else {
                    return;
                };
                self.print_ui.choices = Some(open.preview.choices);
                self.system_print(open.preview.tab, open.engine, true);
                self.request_redraw();
            }
            Outcome::Go => self.run_preview(),
        }
    }

    fn open_preview_list(&mut self, control: Control) {
        let page = self.page_rect();
        let Some(open) = self.shown_preview() else {
            return;
        };
        let at = open.preview.layout(page).rect(control);
        let entries = open
            .preview
            .list(control)
            .into_iter()
            .map(|(label, choice, _)| {
                MenuEntry::item(label, None, MenuAction::PrintOption(choice))
            });
        let entries = entries.collect();
        if let Some(r) = at {
            self.open_menu(entries, Point::new(r.x, r.max_y()));
        }
    }

    pub(super) fn preview_choice(&mut self, choice: Choice) {
        if let Some(open) = &mut self.print_ui.open {
            open.preview.choose(choice);
            self.preview_changed();
        }
    }

    // --- printing -------------------------------------------------------------

    fn run_preview(&mut self) {
        let Some(open) = &mut self.print_ui.open else {
            return;
        };
        if open.preview.choices.printer.is_some() {
            self.print_preview();
            return;
        }
        let title = open.preview.job().map(|j| j.title.clone());
        let name = DownloadRequest::sanitize_name(&title.unwrap_or_default());
        let name = format!("{name}.pdf");
        if automation_enabled() {
            eprintln!("lumen-print: dialog {name}");
            open.path_asked = true;
            return;
        }
        let owner = self
            .gfx
            .as_ref()
            .map_or(0, |g| sys::window_handle(&g.window));
        let dir = self.download_dir();
        let send = self.preview_sender();
        let _ = std::thread::Builder::new()
            .name("lumen-save-as".into())
            .spawn(move || {
                let filter = ("PDF document", "*.pdf");
                if let Some(path) = sys::pick_save_path(owner, dir.as_deref(), &name, filter) {
                    send(PreviewEvent::Path(path));
                }
            });
    }

    /// Automation: the file asked for, if one is.
    pub(super) fn answer_preview_path(&mut self, path: &std::path::Path) -> bool {
        let asked = |o: &mut Open| std::mem::take(&mut o.path_asked);
        let asked = self.print_ui.open.as_mut().is_some_and(asked);
        if asked {
            self.save_preview(path.to_owned());
        }
        asked
    }

    /// Close the preview: its job with the pages chosen, now the window's
    /// print job.
    fn take_preview(&mut self) -> Option<(PrintJob, Choices, u32)> {
        let open = self.print_ui.open.take()?;
        let _ = open.engine.send(EngineCommand::PrintDone);
        let copies = open.preview.copies().unwrap_or(1);
        let pages = open.preview.selected();
        let job = open.preview.job().cloned();
        let choices = open.preview.choices;
        self.print_ui.choices = Some(choices.clone());
        self.request_redraw();
        let (pages, job) = (pages?, job?);
        let mut job = Arc::unwrap_or_clone(job);
        job.heads.resize(job.pages.len(), None);
        job.pages = pages.iter().map(|&i| job.pages[i]).collect();
        job.heads = pages.iter().map(|&i| job.heads[i]).collect();
        if !job.marks.is_empty() {
            job.marks = pages.iter().map(|&i| job.marks[i].clone()).collect();
            job.notes = pages.iter().map(|&i| job.notes[i].clone()).collect();
        }
        self.printing.active = Some(ActiveJob {
            tab: open.preview.tab,
            engine: open.engine,
            target: None,
        });
        let total = job.pages.len();
        self.set_print_status(Status::Printing { done: 0, total }, false);
        Some((job, choices, copies))
    }

    fn save_preview(&mut self, path: PathBuf) {
        if let Some((job, ..)) = self.take_preview() {
            self.write_pdf(Box::new(job), path);
        }
    }

    fn print_preview(&mut self) {
        let Some((job, choices, copies)) = self.take_preview() else {
            return;
        };
        let (rasterizer, text) = (Arc::clone(&self.rasterizer), Arc::clone(&self.text));
        let report = self.print_reporter();
        let spawned = std::thread::Builder::new()
            .name("lumen-print".into())
            .spawn(move || {
                let name = choices.printer.unwrap_or_default();
                let paper = PAPERS[choices.paper].2;
                // (`@page` may have turned it.)
                let landscape = job.paper.width > job.paper.height;
                match sys::open_printer(&name, paper, landscape, choices.color) {
                    Ok(printer) => {
                        let order = printing::page_order(job.pages.len(), &[], copies, true);
                        let gray = !choices.color;
                        printing::send_pages(
                            &printer,
                            &job,
                            &order,
                            gray,
                            &*rasterizer,
                            &*text,
                            &report,
                        );
                    }
                    Err(e) => report(PrintEvent::Failed(format!("{name}: {e}"))),
                }
            });
        if let Err(e) = spawned {
            self.print_event(PrintEvent::Failed(e.to_string()));
        }
    }

    // --- input ----------------------------------------------------------------

    /// A pointer move; `true` when the preview takes it.
    pub(super) fn preview_pointer(&mut self, p: Point) -> bool {
        if p.y < self.page_top() {
            return false;
        }
        let page = self.page_rect();
        let Some(open) = self.shown_preview() else {
            return false;
        };
        let hit = open.preview.layout(page).hit(p);
        if std::mem::replace(&mut open.preview.hover, hit) != hit {
            self.request_page_redraw();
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

    /// A mouse button while it is shown; `true` = consumed.
    pub(super) fn preview_button(&mut self, state: ElementState, button: MouseButton) -> bool {
        // (The release of a press on the page belongs to the page.)
        let (Some(p), false) = (self.pointer, self.page_pressed) else {
            return false;
        };
        let (page, top) = (self.page_rect(), self.page_top());
        let Some(open) = self.shown_preview().filter(|_| p.y >= top) else {
            return false;
        };
        if button != MouseButton::Left {
            return true;
        }
        let hit = open.preview.layout(page).hit(p);
        if state == ElementState::Pressed {
            open.preview.pressed = hit;
            if hit.is_none() {
                open.preview.focus(None);
                self.request_page_redraw();
            }
            self.omnibox.blur();
            return true;
        }
        let pressed = open.preview.pressed.take();
        if let Some(control) = hit.filter(|h| Some(*h) == pressed) {
            let outcome = open.preview.click(control);
            self.preview_outcome(outcome);
        }
        true
    }

    /// A key while it is shown; `true` = consumed.
    pub(super) fn preview_key(&mut self, key: msg::Key, m: Modifiers, text: Option<&str>) -> bool {
        let page = self.page_rect();
        let Some(open) = self.shown_preview() else {
            return false;
        };
        let preview = &mut open.preview;
        let layout = preview.layout(page);
        let outcome = preview.key(key, m.shift, &layout);
        if outcome != Outcome::Nothing || !preview.editing() {
            self.preview_outcome(outcome);
            return true;
        }
        let edit = preview.editor().edit_key(key, m, text, None);
        preview.edited();
        match edit {
            Edit::Copy(s) => crate::clipboard::copy(&s),
            Edit::Paste => self.paste(),
            Edit::Handled | Edit::Unhandled => {}
        }
        self.preview_changed();
        true
    }

    /// Typed or pasted text; `true` = consumed.
    pub(super) fn preview_text(&mut self, text: &str) -> bool {
        let Some(open) = self.shown_preview() else {
            return false;
        };
        if open.preview.editing() {
            open.preview.editor().insert(text, None);
            open.preview.edited();
            self.preview_changed();
        }
        true
    }

    /// Wheel while it is shown; `true` = consumed.
    pub(super) fn preview_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let page = self.page_rect();
        let (p, scale) = (self.pointer.unwrap_or(page.origin()), self.scale);
        let Some(open) = self.shown_preview() else {
            return false;
        };
        let by = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * 100.0,
            MouseScrollDelta::PixelDelta(d) => (-d.y / scale) as f32,
        };
        let layout = open.preview.layout(page);
        open.preview.wheel(by, p, &layout);
        self.request_page_redraw();
        true
    }

    /// The preview for assistive technology.
    pub(super) fn preview_parts(&mut self, p: &mut Parts) {
        if !self.preview_shown() {
            return;
        }
        let page = self.page_rect();
        if let Some(open) = &mut self.print_ui.open {
            let layout = open.preview.layout(page);
            open.preview.parts(&layout, p);
        }
    }
}
