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
use lumen_common::csp::Directive;
use lumen_common::dom::{Document, NodeId};
use lumen_common::image::{DecodedImage, ImageDecoder, ImageRef};
use lumen_common::integrity::Integrity;
use lumen_common::media::MediaService;
use lumen_common::msg::SiteIcon;
use lumen_common::net::{
    CacheMode, Client, Credentials, Destination, Fetcher, Mode, Request, Response, Tainting,
};
use lumen_common::script::{ResourceTiming, ScriptService};
use lumen_common::stored::StoredImage;
use lumen_common::style::{FontFace, StyleEngine, Stylesheet};

use crate::css;
use crate::engine::MAX_PARALLEL;
use crate::images::{CrossOrigin, ImageSource};
use crate::pictures::{Job, prepare};
use crate::scripts;

/// Stack reserved for a fetch helper (stylesheet parsing recurses);
/// address space, only touched pages are committed.
pub(crate) const FETCH_STACK_SIZE: usize = 4 * 1024 * 1024;

/// Shared services and request defaults for subresource fetches.
#[derive(Clone)]
pub(crate) struct FetchCx {
    pub fetcher: Arc<dyn Fetcher>,
    pub decoder: Arc<dyn ImageDecoder>,
    pub style: Arc<dyn StyleEngine>,
    /// The document the requests are made for.
    pub client: Client,
    pub cache: CacheMode,
    /// The document is in quirks mode: sheets it owns accept unitless
    /// lengths in declaration blocks (Quirks Mode §3.2). Set once the
    /// document is parsed; `false` before (and for error pages).
    pub quirks: bool,
    /// Finished subresource fetches of this document, drained into the
    /// script context (`PerformanceResourceTiming`).
    pub timings: Arc<Mutex<Vec<ResourceTiming>>>,
    /// Console errors about subresources, drained with `timings`.
    pub notes: Arc<Mutex<Vec<String>>>,
    /// Compiles fetched classic scripts off the tab thread.
    pub script: Option<Arc<dyn ScriptService>>,
    pub media: Arc<dyn MediaService>,
}

/// The element a subresource is fetched for: its `integrity`, and what a
/// content security policy cares about (nothing is read without one).
#[derive(Clone, Debug, Default)]
pub(crate) struct Asker {
    nonce: String,
    integrity: Option<Arc<Integrity>>,
    /// What is wrong with the `integrity` attribute.
    notes: Vec<String>,
    parser_inserted: bool,
    node: Option<NodeId>,
    /// A `<link crossorigin>`'s requests need the server's permission. (Of
    /// scripts: [`scripts::ScriptFetch`].)
    cors: Option<Credentials>,
}

/// Who put an element into the document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InsertedBy {
    /// The document's own parse, before any script ran.
    Parser,
    /// `document.write`.
    Write,
    Script,
}

impl Asker {
    pub fn of(doc: &Document, node: NodeId, by: InsertedBy) -> Asker {
        let mut asker = Asker::default();
        if let Some(attr) = doc.element(node).and_then(|e| e.attr("integrity")) {
            asker.set_integrity(attr);
        }
        if let Some(cors) = doc
            .element(node)
            .filter(|e| e.is("link"))
            .and_then(|e| e.attr("crossorigin"))
        {
            asker.cors = Some(if cors.eq_ignore_ascii_case("use-credentials") {
                Credentials::Include
            } else {
                Credentials::SameOrigin
            });
        }
        if doc.csp.is_some() {
            doc.usable_nonce(node).clone_into(&mut asker.nonce);
            asker.parser_inserted = by != InsertedBy::Script;
            asker.node = (by == InsertedBy::Parser).then_some(node);
        }
        asker
    }

    pub fn set_integrity(&mut self, attr: &str) {
        let (integrity, notes) = Integrity::parse(attr);
        self.integrity = integrity.map(Arc::new);
        self.notes = notes;
    }

    fn sign(&self, request: &mut Request) {
        request.amend_checks(|check| {
            check.nonce.clone_from(&self.nonce);
            check.parser_inserted = self.parser_inserted;
            if self.parser_inserted && check.directive == Directive::ScriptSrcElem {
                // (The parser asked, no script.)
                check.source.0.clear();
            }
            check.node = self.node;
        });
        if let Some(credentials) = self.cors {
            (request.mode, request.credentials) = (Mode::Cors, credentials);
        }
        if let Some(integrity) = &self.integrity {
            request.set_integrity(integrity.clone());
        }
    }
}

/// `PerformanceResourceTiming.initiatorType` for a fetch destination.
fn initiator(destination: Destination) -> &'static str {
    match destination {
        Destination::Document | Destination::Frame => "other",
        Destination::Style => "link",
        Destination::Image => "img",
        Destination::Script => "script",
        Destination::Font => "css",
        Destination::Track => "track",
        Destination::Other => "fetch",
    }
}

/// Remember a finished subresource for `PerformanceResourceTiming` (bounded
/// here too: pages that never touch `performance` keep at most a
/// browser-sized buffer).
pub(crate) fn record(
    timings: &Mutex<Vec<ResourceTiming>>,
    fetcher: &dyn Fetcher,
    request: &Request,
    tainting: Tainting,
    initiator: &str,
    (start, end): (Instant, Instant),
    len: usize,
) {
    let size = len as u64;
    if let Ok(mut timings) = timings.lock() {
        if timings.len() >= 250 {
            timings.remove(0);
        }
        timings.push(ResourceTiming {
            url: request.url.as_str().to_owned(),
            tainting,
            initiator: initiator.to_owned(),
            start,
            end,
            transfer_size: size,
            encoded_body_size: size,
            decoded_body_size: size,
            fetch: fetcher.timing(request).filter(|t| t.response >= start),
        });
    }
}

impl FetchCx {
    /// GET `url` for `destination`; `None` on transport errors and non-2xx.
    pub fn get(&self, url: &Url, destination: Destination) -> Option<Response> {
        self.get_for(&Asker::default(), url, destination)
    }

    /// [`Self::get`] for the element `asker`.
    pub fn get_for(&self, asker: &Asker, url: &Url, destination: Destination) -> Option<Response> {
        self.send(self.request(asker, url, destination))
    }

    pub fn request(&self, asker: &Asker, url: &Url, destination: Destination) -> Request {
        let mut request = Request::from_client(url.clone(), destination, &self.client);
        asker.sign(&mut request);
        self.note(&asker.notes);
        request
    }

    fn note(&self, notes: &[String]) {
        if !notes.is_empty()
            && let Ok(mut list) = self.notes.lock()
        {
            list.extend_from_slice(notes);
        }
    }

    pub fn send(&self, mut request: Request) -> Option<Response> {
        request.cache = self.cache;
        let started = Instant::now();
        let response = self
            .fetcher
            .fetch(&request)
            .ok()
            .filter(Response::is_success);
        let ended = Instant::now();
        if let Some(response) = &response {
            record(
                &self.timings,
                &*self.fetcher,
                &request,
                response.tainting,
                initiator(request.destination),
                (started, ended),
                response.body.len(),
            );
        }
        response.filter(|response| {
            let verdict = request.verify(response);
            if let Err(why) = &verdict {
                self.note(std::slice::from_ref(why));
            }
            verdict.is_ok()
        })
    }

    /// `@font-face` source: a CORS request (the fetcher's rules for
    /// [`Destination::Font`]). The raw bytes: the text system sniffs and
    /// decodes them.
    pub fn font(&self, url: &Url) -> Option<Vec<u8>> {
        self.get(url, Destination::Font).map(|r| r.body)
    }

    /// The decoded image. A cross-origin one is origin-clean only when it was
    /// requested with CORS (which fails altogether if the server does not
    /// allow it). As in Chrome, neither is an SVG with a `<foreignObject>`,
    /// unless it is a `data:` URL.
    pub fn image(&self, source: &ImageSource) -> Option<ImageRef> {
        let mut request =
            Request::from_client(source.url.clone(), Destination::Image, &self.client);
        (request.mode, request.credentials) = match source.cross_origin {
            CrossOrigin::None => (Mode::NoCors, Credentials::Include),
            CrossOrigin::Anonymous => (Mode::Cors, Credentials::SameOrigin),
            CrossOrigin::UseCredentials => (Mode::Cors, Credentials::Include),
        };
        let response = self.send(request)?;
        // (An SVG is UTF-8; other images stop being that at once.)
        let foreign_object = response.url.scheme() != "data"
            && std::str::from_utf8(&response.body).is_ok()
            && response.body.windows(13).any(|w| w == b"foreignObject");
        let content_type = response.content_type().map(str::to_owned);
        let mut image =
            DecodedImage::open(response.body, content_type.as_deref(), &self.decoder).ok()?;
        let foreign_object = foreign_object && image.vector.is_some();
        image.origin_clean = response.tainting != Tainting::Opaque && !foreign_object;
        Some(Arc::new(image))
    }
}

/// What a finished job is for.
pub(crate) enum Target {
    /// Every `<img>` whose chosen source is this URL.
    Image(ImageSource),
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
    /// The document's icon (does not delay `load`).
    Icon(Url),
    /// Source `source` of an `@font-face` rule (raw bytes, registered by
    /// the tab thread, which tries the next source on failure).
    Font { face: FontFace, source: usize },
}

/// What a job does on its helper thread.
pub(crate) enum Work {
    Image(ImageSource),
    Icon(Url),
    Font(Url),
    Script {
        url: Url,
        fetch: scripts::ScriptFetch,
        fallback: &'static Encoding,
        /// A classic script: compiled here before the tab thread gets it.
        classic: bool,
    },
    /// A `<link>` sheet and its imports.
    Tree {
        asker: Asker,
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
    Icon(Option<(u32, SiteIcon)>),
    /// [`Loader::decode`] is done.
    Picture(ImageRef),
    Script(Option<scripts::ScriptSource>),
    Sheets(Vec<Arc<dyn Stylesheet>>),
    Font(Option<Vec<u8>>),
}

impl Work {
    fn failed(&self) -> Payload {
        match self {
            Work::Image(_) => Payload::Image(None),
            Work::Icon(_) => Payload::Icon(None),
            Work::Script { .. } => Payload::Script(None),
            Work::Tree { .. } | Work::Imports { .. } => Payload::Sheets(Vec::new()),
            Work::Font(_) => Payload::Font(None),
        }
    }

    fn run(self, cx: &FetchCx) -> Payload {
        match self {
            Work::Image(source) => Payload::Image(cx.image(&source)),
            Work::Icon(url) => Payload::Icon(crate::icons::fetch(cx, &url)),
            Work::Font(url) => Payload::Font(cx.font(&url)),
            Work::Script {
                url,
                fetch,
                fallback,
                classic,
            } => {
                let source = scripts::fetch_script(cx, &url, &fetch, fallback);
                if classic && let (Some(source), Some(script)) = (&source, &cx.script) {
                    // Script-inserted scripts run as soon as they arrive:
                    // compile first, so the tab thread only runs them.
                    script.precompile_classic(&source.text, &url, true, true);
                }
                Payload::Script(source)
            }
            Work::Tree {
                asker,
                url,
                media,
                fallback,
            } => Payload::Sheets(css::fetch_link(cx, &asker, &url, &media, fallback)),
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
    /// With the position of the parser ([`Client::parser`]).
    queue: VecDeque<(Target, Work, Option<usize>)>,
    /// Helper threads running (of any epoch).
    running: usize,
    /// Pictures being decoded (of any epoch).
    decoding: usize,
    /// Bumped by [`Loader::cancel`]; older results are ignored.
    epoch: u64,
    /// Images queued or in flight in the current epoch.
    images: HashSet<ImageSource>,
    /// Scripts that script inserted, on their way.
    scripts: usize,
    /// Links whose sheets are being fetched, once per fetch.
    sheets: Vec<NodeId>,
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
            decoding: 0,
            epoch: 0,
            images: HashSet::new(),
            scripts: 0,
            sheets: Vec::new(),
            fonts: 0,
        }
    }

    pub fn cx(&self) -> &FetchCx {
        &self.cx
    }

    /// The document's policies changed.
    pub fn set_client(&mut self, client: Client) {
        self.cx.client = client;
    }

    pub fn push(&mut self, target: Target, work: Work) {
        match &target {
            Target::Image(source) => {
                self.images.insert(source.clone());
            }
            Target::Font { .. } => self.fonts += 1,
            Target::Script { .. } => self.scripts += 1,
            Target::Sheet {
                element,
                inline: false,
                ..
            } => self.sheets.push(*element),
            _ => {}
        }
        let parser = self.cx.client.csp.as_ref().map(|csp| csp.position());
        self.queue.push_back((target, work, parser));
        self.pump();
    }

    fn pump(&mut self) {
        while self.running < MAX_PARALLEL
            && let Some((target, work, parser)) = self.queue.pop_front()
        {
            self.running += 1;
            // The job travels over a channel so it is still ours if the
            // thread cannot be spawned; then it runs right here instead.
            let (job_tx, job_rx) = mpsc::channel::<(Target, Work)>();
            let (tx, mut cx, epoch) = (self.tx.clone(), self.cx.clone(), self.epoch);
            cx.client.parser = parser;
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

    /// Decode a picture that arrived for mip level `level` before the page
    /// gets it (as [`Payload::Picture`]).
    pub fn decode(&mut self, target: Target, image: ImageRef, stored: Arc<StoredImage>, level: u8) {
        if let Target::Image(source) = &target {
            self.images.insert(source.clone());
        }
        self.decoding += 1;
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        let done = move || {
            let payload = Payload::Picture(image);
            let _ = tx.send(Done {
                epoch,
                target,
                payload,
            });
        };
        prepare(Job::arrival(stored, level, done), true);
    }

    /// Finished jobs of the current epoch, in completion order.
    pub fn drain(&mut self) -> Vec<(Target, Payload)> {
        let mut out = Vec::new();
        while let Ok(done) = self.rx.try_recv() {
            let ran = match done.payload {
                Payload::Picture(_) => &mut self.decoding,
                _ => &mut self.running,
            };
            *ran = ran.saturating_sub(1);
            if done.epoch != self.epoch {
                continue;
            }
            match &done.target {
                Target::Image(source) => {
                    self.images.remove(source);
                }
                Target::Font { .. } => self.fonts = self.fonts.saturating_sub(1),
                Target::Script { .. } => self.scripts = self.scripts.saturating_sub(1),
                Target::Sheet {
                    element,
                    inline: false,
                    ..
                } => {
                    if let Some(i) = self.sheets.iter().position(|e| e == element) {
                        self.sheets.swap_remove(i);
                    }
                }
                _ => {}
            }
            out.push((done.target, done.payload));
        }
        self.pump();
        out
    }

    pub fn busy(&self) -> bool {
        self.running + self.decoding > 0 || !self.queue.is_empty()
    }

    /// Image and web-font fetches (fonts delay `load` in browsers too).
    pub fn pending_images(&self) -> usize {
        self.images.len() + self.fonts
    }

    /// The document's `load` event still waits for a fetch.
    pub fn delays_load(&self) -> bool {
        self.pending_images() + self.sheets.len() + self.scripts > 0
    }

    /// A link among the document's first `parsed` nodes waits for its sheet.
    pub fn loading_sheet_of(&self, parsed: usize) -> bool {
        self.sheets.iter().any(|e| e.index() < parsed)
    }

    pub fn is_loading_image(&self, source: &ImageSource) -> bool {
        self.images.contains(source)
    }

    /// Stop: drop queued jobs and ignore results of running ones.
    pub fn cancel(&mut self) {
        self.epoch += 1;
        self.queue.clear();
        self.images.clear();
        self.fonts = 0;
        self.sheets.clear();
        self.scripts = 0;
    }
}
