//! The network of a site's process: [`RemoteFetcher`] there asks, and
//! [`Network`] in the browser process does it, after [`crate::guard`] agreed.
//!
//! A body comes in parts, and only so much of it that the other side has room
//! for ([`WINDOW`]): a page that does not read does not fill the memory.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use lumen_common::blocking::{Everywhere, Hidden};
use lumen_common::csp::{Csp, ViolationText};
use lumen_common::net::*;
use lumen_common::rtc::{Net, RtcService};
use lumen_common::{Error, Result, Url};

use crate::calls::{Call, Calls, Line, RemoteNet, Said};
use crate::choice;
use crate::guard::{self, Site};
use crate::keep::{Got, Want};
use crate::wire::{self, Get, Put, Wire, get_bytes, put_bytes};

/// Most of a body that is on its way.
const WINDOW: usize = 1 << 20;

/// The parts of a body.
const PART: usize = 128 << 10;

/// So much of a body decides whether its page may have it
/// ([`guard::hides`]).
const LOOK: usize = 1024;

/// Most requests of one process that the browser works on at a time. Others
/// wait there.
const AT_ONCE: usize = 64;

/// Most connections (`WebSocket`, `EventSource`) of one process.
const MOST_SOCKETS: usize = 512;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl Wire for Bytes {
    fn put(&self, to: &mut Put<'_>) {
        put_bytes(&self.0, to);
    }
    fn get(from: &mut Get<'_>) -> wire::Result<Bytes> {
        get_bytes(from).map(Bytes)
    }
}

/// A site's process → the browser. `id` is whatever the process likes; the
/// answers carry it.
#[derive(Debug)]
pub enum Ask {
    Fetch {
        id: u64,
        request: Box<Request>,
    },
    /// So many bytes of the body were taken.
    Taken {
        id: u64,
        bytes: usize,
    },
    /// Nobody waits for it any longer.
    Stop {
        id: u64,
    },
    Cookies {
        id: u64,
        client: Client,
    },
    SetCookie {
        client: Client,
        cookie: String,
    },
    Socket {
        id: u64,
        url: Url,
        protocols: Vec<String>,
        client: Client,
    },
    SocketSay {
        id: u64,
        command: WebSocketCommand,
    },
    Events {
        id: u64,
        url: Url,
        with_credentials: bool,
        client: Client,
    },
    /// See [`crate::keep`].
    Want {
        id: u64,
        want: Want,
    },
    /// See [`crate::calls`].
    Call {
        id: u64,
        call: Call,
    },
    /// What the blocker hides in the document at `page`; `known`: the number
    /// of the [`Everywhere`] that is here already.
    Hidden {
        id: u64,
        page: Url,
        top: Url,
        known: u64,
    },
    /// [`Fetcher::hidden_by_name`].
    HiddenNames {
        id: u64,
        page: Url,
        top: Url,
        names: Vec<u32>,
    },
}
choice!(Ask {
    0 => Fetch { id, request },
    1 => Taken { id, bytes },
    2 => Stop { id },
    3 => Cookies { id, client },
    4 => SetCookie { client, cookie },
    5 => Socket { id, url, protocols, client },
    6 => SocketSay { id, command },
    7 => Events { id, url, with_credentials, client },
    8 => Want { id, want },
    9 => Call { id, call },
    10 => Hidden { id, page, top, known },
    11 => HiddenNames { id, page, top, names },
});

/// The browser → a site's process.
#[derive(Debug)]
pub enum Tell {
    Head {
        id: u64,
        head: ResponseHead,
    },
    Part {
        id: u64,
        bytes: Bytes,
    },
    End {
        id: u64,
        result: std::result::Result<u8, Error>,
        timing: Option<FetchTiming>,
        /// What the request's policies refused, by [`Request::checks`].
        violations: Vec<Vec<ViolationText>>,
    },
    Cookies {
        id: u64,
        cookies: String,
    },
    SocketEvent {
        id: u64,
        event: WebSocketEvent,
    },
    ServerEvent {
        id: u64,
        event: EventSourceEvent,
    },
    Got {
        id: u64,
        got: Got,
    },
    Call {
        id: u64,
        said: Said,
    },
    /// The connection is over; nothing more comes.
    Closed {
        id: u64,
    },
    Hidden {
        id: u64,
        hidden: Option<Hidden>,
    },
    HiddenNames {
        id: u64,
        css: String,
    },
}
choice!(Tell {
    0 => Head { id, head },
    1 => Part { id, bytes },
    2 => End { id, result, timing, violations },
    3 => Cookies { id, cookies },
    4 => SocketEvent { id, event },
    5 => ServerEvent { id, event },
    6 => Closed { id },
    7 => Got { id, got },
    8 => Call { id, said },
    9 => Hidden { id, hidden },
    10 => HiddenNames { id, css },
});

/// Sends to the other process; `false` when it is gone.
pub type Send<T> = Arc<dyn Fn(T) -> bool + std::marker::Send + Sync>;

type Waker = Option<Arc<dyn Fn() + std::marker::Send + Sync>>;

// --- the site's process ------------------------------------------------------

enum Waiting {
    Fetch(Sender<Tell>),
    Cookies(Sender<String>),
    Hidden(Sender<Option<Hidden>>),
    Want(Box<dyn FnOnce(Got) + std::marker::Send>),
    Socket(lumen_common::queue::Sender<WebSocketEvent>, Waker),
    Events(lumen_common::queue::Sender<EventSourceEvent>, Waker),
}

/// Most addresses whose [`FetchTiming`] is remembered.
const TIMINGS: usize = 256;

/// The [`Fetcher`] of a process without a network.
pub struct RemoteFetcher {
    site: Site,
    /// For what needs no rights: `blob:`, `data:`, `about:`.
    local: Arc<dyn Fetcher>,
    send: Send<Ask>,
    waiting: Mutex<HashMap<u64, Waiting>>,
    timings: Mutex<VecDeque<(Url, FetchTiming)>>,
    /// The last one the browser sent.
    everywhere: Mutex<Option<Arc<Everywhere>>>,
    /// For connections between browsers.
    net: Arc<RemoteNet>,
    rtc: OnceLock<Box<dyn RtcService>>,
}

pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn gone() -> Error {
    Error::Network("the browser process does not answer".to_owned())
}

impl RemoteFetcher {
    pub fn new(site: Site, local: Arc<dyn Fetcher>, send: Send<Ask>) -> Arc<RemoteFetcher> {
        Arc::new(RemoteFetcher {
            site,
            local,
            net: RemoteNet::new(Arc::clone(&send)),
            send,
            waiting: Mutex::default(),
            timings: Mutex::default(),
            everywhere: Mutex::default(),
            rtc: OnceLock::new(),
        })
    }

    /// `make` builds what connects to other browsers over the browser's
    /// network.
    pub fn set_rtc(&self, make: impl FnOnce(Arc<dyn Net>) -> Box<dyn RtcService>) {
        let _ = self.rtc.set(make(Arc::new(Line(Arc::clone(&self.net)))));
    }

    /// An answer of the browser.
    pub fn told(&self, tell: Tell) {
        let id = match &tell {
            Tell::Head { id, .. }
            | Tell::Part { id, .. }
            | Tell::End { id, .. }
            | Tell::Cookies { id, .. }
            | Tell::SocketEvent { id, .. }
            | Tell::ServerEvent { id, .. }
            | Tell::Got { id, .. }
            | Tell::Call { id, .. }
            | Tell::Hidden { id, .. }
            | Tell::HiddenNames { id, .. }
            | Tell::Closed { id } => *id,
        };
        let tell = match tell {
            Tell::Got { got, .. } => {
                let then = lock(&self.waiting).remove(&id);
                if let Some(Waiting::Want(then)) = then {
                    then(got);
                }
                return;
            }
            Tell::Call { said, .. } => return self.net.told(id, said),
            tell => tell,
        };
        let mut waiting = lock(&self.waiting);
        let over = matches!(
            tell,
            Tell::End { .. }
                | Tell::Cookies { .. }
                | Tell::Hidden { .. }
                | Tell::HiddenNames { .. }
                | Tell::Closed { .. }
        );
        let wake = match (waiting.get(&id), tell) {
            (Some(Waiting::Fetch(to)), tell) => {
                let _ = to.send(tell);
                None
            }
            (
                Some(Waiting::Cookies(to)),
                Tell::Cookies { cookies: text, .. } | Tell::HiddenNames { css: text, .. },
            ) => {
                let _ = to.send(text);
                None
            }
            (Some(Waiting::Hidden(to)), Tell::Hidden { hidden, .. }) => {
                let _ = to.send(hidden);
                None
            }
            (Some(Waiting::Socket(to, wake)), Tell::SocketEvent { event, .. }) => {
                let bytes = match &event {
                    WebSocketEvent::Text(text) => text.len(),
                    WebSocketEvent::Binary(bytes) => bytes.len(),
                    _ => 0,
                };
                let _ = to.send(event, bytes);
                wake.clone()
            }
            (Some(Waiting::Events(to, wake)), Tell::ServerEvent { event, .. }) => {
                let bytes = match &event {
                    EventSourceEvent::Message { data, .. } => data.len(),
                    _ => 0,
                };
                let _ = to.send(event, bytes);
                wake.clone()
            }
            _ => None,
        };
        if over {
            waiting.remove(&id);
        }
        drop(waiting);
        if let Some(wake) = wake {
            wake();
        }
    }

    /// `then` gets the answer, or [`Got::Nothing`] if there is none; it must
    /// not wait.
    pub fn want(&self, want: Want, then: Box<dyn FnOnce(Got) + std::marker::Send>) {
        let id = next_id();
        lock(&self.waiting).insert(id, Waiting::Want(then));
        if !(self.send)(Ask::Want { id, want })
            && let Some(Waiting::Want(then)) = lock(&self.waiting).remove(&id)
        {
            then(Got::Nothing);
        }
    }

    /// Ask and wait.
    pub fn get(&self, want: Want) -> Got {
        let (to, got) = channel();
        let then = move |got| {
            let _ = to.send(got);
        };
        self.want(want, Box::new(then));
        got.recv().unwrap_or(Got::Nothing)
    }

    /// The browser is gone: nobody waits any longer.
    pub fn over(&self) {
        let waiting = std::mem::take(&mut *lock(&self.waiting));
        drop(waiting);
        self.net.over();
    }

    /// Ask for `request` and hand the head and the parts to `head` and
    /// `part`; each says whether to go on.
    fn run(
        &self,
        request: &Request,
        head: &mut dyn FnMut(ResponseHead) -> bool,
        part: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<()> {
        let id = next_id();
        let (to, answers) = channel();
        lock(&self.waiting).insert(id, Waiting::Fetch(to));
        // (The browser's end adds headers and follows redirects: what the
        // developer tools hear here is what the page's own engine knows.)
        let watch = request.watch.as_ref().map(|w| &w.0);
        if let Some(watch) = watch {
            watch.sent(&request.url, request.method, &request.headers);
        }
        let mut head = |h: ResponseHead| {
            if let Some(watch) = watch {
                watch.answered(h.status, &h.headers, "");
            }
            head(h)
        };
        let ask = Ask::Fetch {
            id,
            request: Box::new(request.clone()),
        };
        let result = if (self.send)(ask) {
            self.gather(id, request, &answers, &mut head, part)
        } else {
            Err(gone())
        };
        // (Still there: it was stopped here.)
        if lock(&self.waiting).remove(&id).is_some() {
            (self.send)(Ask::Stop { id });
        }
        result
    }

    fn gather(
        &self,
        id: u64,
        request: &Request,
        answers: &Receiver<Tell>,
        head: &mut dyn FnMut(ResponseHead) -> bool,
        part: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<()> {
        loop {
            match answers.recv().map_err(|_| gone())? {
                Tell::Head { head: h, .. } => {
                    if !head(h) {
                        return Ok(());
                    }
                }
                Tell::Part { bytes, .. } => {
                    if !part(&bytes.0) {
                        return Ok(());
                    }
                    let bytes = bytes.0.len();
                    (self.send)(Ask::Taken { id, bytes });
                }
                Tell::End {
                    result,
                    timing,
                    violations,
                    ..
                } => {
                    for (check, found) in request.checks.iter().zip(violations) {
                        check.csp.violated(found);
                    }
                    if let Some(timing) = timing {
                        let mut timings = lock(&self.timings);
                        if timings.len() == TIMINGS {
                            timings.pop_front();
                        }
                        timings.push_back((request.url.clone(), timing));
                    }
                    return result.map(|_| ());
                }
                _ => return Err(gone()),
            }
        }
    }

    fn is_local(&self, request: &Request) -> bool {
        // (The browser's own pages are not shown here: this one only hears that
        // its tab goes there.)
        if request.destination == Destination::Document && is_internal_page(&request.url) {
            return false;
        }
        // (A tab that another site sent to `about:blank` is that site's.)
        if let Initiator::Origin(source) = &request.initiator
            && request.destination == Destination::Document
            && source.origin.is_tuple()
            && !self.site.has_origin(source)
        {
            return false;
        }
        let asked = ["http", "https", "file", "lumen-file", "lumen-point"];
        !asked.contains(&request.url.scheme())
    }
}

/// Where the parts of a body go that became a file ([`Request::divert`]).
fn divert(request: &Request, head: &ResponseHead) -> Option<std::sync::mpsc::SyncSender<BodyPart>> {
    request.divert.as_ref().and_then(|divert| (divert.0)(head))
}

impl Fetcher for RemoteFetcher {
    fn fetch(&self, request: &Request) -> Result<Response> {
        if self.is_local(request) {
            return self.local.fetch(request);
        }
        let mut response: Option<Response> = None;
        let mut file = None;
        let mut head = |head: ResponseHead| {
            file = divert(request, &head);
            response = Some(Response {
                url: head.url,
                status: head.status,
                headers: head.headers,
                body: Vec::new(),
                tainting: head.tainting,
            });
            file.is_none()
        };
        let mut body = Vec::new();
        let result = self.run(request, &mut head, &mut |part| {
            body.extend_from_slice(part);
            true
        });
        if file.is_some() {
            return Err(Error::Diverted);
        }
        result?;
        let mut response = response.ok_or_else(gone)?;
        response.body = body;
        Ok(response)
    }

    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        if self.is_local(request) {
            return self.local.timing(request);
        }
        let timings = lock(&self.timings);
        let last = timings.iter().rfind(|(url, _)| *url == request.url);
        last.map(|(_, timing)| timing.clone())
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        if self.is_local(request) {
            return self.local.fetch_stream(request, out);
        }
        // (One of them at a time.)
        let out = std::cell::RefCell::new(out);
        self.run(
            request,
            &mut |head| out.borrow_mut().head(head),
            &mut |part| out.borrow_mut().chunk(part),
        )
    }

    fn rtc(&self) -> Option<&dyn RtcService> {
        self.rtc.get().map(|rtc| &**rtc)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.local.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.local.revoke_blob(url);
    }

    fn document_cookies(&self, client: &Client) -> String {
        let id = next_id();
        let (to, answer) = channel();
        lock(&self.waiting).insert(id, Waiting::Cookies(to));
        let client = client.clone();
        if !(self.send)(Ask::Cookies { id, client }) {
            lock(&self.waiting).remove(&id);
            return String::new();
        }
        answer.recv().unwrap_or_default()
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<Hidden> {
        let id = next_id();
        let (to, answer) = channel();
        lock(&self.waiting).insert(id, Waiting::Hidden(to));
        let kept = lock(&self.everywhere).clone();
        let ask = Ask::Hidden {
            id,
            page: page.clone(),
            top: top.clone(),
            known: kept.as_ref().map_or(0, |e| e.number),
        };
        if !(self.send)(ask) {
            lock(&self.waiting).remove(&id);
            return None;
        }
        let mut hidden = answer.recv().ok()??;
        if let Some(came) = &mut hidden.everywhere {
            match kept.filter(|k| k.number == came.number) {
                // (Only its number came.)
                Some(kept) => *came = kept,
                None => *lock(&self.everywhere) = Some(Arc::clone(came)),
            }
        }
        Some(hidden)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        let id = next_id();
        let (to, answer) = channel();
        lock(&self.waiting).insert(id, Waiting::Cookies(to));
        let ask = Ask::HiddenNames {
            id,
            page: page.clone(),
            top: top.clone(),
            names: names.to_vec(),
        };
        if !(self.send)(ask) {
            lock(&self.waiting).remove(&id);
            return String::new();
        }
        answer.recv().unwrap_or_default()
    }

    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        (self.send)(Ask::SetCookie {
            client: client.clone(),
            cookie: cookie.to_owned(),
        });
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        let id = next_id();
        let (events, received) = lumen_common::queue::channel(WINDOW);
        let WebSocketRequest {
            url,
            protocols,
            client,
            waker,
        } = request;
        lock(&self.waiting).insert(id, Waiting::Socket(events, waker));
        let ask = Ask::Socket {
            id,
            url,
            protocols,
            client,
        };
        if !(self.send)(ask) {
            lock(&self.waiting).remove(&id);
            return Err(gone());
        }
        let (command, commands) = channel();
        self.forward(id, commands, |id, command| Ask::SocketSay { id, command })?;
        Ok(WebSocketConn {
            command,
            events: received,
        })
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        let id = next_id();
        let (events, received) = lumen_common::queue::channel(WINDOW);
        let EventSourceRequest {
            url,
            with_credentials,
            client,
            waker,
        } = request;
        lock(&self.waiting).insert(id, Waiting::Events(events, waker));
        let ask = Ask::Events {
            id,
            url,
            with_credentials,
            client,
        };
        if !(self.send)(ask) {
            lock(&self.waiting).remove(&id);
            return Err(gone());
        }
        let (command, commands) = channel::<()>();
        // (Dropping it, or any word, ends the connection.)
        self.forward(id, commands, |id, ()| Ask::Stop { id })?;
        Ok(EventSourceConn {
            command,
            events: received,
        })
    }
}

impl RemoteFetcher {
    /// What script says on a connection goes on until it lets go of it.
    fn forward<T: std::marker::Send + 'static>(
        &self,
        id: u64,
        commands: Receiver<T>,
        ask: fn(u64, T) -> Ask,
    ) -> Result<()> {
        let send = Arc::clone(&self.send);
        std::thread::Builder::new()
            .name("lumen-socket".to_owned())
            .stack_size(64 << 10)
            .spawn(move || {
                while let Ok(command) = commands.recv() {
                    if !send(ask(id, command)) {
                        return;
                    }
                }
                send(Ask::Stop { id });
            })
            .map(drop)
            .map_err(|e| Error::Other(e.to_string()))
    }
}

// --- the browser process -----------------------------------------------------

/// How far a body may go.
#[derive(Default)]
pub(crate) struct Flow {
    state: Mutex<FlowState>,
    room: Condvar,
}

#[derive(Default)]
struct FlowState {
    /// On its way.
    bytes: usize,
    stopped: bool,
}

impl Flow {
    /// Wait for room for `bytes`; `false`: nobody wants them.
    pub fn take(&self, bytes: usize) -> bool {
        let mut state = lock(&self.state);
        while state.bytes >= WINDOW && !state.stopped {
            state = (self.room.wait(state)).unwrap_or_else(PoisonError::into_inner);
        }
        state.bytes += bytes;
        !state.stopped
    }

    /// Whether there is room for `bytes` that may as well be lost.
    pub fn try_take(&self, bytes: usize) -> bool {
        let mut state = lock(&self.state);
        let room = state.bytes < 4 * WINDOW && !state.stopped;
        if room {
            state.bytes += bytes;
        }
        room
    }

    pub fn is_stopped(&self) -> bool {
        lock(&self.state).stopped
    }

    pub fn taken(&self, bytes: usize) {
        let mut state = lock(&self.state);
        state.bytes = state.bytes.saturating_sub(bytes);
        self.room.notify_all();
    }

    pub fn stop(&self) {
        lock(&self.state).stopped = true;
        self.room.notify_all();
    }
}

enum Running {
    Fetch(Arc<Flow>),
    Socket(Sender<WebSocketCommand>),
    Events,
}

#[derive(Default)]
struct Work {
    running: HashMap<u64, Running>,
    /// Fetches under way, and those that wait for their turn.
    busy: usize,
    queue: VecDeque<(u64, Box<Request>, Arc<Flow>)>,
    /// The process is gone.
    over: bool,
}

/// What a process may be under: the addresses of the pages its documents are
/// in.
pub type Tops = Arc<dyn Fn(&Url) -> bool + std::marker::Send + Sync>;

/// A request for a document that a worker of the process is asked about, until
/// it has answered.
pub struct Asked {
    network: Weak<Mutex<Vec<(u64, Request)>>>,
    id: u64,
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(asked) = self.network.upgrade() {
            lock(&asked).retain(|(id, _)| *id != self.id);
        }
    }
}

const PRELOAD: &str = "service-worker-navigation-preload";

/// The network for one site's process.
pub struct Network {
    /// See [`Asked`].
    documents: Arc<Mutex<Vec<(u64, Request)>>>,
    site: Site,
    tops: Tops,
    fetcher: Arc<dyn Fetcher>,
    send: Send<Tell>,
    work: Arc<Mutex<Work>>,
    calls: Calls,
}

impl Network {
    pub fn new(site: Site, tops: Tops, fetcher: Arc<dyn Fetcher>, send: Send<Tell>) -> Network {
        let net = fetcher.rtc().and_then(|rtc| rtc.net());
        Network {
            calls: Calls::new(net, Arc::clone(&send)),
            site,
            tops,
            fetcher,
            send,
            work: Arc::default(),
            documents: Arc::default(),
        }
    }

    pub fn asks(&self, id: u64, request: Request) -> Asked {
        lock(&self.documents).push((id, request));
        let network = Arc::downgrade(&self.documents);
        Asked { network, id }
    }

    /// Whether a worker's process asks for a document because it was asked
    /// about it, not because one of its pages goes there.
    pub fn is_preload(request: &Request) -> bool {
        let mut names = request.headers.iter().map(|(name, _)| name);
        names.any(|name| name.eq_ignore_ascii_case(PRELOAD))
    }

    /// A worker may have the document it is asked about loaded meanwhile
    /// (navigation preload): exactly what the browser would load itself.
    fn preloads(&self, request: &Request) -> Option<Box<Request>> {
        let documents = lock(&self.documents);
        let (_, asked) = (documents.iter()).find(|(_, asked)| asked.url == request.url)?;
        let mut asked = asked.clone();
        let own = |(name, _): &&(String, String)| name.eq_ignore_ascii_case(PRELOAD);
        asked
            .headers
            .extend(request.headers.iter().find(own).cloned());
        asked.redirect = Redirect::Manual;
        asked.divert = None;
        Some(Box::new(asked))
    }

    /// The process is gone: its connections to other browsers end.
    pub fn hang_up(&self) {
        self.calls.over();
    }

    pub fn fetcher(&self) -> Arc<dyn Fetcher> {
        Arc::clone(&self.fetcher)
    }

    /// Whether it waits for an answer.
    pub fn is_busy(&self) -> bool {
        !lock(&self.work).running.is_empty()
    }

    /// See [`guard::admit_frame`].
    pub fn admits_frame(&self, request: &mut Request) -> bool {
        guard::admit_frame(&self.site, request, &*self.tops)
    }

    fn tell(&self, tell: Tell) {
        (self.send)(tell);
    }

    fn end(send: &Send<Tell>, id: u64, result: Result<()>) {
        send(Tell::End {
            id,
            result: result.map(|()| 0),
            timing: None,
            violations: Vec::new(),
        });
    }

    /// The process asks. Never waits.
    pub fn asked(&self, ask: Ask) {
        match ask {
            Ask::Fetch { id, mut request } => {
                if let Some(preload) = (request.destination.is_navigation())
                    .then(|| self.preloads(&request))
                    .flatten()
                {
                    request = preload;
                } else if !guard::admit(&self.site, &mut request, &*self.tops) {
                    let refused = Err(Error::Blocked(guard::REFUSED.to_owned()));
                    return Network::end(&self.send, id, refused);
                }
                let flow = Arc::new(Flow::default());
                let mut work = lock(&self.work);
                if work.running.contains_key(&id) {
                    return;
                }
                (work.running).insert(id, Running::Fetch(Arc::clone(&flow)));
                if work.busy >= AT_ONCE {
                    work.queue.push_back((id, request, flow));
                    return;
                }
                work.busy += 1;
                drop(work);
                self.start(id, request, flow);
            }
            Ask::Taken { id, bytes } => {
                if let Some(Running::Fetch(flow)) = lock(&self.work).running.get(&id) {
                    flow.taken(bytes);
                }
            }
            Ask::Stop { id } => {
                // (Dropping a connection's sender closes it.)
                if let Some(Running::Fetch(flow)) = lock(&self.work).running.remove(&id) {
                    flow.stop();
                }
            }
            Ask::Cookies { id, client } => {
                let known = guard::client_is(&self.site, &client, &*self.tops);
                let cookies = match known {
                    true => self.fetcher.document_cookies(&client),
                    false => String::new(),
                };
                self.tell(Tell::Cookies { id, cookies });
            }
            // (What is hidden where is no secret: the lists are public.)
            Ask::Hidden {
                id,
                page,
                top,
                known,
            } => {
                let mut hidden = self.fetcher.hidden(&page, &top);
                if let Some(everywhere) = hidden.as_mut().and_then(|h| h.everywhere.as_mut())
                    && everywhere.number == known
                {
                    *everywhere = Arc::new(Everywhere {
                        number: known,
                        css: "".into(),
                        names: [].into(),
                    });
                }
                self.tell(Tell::Hidden { id, hidden });
            }
            Ask::HiddenNames {
                id,
                page,
                top,
                names,
            } => {
                let css = self.fetcher.hidden_by_name(&page, &top, &names);
                self.tell(Tell::HiddenNames { id, css });
            }
            Ask::SetCookie { client, cookie } => {
                if guard::client_is(&self.site, &client, &*self.tops) {
                    self.fetcher.set_document_cookie(&client, &cookie);
                }
            }
            Ask::Socket {
                id,
                url,
                protocols,
                client,
            } => self.socket(id, url, protocols, client),
            Ask::SocketSay { id, command } => {
                if let Some(Running::Socket(to)) = lock(&self.work).running.get(&id) {
                    let _ = to.send(command);
                }
            }
            Ask::Events {
                id,
                url,
                with_credentials,
                client,
            } => self.events(id, url, with_credentials, client),
            Ask::Call { id, call } => self.calls.called(id, call),
            // (For the keeper: `Process::asked`.)
            Ask::Want { .. } => {}
        }
    }

    /// Answer the request `id`, which never came to [`Network::asked`], with a
    /// response there is already.
    pub fn answer(&self, id: u64, response: Result<Response>, timing: Option<FetchTiming>) {
        self.answer_with(id, response, timing, Vec::new());
    }

    /// … and what the policies of its request refused.
    pub fn answer_with(
        &self,
        id: u64,
        response: Result<Response>,
        timing: Option<FetchTiming>,
        violations: Violations,
    ) {
        let flow = Arc::new(Flow::default());
        (lock(&self.work).running).insert(id, Running::Fetch(Arc::clone(&flow)));
        let (send, work) = (Arc::clone(&self.send), Arc::clone(&self.work));
        let pass = move || {
            let result = response.map(|response| {
                let head = ResponseHead {
                    url: response.url,
                    status: response.status,
                    headers: response.headers,
                    tainting: response.tainting,
                };
                let _ = send(Tell::Head { id, head })
                    && response.body.chunks(PART).all(|part| {
                        let bytes = Bytes(part.to_vec());
                        flow.take(part.len()) && send(Tell::Part { id, bytes })
                    });
            });
            lock(&work).running.remove(&id);
            send(Tell::End {
                id,
                result: result.map(|()| 0),
                timing,
                violations,
            });
        };
        let _ = std::thread::Builder::new()
            .name("lumen-site-fetch".to_owned())
            .stack_size(128 << 10)
            .spawn(pass);
    }

    fn start(&self, id: u64, request: Box<Request>, flow: Arc<Flow>) {
        let (fetcher, send) = (Arc::clone(&self.fetcher), Arc::clone(&self.send));
        let work = Arc::clone(&self.work);
        let failed = Arc::clone(&self.send);
        let thread = std::thread::Builder::new()
            .name("lumen-site-fetch".to_owned())
            .stack_size(512 << 10)
            .spawn(move || {
                let mut next = Some((id, request, flow));
                while let Some((id, request, flow)) = next {
                    serve(&*fetcher, &send, id, &request, &flow);
                    let mut work = lock(&work);
                    work.running.remove(&id);
                    next = work.queue.pop_front();
                    if next.is_none() {
                        work.busy -= 1;
                    }
                }
            });
        if let Err(e) = thread {
            let mut work = lock(&self.work);
            work.busy -= 1;
            work.running.remove(&id);
            Network::end(&failed, id, Err(Error::Other(e.to_string())));
        }
    }

    /// Whether one more connection may be made.
    fn may_connect(&self, client: &Client) -> bool {
        let work = lock(&self.work);
        let is = |r: &&Running| !matches!(r, Running::Fetch(_));
        !work.over
            && guard::client_is(&self.site, client, &*self.tops)
            && work.running.values().filter(is).count() < MOST_SOCKETS
    }

    fn socket(&self, id: u64, url: Url, protocols: Vec<String>, client: Client) {
        let refuse = |why: String| {
            let event = WebSocketEvent::Error(why);
            self.tell(Tell::SocketEvent { id, event });
            let event = WebSocketEvent::Close {
                code: 1006,
                reason: String::new(),
                was_clean: false,
            };
            self.tell(Tell::SocketEvent { id, event });
            self.tell(Tell::Closed { id });
        };
        if !self.may_connect(&client) {
            return refuse(guard::REFUSED.to_owned());
        }
        let request = WebSocketRequest {
            url,
            protocols,
            client,
            waker: None,
        };
        let connection = match self.fetcher.websocket(request) {
            Ok(connection) => connection,
            Err(e) => return refuse(e.to_string()),
        };
        lock(&self.work)
            .running
            .insert(id, Running::Socket(connection.command));
        self.pass_on(id, connection.events, move |id, event| Tell::SocketEvent {
            id,
            event,
        });
    }

    fn events(&self, id: u64, url: Url, with_credentials: bool, client: Client) {
        let refuse = |why: String| {
            let event = EventSourceEvent::Fatal(why);
            self.tell(Tell::ServerEvent { id, event });
            self.tell(Tell::Closed { id });
        };
        if !self.may_connect(&client) {
            return refuse(guard::REFUSED.to_owned());
        }
        let request = EventSourceRequest {
            url,
            with_credentials,
            client,
            waker: None,
        };
        let connection = match Arc::clone(&self.fetcher).event_source(request) {
            Ok(connection) => connection,
            Err(e) => return refuse(e.to_string()),
        };
        lock(&self.work).running.insert(id, Running::Events);
        // (Its command channel lives as long as somebody listens.)
        let command = connection.command;
        self.pass_on(id, connection.events, move |id, event| {
            let _ = &command;
            Tell::ServerEvent { id, event }
        });
    }

    /// What a connection brings goes to the process, until either end is over.
    fn pass_on<T: std::marker::Send + 'static>(
        &self,
        id: u64,
        events: lumen_common::queue::Receiver<T>,
        tell: impl Fn(u64, T) -> Tell + std::marker::Send + 'static,
    ) {
        let (send, work) = (Arc::clone(&self.send), Arc::clone(&self.work));
        let _ = std::thread::Builder::new()
            .name("lumen-site-socket".to_owned())
            .stack_size(128 << 10)
            .spawn(move || {
                loop {
                    match events.recv_timeout(Duration::from_millis(500)) {
                        Ok(event) => {
                            if !send(tell(id, event)) {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    if !lock(&work).running.contains_key(&id) {
                        break;
                    }
                }
                while let Ok(event) = events.try_recv() {
                    send(tell(id, event));
                }
                lock(&work).running.remove(&id);
                send(Tell::Closed { id });
            });
    }
}

/// The process is gone: nobody waits for anything.
impl Drop for Network {
    fn drop(&mut self) {
        let mut work = lock(&self.work);
        work.over = true;
        work.queue.clear();
        for (_, running) in work.running.drain() {
            if let Running::Fetch(flow) = running {
                flow.stop();
            }
        }
    }
}

/// Passes a response on, once it is clear that the page may have it.
struct Passing<'a> {
    send: &'a Send<Tell>,
    id: u64,
    flow: &'a Flow,
    /// The head and the beginning of the body, until there is enough of it.
    held: Option<(ResponseHead, Vec<u8>)>,
    hidden: bool,
}

impl Passing<'_> {
    /// The head goes out, and the beginning of the body with it unless it has
    /// to stay here. `false`: nobody wants more.
    fn release(&mut self) -> bool {
        let Some((mut head, start)) = self.held.take() else {
            return true;
        };
        self.hidden = guard::hides(&head, &start);
        if self.hidden {
            head.headers.clear();
        }
        let id = self.id;
        if !(self.send)(Tell::Head { id, head }) {
            return false;
        }
        self.hidden || start.is_empty() || self.pass(&start)
    }

    fn pass(&self, bytes: &[u8]) -> bool {
        bytes.chunks(PART).all(|part| {
            self.flow.take(part.len())
                && (self.send)(Tell::Part {
                    id: self.id,
                    bytes: Bytes(part.to_vec()),
                })
        })
    }
}

impl FetchStream for Passing<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        let decided = !head.tainting.is_opaque();
        self.held = Some((head, Vec::new()));
        !decided || self.release()
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        if let Some((_, start)) = &mut self.held {
            start.extend_from_slice(chunk);
            return start.len() < LOOK || self.release();
        }
        // (A page nobody may see is not loaded to its end.)
        !self.hidden && self.pass(chunk)
    }
}

/// See [`Tell::End`].
pub type Violations = Vec<Vec<ViolationText>>;

pub fn violations(request: &Request) -> Violations {
    let own = |csp: &Arc<Csp>| csp.take_text();
    request.checks.iter().map(|c| own(&c.csp)).collect()
}

fn serve(fetcher: &dyn Fetcher, send: &Send<Tell>, id: u64, request: &Request, flow: &Flow) {
    if lock(&flow.state).stopped {
        return;
    }
    let mut out = Passing {
        send,
        id,
        flow,
        held: None,
        hidden: false,
    };
    let result = fetcher.fetch_stream(request, &mut out);
    if result.is_ok() {
        out.release();
    }
    send(Tell::End {
        id,
        result: result.map(|()| 0),
        timing: fetcher.timing(request),
        violations: violations(request),
    });
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use lumen_common::fakes::MapFetcher;

    use super::*;
    use crate::wire::{Origins, decode, encode};

    /// Both ends in one process, every message as bytes in between.
    fn pair(site: &str, fetcher: Arc<dyn Fetcher>) -> (Arc<RemoteFetcher>, Arc<Network>) {
        let site = Site::of(&Url::parse(site).unwrap()).unwrap();
        let (browser, engine) = (Arc::new(Origins::new(true)), Arc::new(Origins::new(false)));
        let there: Arc<OnceLock<Arc<Network>>> = Arc::default();
        let send: Send<Ask> = {
            let (there, browser, engine) = (there.clone(), browser.clone(), engine.clone());
            Arc::new(move |ask| {
                let ask = decode(&encode(&ask, &engine), &browser).unwrap();
                there.get().unwrap().asked(ask);
                true
            })
        };
        let local = Arc::new(MapFetcher::new());
        let remote = RemoteFetcher::new(Site::Nobody, local, send);
        let back: Send<Tell> = {
            let remote = Arc::downgrade(&remote);
            Arc::new(move |tell| {
                let tell = decode(&encode(&tell, &browser), &engine).unwrap();
                let Some(remote) = remote.upgrade() else {
                    return false;
                };
                remote.told(tell);
                true
            })
        };
        let own = site.clone();
        let tops: Tops = Arc::new(move |url| own.has(url));
        let network = Arc::new(Network::new(site, tops, fetcher, back));
        assert!(there.set(network.clone()).is_ok());
        (remote, network)
    }

    fn image(page: &str, url: &str) -> Request {
        let client = Client::top(Url::parse(page).unwrap());
        Request::from_client(Url::parse(url).unwrap(), Destination::Image, &client)
    }

    #[test]
    fn bodies_arrive_whole_and_in_order() {
        let body: Vec<u8> = (0..5_000_000u32).map(|i| (i ^ (i >> 11)) as u8).collect();
        let web = MapFetcher::new().with("https://b.test/film", "video/mp4", body.clone());
        let (fetcher, _network) = pair("https://a.test/", Arc::new(web));
        let request = image("https://a.test/", "https://b.test/film");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let response = fetcher.fetch(&request).unwrap();
                    assert!(response.body == body);
                    assert_eq!(response.mime_type().as_deref(), Some("video/mp4"));
                });
            }
        });
        let missing = image("https://a.test/", "https://b.test/none");
        assert!(fetcher.fetch(&missing).is_err());
    }

    #[test]
    fn a_page_that_stops_reading_stops_the_transfer() {
        struct First(usize);
        impl FetchStream for First {
            fn head(&mut self, _: ResponseHead) -> bool {
                true
            }
            fn chunk(&mut self, chunk: &[u8]) -> bool {
                self.0 += chunk.len();
                false
            }
        }
        let web = MapFetcher::new().with("https://b.test/big", "video/mp4", vec![1; 9_000_000]);
        let (fetcher, network) = pair("https://a.test/", Arc::new(web));
        let mut out = First(0);
        let request = image("https://a.test/", "https://b.test/big");
        fetcher.fetch_stream(&request, &mut out).unwrap();
        assert!(out.0 > 0 && out.0 <= PART);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !lock(&network.work).running.is_empty() || lock(&network.work).busy > 0 {
            assert!(std::time::Instant::now() < end, "it goes on");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_guard_stands_before_the_network() {
        let web = MapFetcher::new().with("https://a.test/x.png", "image/png", vec![1]);
        let (fetcher, _network) = pair("https://a.test/", Arc::new(web));
        let own = image("https://a.test/", "https://a.test/x.png");
        assert!(fetcher.fetch(&own).is_ok());
        let as_other = image("https://bank.test/", "https://a.test/x.png");
        assert!(matches!(fetcher.fetch(&as_other), Err(Error::Blocked(_))));
        let mut page = own.clone();
        page.destination = Destination::Document;
        assert!(matches!(fetcher.fetch(&page), Err(Error::Blocked(_))));
        assert_eq!(
            fetcher.document_cookies(&Client::top(Url::parse("https://bank.test/").unwrap())),
            ""
        );
    }
}
