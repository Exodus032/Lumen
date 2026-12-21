//! Background subresource fetches of a live document: images (`<img>` and
//! CSS images, fetched and decoded), script-inserted external scripts and
//! stylesheets. At most
//! [`MAX_PARALLEL`] helper threads run per tab; further jobs queue. Results
//! come back over a channel the tab thread polls every 10 ms while jobs are
//! in flight (no extra thread per tab when idle).

use std::collections::{HashSet, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use encoding_rs::Encoding;
use lumen_common::Url;
use lumen_common::dom::NodeId;
use lumen_common::image::{ImageDecoder, ImageRef};
use lumen_common::net::{CacheMode, Credentials, Destination, Fetcher, Request, Response};
use lumen_common::script::{ResourceTiming, ScriptService};
use lumen_common::style::{FontFace, StyleEngine, Stylesheet};

use crate::css;
use crate::engine::MAX_PARALLEL;
use crate::scripts;

/// Stack reserved for a fetch helper (stylesheet parsing recurses);
/// address space, only touched pages are committed.
const FETCH_STACK_SIZE: usize = 4 * 1024 * 1024;

/// Shared services and request defaults for subresource fetches.
#[derive(Clone)]
pub(crate) struct FetchCx {
    pub fetcher: Arc<dyn Fetcher>,
    pub decoder: Arc<dyn ImageDecoder>,
    pub style: Arc<dyn StyleEngine>,
    pub referrer: Url,
    /// Top-level browsing context URL (third-party cookie partitioning);
    /// differs from `referrer` inside an iframe.
    pub top_level: Url,
    pub cache: CacheMode,
    /// The document is in quirks mode: sheets it owns accept unitless
    /// lengths in declaration blocks (Quirks Mode §3.2). Set once the
    /// document is parsed; `false` before (and for error pages).
    pub quirks: bool,
    /// Finished subresource fetches of this document, drained into the
    /// script context (`PerformanceResourceTiming`).
    pub timings: Arc<Mutex<Vec<ResourceTiming>>>,
    /// Compiles fetched classic scripts off the tab thread.
    pub script: Option<Arc<dyn ScriptService>>,
}

/// `PerformanceResourceTiming.initiatorType` for a fetch destination.
fn initiator(destination: Destination) -> &'static str {
    match destination {
        Destination::Document => "other",
        Destination::Style => "link",
        Destination::Image => "img",
        Destination::Script => "script",
        Destination::Font => "css",
        Destination::Other => "fetch",
    }
}

impl FetchCx {
    /// Remember a finished subresource for `PerformanceResourceTiming`
    /// (bounded here too: pages that never touch `performance` keep at most
    /// a browser-sized buffer).
    fn record(
        &self,
        url: &Url,
        destination: Destination,
        start: Instant,
        end: Instant,
        len: usize,
    ) {
        let size = len as u64;
        if let Ok(mut timings) = self.timings.lock() {
            if timings.len() >= 250 {
                timings.remove(0);
            }
            timings.push(ResourceTiming {
                url: url.as_str().to_owned(),
                initiator: initiator(destination).to_owned(),
                start,
                end,
                transfer_size: size,
                encoded_body_size: size,
                decoded_body_size: size,
            });
        }
    }

    /// GET `url` for `destination`; `None` on transport errors and non-2xx.
    pub fn get(&self, url: &Url, destination: Destination) -> Option<Response> {
        let mut request = Request::get(url.clone(), destination);
        request.referrer = Some(self.referrer.clone());
        request.top_level = Some(self.top_level.clone());
        request.cache = self.cache;
        let started = Instant::now();
        let response = self
            .fetcher
            .fetch(&request)
            .ok()
            .filter(Response::is_success);
        let ended = Instant::now();
        if let Some(response) = &response {
            self.record(url, destination, started, ended, response.body.len());
        }
        response
    }

    /// `@font-face` source: a CORS request (`Origin` on cross-origin ones,
    /// no cookies there, `Access-Control-Allow-Origin` must allow the
    /// document's origin, as browsers require for fonts). The raw bytes: the
    /// text system sniffs and decodes them.
    pub fn font(&self, url: &Url) -> Option<Vec<u8>> {
        let origin = self.referrer.origin();
        let cross_origin = url.origin() != origin && url.scheme() != "data";
        let mut request = Request::get(url.clone(), Destination::Font);
        request.referrer = Some(self.referrer.clone());
        request.top_level = Some(self.top_level.clone());
        request.cache = self.cache;
        if cross_origin {
            request.credentials = Credentials::Omit;
            request
                .headers
                .push(("Origin".to_owned(), origin.ascii_serialization()));
        }
        let started = Instant::now();
        let response = self
            .fetcher
            .fetch(&request)
            .ok()
            .filter(Response::is_success);
        let ended = Instant::now();
        let response = response?;
        self.record(url, Destination::Font, started, ended, response.body.len());
        if cross_origin {
            let allowed = response
                .header("access-control-allow-origin")
                .map(str::trim)
                .is_some_and(|a| a == "*" || a == origin.ascii_serialization());
            if !allowed {
                return None;
            }
        }
        Some(response.body)
    }

    pub fn image(&self, url: &Url) -> Option<ImageRef> {
        let response = self.get(url, Destination::Image)?;
        let image = self
            .decoder
            .decode(&response.body, response.content_type())
            .ok()?;
        Some(Arc::new(image))
    }
}

/// What a finished job is for.
pub(crate) enum Target {
    /// Every `<img>` whose chosen source is this URL.
    Image(Url),
    /// A `background-image`/`mask-image` URL (does not delay `load`).
    CssImage(Url),
    Script {
        node: NodeId,
        kind: crate::scripts::ScriptKind,
        url: Url,
    },
    /// The `SheetSource` with this element and key; `inline`: the result
    /// holds only the imports of a `<style>` sheet.
    Sheet {
        element: NodeId,
        key: u64,
        inline: bool,
    },
    /// Source `source` of an `@font-face` rule (raw bytes, registered by
    /// the tab thread, which tries the next source on failure).
    Font { face: FontFace, source: usize },
}

/// What a job does on its helper thread.
pub(crate) enum Work {
    Image(Url),
    Font(Url),
    Script {
        url: Url,
        charset: Option<String>,
        fallback: &'static Encoding,
        /// A classic script: compiled here before the tab thread gets it.
        classic: bool,
    },
    /// A `<link>` sheet and its imports.
    Tree {
        url: Url,
        media: Vec<String>,
        fallback: &'static Encoding,
    },
    /// The imports of an already parsed `<style>` sheet.
    Imports {
        sheet: Arc<dyn Stylesheet>,
        media: Vec<String>,
        fallback: &'static Encoding,
    },
}

pub(crate) enum Payload {
    Image(Option<ImageRef>),
    Script(Option<String>),
    Sheets(Vec<Arc<dyn Stylesheet>>),
    Font(Option<Vec<u8>>),
}

impl Work {
    fn failed(&self) -> Payload {
        match self {
            Work::Image(_) => Payload::Image(None),
            Work::Script { .. } => Payload::Script(None),
            Work::Tree { .. } | Work::Imports { .. } => Payload::Sheets(Vec::new()),
            Work::Font(_) => Payload::Font(None),
        }
    }

    fn run(self, cx: &FetchCx) -> Payload {
        match self {
            Work::Image(url) => Payload::Image(cx.image(&url)),
            Work::Font(url) => Payload::Font(cx.font(&url)),
            Work::Script {
                url,
                charset,
                fallback,
                classic,
            } => {
                let source = scripts::fetch_script(cx, &url, charset.as_deref(), fallback);
                if classic && let (Some(source), Some(script)) = (&source, &cx.script) {
                    // Script-inserted scripts run as soon as they arrive:
                    // compile first, so the tab thread only runs them.
                    script.precompile_classic(source, &url, true, true);
                }
                Payload::Script(source)
            }
            Work::Tree {
                url,
                media,
                fallback,
            } => {
                let mut chain = vec![url.clone()];
                Payload::Sheets(css::fetch_tree(cx, &url, &media, fallback, &mut chain, 0))
            }
            Work::Imports {
                sheet,
                media,
                fallback,
            } => Payload::Sheets(css::imports_of(
                cx,
                &sheet,
                &media,
                fallback,
                &mut Vec::new(),
                0,
            )),
        }
    }
}

/// Run a job; a panicking fetcher/decoder/parser counts as a failed fetch.
fn run_guarded(work: Work, cx: &FetchCx) -> Payload {
    let failed = work.failed();
    panic::catch_unwind(AssertUnwindSafe(|| work.run(cx))).unwrap_or(failed)
}

struct Done {
    epoch: u64,
    target: Target,
    payload: Payload,
}

pub(crate) struct Loader {
    cx: FetchCx,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    queue: VecDeque<(Target, Work)>,
    /// Helper threads running (of any epoch).
    running: usize,
    /// Bumped by [`Loader::cancel`]; older results are ignored.
    epoch: u64,
    /// Image URLs queued or in flight in the current epoch.
    images: HashSet<Url>,
    /// `@font-face` fetches queued or in flight in the current epoch.
    fonts: usize,
}

impl Loader {
    pub fn new(cx: FetchCx) -> Loader {
        let (tx, rx) = mpsc::channel();
        Loader {
            cx,
            tx,
            rx,
            queue: VecDeque::new(),
            running: 0,
            epoch: 0,
            images: HashSet::new(),
            fonts: 0,
        }
    }

    pub fn cx(&self) -> &FetchCx {
        &self.cx
    }

    pub fn push(&mut self, target: Target, work: Work) {
        match &target {
            Target::Image(url) => {
                self.images.insert(url.clone());
            }
            Target::Font { .. } => self.fonts += 1,
            _ => {}
        }
        self.queue.push_back((target, work));
        self.pump();
    }

    fn pump(&mut self) {
        while self.running < MAX_PARALLEL
            && let Some((target, work)) = self.queue.pop_front()
        {
            self.running += 1;
            // The job travels over a channel so it is still ours if the
            // thread cannot be spawned; then it runs right here instead.
            let (job_tx, job_rx) = mpsc::channel::<(Target, Work)>();
            let (tx, cx, epoch) = (self.tx.clone(), self.cx.clone(), self.epoch);
            let spawned = std::thread::Builder::new()
                .name("lumen-fetch".to_owned())
                .stack_size(FETCH_STACK_SIZE)
                .spawn(move || {
                    if let Ok((target, work)) = job_rx.recv() {
                        let payload = run_guarded(work, &cx);
                        let _ = tx.send(Done {
                            epoch,
                            target,
                            payload,
                        });
                    }
                });
            if spawned.is_ok() {
                let _ = job_tx.send((target, work));
            } else {
                let payload = run_guarded(work, &self.cx);
                let _ = self.tx.send(Done {
                    epoch,
                    target,
                    payload,
                });
            }
        }
    }

    /// Finished jobs of the current epoch, in completion order.
    pub fn drain(&mut self) -> Vec<(Target, Payload)> {
        let mut out = Vec::new();
        while let Ok(done) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            if done.epoch != self.epoch {
                continue;
            }
            match &done.target {
                Target::Image(url) => {
                    self.images.remove(url);
                }
                Target::Font { .. } => self.fonts = self.fonts.saturating_sub(1),
                _ => {}
            }
            out.push((done.target, done.payload));
        }
        self.pump();
        out
    }

    pub fn busy(&self) -> bool {
        self.running > 0 || !self.queue.is_empty()
    }

    /// Image and web-font fetches the document's `load` event still waits
    /// for (fonts delay `load` in browsers too).
    pub fn pending_images(&self) -> usize {
        self.images.len() + self.fonts
    }

    pub fn is_loading_image(&self, url: &Url) -> bool {
        self.images.contains(url)
    }

    /// Stop: drop queued jobs and ignore results of running ones.
    pub fn cancel(&mut self) {
        self.epoch += 1;
        self.queue.clear();
        self.images.clear();
        self.fonts = 0;
    }
}
