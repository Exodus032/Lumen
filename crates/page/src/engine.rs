//! The tab engine: command loop, cancellation, frame emission, crash handling.

use std::any::Any;
use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_common::display::DisplayList;
use lumen_common::dom::Document;
use lumen_common::geom::Size;
use lumen_common::layout::{ImageMap, LayoutInput, LayoutTree};
use lumen_common::msg::{EngineCommand, EngineEvent, EventSink, Frame, InputEvent, TabId};
use lumen_common::style::{ColorScheme, MediaContext, StyleInput, StyleMap, Stylesheet};
use lumen_common::{EngineServices, Error, Url};

use crate::docs;
use crate::input::Hover;

/// Most subresource fetches running at once per tab (PLAN.md §1.3).
pub(crate) const MAX_PARALLEL: usize = 6;

/// How often the tab thread checks its command channel while helper threads fetch.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Viewport used until the shell's first `Resize`.
const DEFAULT_VIEWPORT: Size = Size::new(1024.0, 768.0);

/// Marker: the current load was abandoned (Stop, new Navigate, Shutdown,
/// or the shell dropped the command sender).
#[derive(Debug)]
pub(crate) struct Cancelled;

/// A rendered document and everything needed to restyle, relayout, repaint
/// and hit test it. This is all a tab retains between commands.
pub(crate) struct Page {
    /// Committed URL, including the fragment.
    pub url: Url,
    pub doc: Document,
    /// Author sheets in cascade order (imports before their importer).
    pub sheets: Vec<Arc<dyn Stylesheet>>,
    pub styles: StyleMap,
    pub layout: LayoutTree,
    pub images: ImageMap,
    /// Media the styles and layout were computed for.
    pub media: MediaContext,
    /// Generated error page (never a target of same-document navigation).
    pub error_page: bool,
}

pub(crate) enum Content {
    /// Nothing to show (fresh tab, or committed but not rendered yet).
    Blank,
    Page(Box<Page>),
    /// The pipeline panicked; holds the panic message for the crash page.
    Crashed(String),
}

pub(crate) struct Engine {
    pub services: EngineServices,
    tab: TabId,
    sink: Arc<dyn EventSink>,
    rx: Receiver<EngineCommand>,
    /// Commands received while a load was running, to process afterwards.
    backlog: VecDeque<EngineCommand>,
    /// The shell dropped its sender: end the thread without `Exited`.
    disconnected: bool,
    pub viewport: Size,
    pub scale: f32,
    pub visible: bool,
    /// Generation of the last emitted frame.
    generation: u64,
    pub content: Content,
    /// The shell does not have a frame of the current content.
    pub frame_dirty: bool,
    /// URL of the load in flight (final URL once committed).
    pub loading: Option<Url>,
    pub hover: Hover,
}

impl Engine {
    pub fn new(
        services: EngineServices,
        tab: TabId,
        sink: Arc<dyn EventSink>,
        rx: Receiver<EngineCommand>,
    ) -> Engine {
        Engine {
            services,
            tab,
            sink,
            rx,
            backlog: VecDeque::new(),
            disconnected: false,
            viewport: DEFAULT_VIEWPORT,
            scale: 1.0,
            visible: true,
            generation: 0,
            content: Content::Blank,
            frame_dirty: false,
            loading: None,
            hover: Hover::default(),
        }
    }

    /// The command loop; returns when the tab is shut down or abandoned.
    pub fn run(mut self) {
        loop {
            let cmd = match self.backlog.pop_front() {
                Some(cmd) => cmd,
                None => match self.rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => return,
                },
            };
            if cmd == EngineCommand::Shutdown {
                // Free the tab's memory before telling the shell we are gone.
                self.content = Content::Blank;
                self.emit(EngineEvent::Exited);
                return;
            }
            self.handle_guarded(cmd);
            if self.disconnected {
                return;
            }
        }
    }

    pub fn emit(&self, event: EngineEvent) {
        self.sink.send(self.tab, event);
    }

    pub fn media(&self) -> MediaContext {
        MediaContext {
            viewport: self.viewport,
            device_pixel_ratio: self.scale,
            color_scheme: ColorScheme::Light,
        }
    }

    /// Run one command under `catch_unwind`; a panic becomes the crash page.
    fn handle_guarded(&mut self, cmd: EngineCommand) {
        let result = panic::catch_unwind(AssertUnwindSafe(|| self.handle(cmd)));
        if let Err(payload) = result {
            self.crash(panic_message(payload.as_ref()));
        }
    }

    fn handle(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::Navigate { url, kind } => self.navigate(url, kind),
            // Loads only run inside `navigate`; a Stop seen here is a no-op.
            EngineCommand::Stop | EngineCommand::Shutdown => {}
            EngineCommand::Resize { viewport, scale } => self.set_viewport(viewport, scale),
            EngineCommand::SetVisible(visible) => self.set_visible(visible),
            EngineCommand::Input(event) => self.input(event),
            // Script, focus and color-scheme plumbing arrives with P2-Page.
            EngineCommand::ScrollPosition(_)
            | EngineCommand::SetFocus(_)
            | EngineCommand::SetColorScheme(_)
            | EngineCommand::DialogReply(_) => {}
        }
        self.sync();
    }

    fn set_viewport(&mut self, viewport: Size, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if viewport != self.viewport || scale != self.scale {
            self.viewport = viewport;
            self.scale = scale;
            // Pages notice the media change in `sync`; the crash page just repaints.
            self.frame_dirty = true;
        }
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if !visible {
            // The shell drops the hidden tab's display list; rebuild on show.
            self.frame_dirty = true;
        }
    }

    /// Bring the shell up to date: restyle/relayout after media changes and
    /// emit one frame if the visible shell lacks the current one. Hidden tabs
    /// defer all of this until they are shown again.
    pub fn sync(&mut self) {
        if !self.visible {
            return;
        }
        let media = self.media();
        let frame = match &mut self.content {
            Content::Blank => None,
            Content::Page(page) => {
                if page.media != media {
                    page.styles = self.services.style.compute_styles(&StyleInput {
                        document: &page.doc,
                        author_sheets: &page.sheets,
                        media: &media,
                        text: self.services.text.as_ref(),
                    });
                    page.media = media;
                    page.layout = layout_page(
                        &self.services,
                        &page.doc,
                        &page.styles,
                        &page.images,
                        media.viewport,
                    );
                    self.frame_dirty = true;
                }
                self.frame_dirty.then(|| {
                    (
                        self.services.display.build(&page.layout),
                        page.layout.document_size,
                    )
                })
            }
            Content::Crashed(message) => self.frame_dirty.then(|| {
                (
                    crash_list(&self.services, self.viewport, message),
                    self.viewport,
                )
            }),
        };
        if let Some((list, size)) = frame {
            self.send_frame(list, size);
        }
    }

    fn send_frame(&mut self, list: DisplayList, document_size: Size) {
        self.generation += 1;
        self.frame_dirty = false;
        let frame = Frame {
            display_list: Arc::new(list),
            document_size,
            generation: self.generation,
        };
        self.emit(EngineEvent::FrameReady(frame));
    }

    /// The pipeline panicked: report it and show the crash page.
    fn crash(&mut self, message: String) {
        self.content = Content::Crashed(message.clone());
        self.hover = Hover::default();
        self.frame_dirty = true;
        if let Some(url) = self.loading.take()
            && !self.shutting_down()
        {
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Other(format!("This tab crashed: {message}")),
            });
        }
        let result = panic::catch_unwind(AssertUnwindSafe(|| self.sync()));
        if result.is_err() {
            // Even the crash page could not be built (e.g. the text system
            // panics): send a frame without text.
            let mut list = DisplayList::new(self.viewport, docs::CRASH_BACKGROUND);
            docs::crash_banner(&mut list, self.viewport);
            self.send_frame(list, self.viewport);
        }
    }

    // --- cancellation -----------------------------------------------------

    /// A command arrived while a load is running.
    fn absorb(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::Resize { viewport, scale } => self.set_viewport(viewport, scale),
            EngineCommand::SetVisible(visible) => self.set_visible(visible),
            EngineCommand::Input(InputEvent::MouseMove { pos }) => {
                // Only the latest pointer position matters.
                if let Some(EngineCommand::Input(InputEvent::MouseMove { pos: last })) =
                    self.backlog.back_mut()
                {
                    *last = pos;
                } else {
                    self.backlog
                        .push_back(EngineCommand::Input(InputEvent::MouseMove { pos }));
                }
            }
            other => self.backlog.push_back(other),
        }
    }

    pub fn shutting_down(&self) -> bool {
        self.disconnected || self.backlog.contains(&EngineCommand::Shutdown)
    }

    fn cancel_requested(&self) -> bool {
        self.disconnected
            || self.backlog.iter().any(|c| {
                matches!(
                    c,
                    EngineCommand::Stop | EngineCommand::Shutdown | EngineCommand::Navigate { .. }
                )
            })
    }

    /// Absorb pending commands; `Err` if the load must be abandoned.
    pub fn checkpoint(&mut self) -> Result<(), Cancelled> {
        loop {
            match self.rx.try_recv() {
                Ok(cmd) => self.absorb(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.disconnected = true;
                    break;
                }
            }
        }
        if self.cancel_requested() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    /// Run `work(0..jobs)` on up to [`MAX_PARALLEL`] scoped helper threads
    /// while this thread keeps absorbing commands. On cancellation no new
    /// jobs start, running ones finish and all results are discarded.
    pub fn parallel<T, F>(&mut self, jobs: usize, work: F) -> Result<Vec<T>, Cancelled>
    where
        T: Send,
        F: Fn(usize) -> T + Sync,
    {
        self.checkpoint()?;
        if jobs == 0 {
            return Ok(Vec::new());
        }
        let workers = jobs.min(MAX_PARALLEL);
        let next = AtomicUsize::new(0);
        let finished = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        let results: Mutex<Vec<Option<T>>> = Mutex::new((0..jobs).map(|_| None).collect());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    // Counts this worker as finished even if `work` panics, so
                    // the polling loop below ends and the scope re-raises it.
                    let _done = DoneGuard(&finished);
                    while !cancel.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= jobs {
                            break;
                        }
                        let value = work(i);
                        results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(value);
                    }
                });
            }
            while finished.load(Ordering::Acquire) < workers {
                match self.rx.recv_timeout(POLL_INTERVAL) {
                    Ok(cmd) => {
                        self.absorb(cmd);
                        if self.cancel_requested() {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        self.disconnected = true;
                        cancel.store(true, Ordering::Relaxed);
                        // Nothing more can arrive; let the scope join the workers.
                        break;
                    }
                }
            }
        });
        self.checkpoint()?;
        let results = results.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(results
            .into_iter()
            .map(|r| r.expect("uncancelled job always completes"))
            .collect())
    }
}

struct DoneGuard<'a>(&'a AtomicUsize);

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

/// Full layout of a page.
pub(crate) fn layout_page(
    services: &EngineServices,
    doc: &Document,
    styles: &StyleMap,
    images: &ImageMap,
    viewport: Size,
) -> LayoutTree {
    services.layout.layout(&LayoutInput {
        document: doc,
        styles,
        viewport,
        text: services.text.as_ref(),
        images,
    })
}

fn crash_list(services: &EngineServices, viewport: Size, message: &str) -> DisplayList {
    docs::crash_list(services.text.as_ref(), viewport, message)
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}
