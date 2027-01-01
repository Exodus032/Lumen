//! The network as the developer tools see it: every engine's fetcher goes
//! through a [`Watched`], which hands requests on as they are until the tools
//! ask for the network.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::fetch::{MIXED_CONTENT, is_mixed, upgrade_note};
use lumen_common::json::Json;
use lumen_common::msg::{ConsoleLevel, ConsoleMessage, EngineEvent};
use lumen_common::net::{
    CacheMode, Client, Destination, EventSourceConn, EventSourceRequest, FetchStream, FetchTiming,
    Fetcher, Initiator, Method, Request, RequestWatch, Response, ResponseHead, Watch,
    WebSocketCommand, WebSocketConn, WebSocketEvent, WebSocketRequest,
};
use lumen_common::{Error, Result, Url, obj};

use super::line::{Line, seconds, wall};
use crate::engine::Outbox;

/// What is kept of bodies per tab, and of one.
const KEPT: usize = 48 << 20;
const KEPT_ONE: usize = 16 << 20;
/// What waits for the page between it and the socket.
const RELAYED: usize = 1 << 20;
/// Most of a WebSocket message that is shown.
const SHOWN_MESSAGE: usize = 256 << 10;

#[derive(Default)]
pub(crate) struct Bodies {
    kept: VecDeque<(String, Arc<Vec<u8>>, bool)>,
    bytes: usize,
}

impl Bodies {
    fn keep(&mut self, id: String, body: Vec<u8>, text: bool) {
        self.bytes += body.len();
        self.kept.push_back((id, Arc::new(body), text));
        while self.bytes > KEPT {
            let Some((_, old, _)) = self.kept.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
    }

    pub fn get(&self, id: &str) -> Option<(Arc<Vec<u8>>, bool)> {
        let (_, body, text) = self.kept.iter().rfind(|(i, ..)| i == id)?;
        Some((Arc::clone(body), *text))
    }
}

pub(crate) struct Watched {
    inner: Arc<dyn Fetcher>,
    line: Arc<Line>,
    /// The browsing context whose requests these are.
    from: u32,
    out: Outbox,
}

impl Watched {
    /// `fetcher` for the context `from`, watched from now on by `line` alone.
    pub fn over(
        fetcher: Arc<dyn Fetcher>,
        line: Arc<Line>,
        from: u32,
        out: Outbox,
    ) -> Arc<dyn Fetcher> {
        let inner = fetcher.plain().unwrap_or(fetcher);
        Arc::new(Watched {
            inner,
            line,
            from,
            out,
        })
    }

    fn tell(&self, level: ConsoleLevel, text: String) {
        self.out.emit(EngineEvent::Console(ConsoleMessage {
            level,
            text,
            source: None,
        }));
    }

    /// The page's author hears of what goes out over `https` instead.
    fn goes(&self, request: &Request) {
        if let Some(note) = upgrade_note(request) {
            self.tell(ConsoleLevel::Warn, note);
        }
    }

    /// The page shows something that somebody on the way may have changed:
    /// the address bar has to know.
    fn came(&self, request: &Request, url: &Url) {
        if is_mixed(request, url) {
            self.out.emit(EngineEvent::InsecureContent);
        }
    }

    /// … or did not get it, and its author.
    fn refused<T>(&self, result: &Result<T>) {
        if let Err(Error::Blocked(why)) = result
            && why.starts_with(MIXED_CONTENT)
        {
            self.tell(ConsoleLevel::Error, why.clone());
        }
    }

    fn watches(&self) -> bool {
        self.line.on() && self.line.settings().network
    }

    /// `request` as the tools want it made, and who follows it.
    fn begin(&self, request: &Request) -> Result<(Request, Arc<Following>)> {
        let mut request = request.clone();
        let asked = request.watch.take();
        let origin = asked
            .as_ref()
            .and_then(|w| w.0.origin())
            .map(|(kind, place)| (kind, place.to_owned()));
        let (latency, download, refusal) = {
            let s = self.line.settings();
            if s.no_cache && request.cache == CacheMode::Default {
                request.cache = CacheMode::Reload;
            }
            let web = matches!(request.url.scheme(), "http" | "https");
            let refusal = (s.offline && web)
                .then(|| Error::Network("net::ERR_INTERNET_DISCONNECTED".to_owned()));
            let upload = match (&request.body, s.upload) {
                (Some(body), rate) if rate > 0.0 => {
                    Duration::from_secs_f64(body.len() as f64 / rate)
                }
                _ => Duration::ZERO,
            };
            (s.latency + upload, s.download, refusal)
        };
        let following = Arc::new(Following {
            line: Arc::clone(&self.line),
            from: self.from,
            id: format!("{}.{}", self.from, self.line.number()),
            kind: origin.as_ref().map_or_else(|| kind(&request), |(k, _)| k),
            download,
            state: Mutex::default(),
            wire: AtomicU64::new(0),
        });
        following.asked(&request, origin.map(|(_, place)| place));
        if let Some(refusal) = refusal {
            following.failed(&refusal);
            return Err(refusal);
        }
        if !latency.is_zero() {
            std::thread::sleep(latency);
        }
        request.watch = Some(Watch(Arc::clone(&following) as _));
        Ok((request, following))
    }
}

fn kind(request: &Request) -> &'static str {
    match request.destination {
        Destination::Document | Destination::Frame => "Document",
        Destination::Style => "Stylesheet",
        Destination::Image => "Image",
        Destination::Script => "Script",
        Destination::Font => "Font",
        Destination::Track => "TextTrack",
        Destination::Other => "Other",
    }
}

fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Delete => "DELETE",
        Method::Patch => "PATCH",
        Method::Options => "OPTIONS",
        Method::Other(name) => name,
    }
}

fn headers(list: &[(String, String)]) -> Json {
    let mut out: Vec<(String, Json)> = Vec::new();
    for (name, value) in list {
        // (The protocol joins what comes several times by line ends.)
        match out.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some((_, Json::Str(all))) => {
                all.push('\n');
                all.push_str(value);
            }
            _ => out.push((name.clone(), value.as_str().into())),
        }
    }
    Json::Obj(out)
}

fn is_text(mime: &str) -> bool {
    mime.starts_with("text/")
        || [
            "json",
            "javascript",
            "xml",
            "x-www-form-urlencoded",
            "ecmascript",
            "x-sh",
            "graphql",
        ]
        .iter()
        .any(|w| mime.contains(w))
        || mime.is_empty()
}

#[derive(Default)]
struct Followed {
    url: String,
    method: &'static str,
    sent: Option<Instant>,
    answered: Option<Instant>,
    protocol: &'static str,
    cached: bool,
    raw_status: u16,
    request_headers: Vec<(String, String)>,
    /// The hop before was a redirect: its answer goes with the next request.
    redirect: Option<Json>,
    body: Vec<u8>,
    size: usize,
    text: bool,
    told: Option<Instant>,
    untold: usize,
    done: bool,
}

/// One request under way.
struct Following {
    line: Arc<Line>,
    from: u32,
    id: String,
    kind: &'static str,
    download: f64,
    state: Mutex<Followed>,
    /// Bytes of the answer's head and body as they came.
    wire: AtomicU64,
}

impl Following {
    fn state(&self) -> std::sync::MutexGuard<'_, Followed> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn event(&self, method: &str, mut params: Json) {
        params.set("requestId", self.id.as_str());
        params.set("timestamp", seconds(Instant::now()));
        self.line.event(self.from, method, params);
    }

    fn asked(&self, request: &Request, place: Option<String>) {
        let body = request.body.as_deref();
        let post = body.map(|b| String::from_utf8_lossy(&b[..b.len().min(1 << 20)]).into_owned());
        let document = request
            .referrer
            .as_ref()
            .map_or(request.url.as_str(), Url::as_str);
        let initiator = match (&request.initiator, place) {
            (_, Some(place)) => obj! { "type": "script", "url": place },
            (Initiator::Browser, _) => obj! { "type": "other" },
            _ if request.destination.is_navigation() => obj! { "type": "other", "url": document },
            _ => obj! { "type": "parser", "url": document },
        };
        {
            let mut s = self.state();
            s.url = request.url.to_string();
            s.method = method_name(request.method);
            s.request_headers.clone_from(&request.headers);
        }
        self.event(
            "Network.requestWillBeSent",
            obj! {
                "documentURL": document,
                "type": self.kind,
                "wallTime": wall(),
                "initiator": initiator,
                "request": obj! {
                    "url": request.url.as_str(),
                    "method": method_name(request.method),
                    "headers": headers(&request.headers),
                    "hasPostData": body.is_some(),
                    "postData": post,
                    "referrerPolicy": request.referrer_policy.name(),
                },
            },
        );
    }

    fn head(&self, url: &Url, status: u16, list: &[(String, String)]) {
        let mime = list
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map_or("", |(_, v)| v.split(';').next().unwrap_or("").trim())
            .to_ascii_lowercase();
        let response = {
            let mut s = self.state();
            s.text = is_text(&mime);
            // (A service worker or the browser answered.)
            let network = s.answered.is_some();
            let sent = s.sent;
            // (Of a page asked about again: 304, with the body kept before.)
            let status = match s.raw_status {
                raw if raw != 0 && !s.cached => raw,
                _ => status,
            };
            let mut response = obj! {
                "url": url.as_str(),
                "status": status,
                "statusText": reason(status),
                "headers": headers(list),
                "mimeType": mime.as_str(),
                "protocol": s.protocol,
                "fromDiskCache": s.cached,
                "fromServiceWorker": !network
                    && !s.cached
                    && matches!(url.scheme(), "http" | "https"),
                "encodedDataLength": self.wire.load(Ordering::Relaxed),
            };
            if !s.request_headers.is_empty() {
                response.set("requestHeaders", headers(&s.request_headers));
            }
            if let (Some(sent), Some(answered)) = (sent, s.answered) {
                response.set(
                    "timing",
                    obj! {
                        "requestTime": seconds(sent),
                        "sendStart": 0.0,
                        "sendEnd": 0.0,
                        "receiveHeadersEnd": answered.duration_since(sent).as_secs_f64() * 1000.0,
                    },
                );
            }
            response
        };
        self.event(
            "Network.responseReceived",
            obj! {
                "type": self.kind,
                "response": response,
            },
        );
    }

    /// A part of the body is here. (As slowly as the tools want it.)
    fn part(&self, bytes: &[u8]) {
        let tell = {
            let mut s = self.state();
            s.size += bytes.len();
            s.untold += bytes.len();
            if s.size <= KEPT_ONE {
                s.body.extend_from_slice(bytes);
            } else {
                s.body = Vec::new();
            }
            let due = s
                .told
                .is_none_or(|at| at.elapsed() > Duration::from_millis(100));
            due.then(|| {
                s.told = Some(Instant::now());
                std::mem::take(&mut s.untold)
            })
        };
        if self.download > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(bytes.len() as f64 / self.download));
        }
        if let Some(n) = tell {
            self.event(
                "Network.dataReceived",
                obj! { "dataLength": n, "encodedDataLength": n },
            );
        }
    }

    fn finished(&self) {
        let (body, size, text, untold, cached) = {
            let mut s = self.state();
            if std::mem::replace(&mut s.done, true) {
                return;
            }
            let body = std::mem::take(&mut s.body);
            (
                body,
                s.size,
                s.text,
                std::mem::take(&mut s.untold),
                s.cached,
            )
        };
        if untold > 0 {
            self.event(
                "Network.dataReceived",
                obj! { "dataLength": untold, "encodedDataLength": untold },
            );
        }
        let wire = match (cached, self.wire.load(Ordering::Relaxed)) {
            (true, _) => 0,
            (false, head) => head + size as u64,
        };
        if size <= KEPT_ONE {
            self.line
                .bodies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keep(self.id.clone(), body, text);
        }
        self.event(
            "Network.loadingFinished",
            obj! { "encodedDataLength": wire, "decodedBodyLength": size },
        );
    }

    fn failed(&self, error: &Error) {
        if std::mem::replace(&mut self.state().done, true) {
            return;
        }
        let (text, blocked) = match error {
            Error::Blocked(why) => (why.clone(), Some("csp")),
            Error::Cancelled => ("net::ERR_ABORTED".to_owned(), None),
            // (It became a download.)
            Error::Diverted => ("net::ERR_ABORTED".to_owned(), None),
            Error::Timeout => ("net::ERR_TIMED_OUT".to_owned(), None),
            Error::Connection(code) => (format!("net::{}", code.as_str()), None),
            Error::Certificate(_) => ("net::ERR_CERT_AUTHORITY_INVALID".to_owned(), None),
            Error::Network(why) if why.starts_with("net::") => (why.clone(), None),
            other => (other.to_string(), None),
        };
        self.event(
            "Network.loadingFailed",
            obj! {
                "type": self.kind,
                "errorText": text,
                "canceled": matches!(error, Error::Cancelled | Error::Diverted),
                "blockedReason": blocked,
            },
        );
    }
}

impl RequestWatch for Following {
    fn sent(&self, url: &Url, method: Method, list: &[(String, String)]) {
        let redirect = {
            let mut s = self.state();
            s.sent = Some(Instant::now());
            s.request_headers = list.to_vec();
            // (A preflight is not the request.)
            if method != Method::Options || s.method == "OPTIONS" {
                s.url = url.to_string();
                s.method = method_name(method);
            }
            s.redirect.take()
        };
        if let Some(response) = redirect {
            self.event(
                "Network.requestWillBeSent",
                obj! {
                    "type": self.kind,
                    "wallTime": wall(),
                    "initiator": obj! { "type": "redirect" },
                    "request": obj! {
                        "url": url.as_str(),
                        "method": method_name(method),
                        "headers": headers(list),
                    },
                    "redirectResponse": response,
                },
            );
        }
        self.event(
            "Network.requestWillBeSentExtraInfo",
            obj! { "headers": headers(list) },
        );
    }

    fn answered(&self, status: u16, list: &[(String, String)], protocol: &'static str) {
        let head: usize = list.iter().map(|(k, v)| k.len() + v.len() + 4).sum();
        self.wire.fetch_add(head as u64 + 15, Ordering::Relaxed);
        let mut s = self.state();
        s.answered = Some(Instant::now());
        s.protocol = protocol;
        s.raw_status = status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            s.redirect = Some(obj! {
                "url": s.url.as_str(),
                "status": status,
                "statusText": reason(status),
                "headers": headers(list),
                "requestHeaders": headers(&s.request_headers),
                "protocol": protocol,
                "mimeType": "",
                "encodedDataLength": head,
            });
        }
    }

    fn cached(&self) {
        self.state().cached = true;
    }
}

/// Tells [`Watched::came`].
struct Noted<'a> {
    out: &'a mut dyn FetchStream,
    by: &'a Watched,
    request: &'a Request,
}

impl FetchStream for Noted<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        self.by.came(self.request, &head.url);
        self.out.head(head)
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        self.out.chunk(chunk)
    }
}

struct Tapped<'a> {
    out: &'a mut dyn FetchStream,
    follow: Arc<Following>,
    stopped: bool,
}

impl FetchStream for Tapped<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        self.follow.head(&head.url, head.status, &head.headers);
        let goes = self.out.head(head);
        self.stopped |= !goes;
        goes
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        self.follow.part(chunk);
        let goes = self.out.chunk(chunk);
        self.stopped |= !goes;
        goes
    }
}

impl Fetcher for Watched {
    fn plain(&self) -> Option<Arc<dyn Fetcher>> {
        Some(Arc::clone(&self.inner))
    }

    fn fetch(&self, request: &Request) -> Result<Response> {
        self.goes(request);
        let (result, follow) = match self.watches() {
            false => (self.inner.fetch(request), None),
            true => {
                let (request, follow) = self.begin(request)?;
                (self.inner.fetch(&request), Some(follow))
            }
        };
        if let Ok(response) = &result {
            self.came(request, &response.url);
        }
        self.refused(&result);
        let Some(follow) = follow else { return result };
        match &result {
            Ok(response) => {
                follow.head(&response.url, response.status, &response.headers);
                follow.part(&response.body);
                follow.finished();
            }
            Err(e) => follow.failed(e),
        }
        result
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        self.goes(request);
        let mut out = Noted {
            out,
            by: self,
            request,
        };
        if !self.watches() {
            let result = self.inner.fetch_stream(request, &mut out);
            self.refused(&result);
            return result;
        }
        let out: &mut dyn FetchStream = &mut out;
        let (request, follow) = self.begin(request)?;
        let mut out = Tapped {
            out,
            follow: Arc::clone(&follow),
            stopped: false,
        };
        let result = self.inner.fetch_stream(&request, &mut out);
        self.refused(&result);
        match &result {
            Ok(()) if out.stopped => follow.failed(&Error::Cancelled),
            Ok(()) => follow.finished(),
            Err(e) => follow.failed(e),
        }
        result
    }

    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        self.inner.timing(request)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }

    fn document_cookies(&self, client: &Client) -> String {
        self.inner.document_cookies(client)
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        self.inner.hidden(page, top)
    }

    fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        self.inner.hidden_by_name(page, top, names)
    }

    fn set_document_cookie(&self, client: &Client, cookie: &str) {
        self.inner.set_document_cookie(client, cookie);
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        if !self.watches() {
            return self.inner.websocket(request);
        }
        let id = format!("{}.{}", self.from, self.line.number());
        let tap = SocketTap {
            line: Arc::clone(&self.line),
            from: self.from,
            id,
        };
        tap.event(
            "Network.webSocketCreated",
            obj! {
                "url": request.url.as_str(),
                "initiator": obj! { "type": "script", "url": request.client.url.as_str() },
                "wallTime": wall(),
            },
        );
        let waker = request.waker.clone();
        let mut request = request;
        // Its events come through here: whoever waits for them is woken when
        // they have been handed on.
        let (bell, rung) = mpsc::channel::<()>();
        let bell = Mutex::new(bell);
        request.waker = Some(Arc::new(move || {
            if let Ok(bell) = bell.lock() {
                let _ = bell.send(());
            }
        }));
        let inner = match self.inner.websocket(request) {
            Ok(conn) => conn,
            Err(e) => {
                tap.event(
                    "Network.webSocketFrameError",
                    obj! { "errorMessage": e.to_string() },
                );
                tap.event("Network.webSocketClosed", obj! {});
                return Err(e);
            }
        };
        Ok(tap.between(inner, waker, rung))
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        Arc::clone(&self.inner).event_source(request)
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        self.inner.rtc()
    }
}

struct SocketTap {
    line: Arc<Line>,
    from: u32,
    id: String,
}

impl SocketTap {
    fn event(&self, method: &str, mut params: Json) {
        params.set("requestId", self.id.as_str());
        params.set("timestamp", seconds(Instant::now()));
        self.line.event(self.from, method, params);
    }

    fn message(&self, sent: bool, text: Option<&str>, bytes: usize, data: &[u8]) {
        let payload = match text {
            Some(text) => {
                let mut end = text.len().min(SHOWN_MESSAGE);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text[..end].to_owned()
            }
            None => super::base64(&data[..data.len().min(SHOWN_MESSAGE)]),
        };
        self.event(
            if sent {
                "Network.webSocketFrameSent"
            } else {
                "Network.webSocketFrameReceived"
            },
            obj! {
                "response": obj! {
                    "opcode": if text.is_some() { 1 } else { 2 },
                    "payloadData": payload,
                    "length": bytes,
                },
            },
        );
    }

    /// A connection that tells of what goes through it.
    fn between(
        self,
        inner: WebSocketConn,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
        rung: mpsc::Receiver<()>,
    ) -> WebSocketConn {
        let (command, commands) = mpsc::channel::<WebSocketCommand>();
        let (event, events) = lumen_common::queue::channel(RELAYED);
        let tap = Arc::new(self);
        let sends = Arc::clone(&tap);
        let to = inner.command;
        let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| {
            let thread = std::thread::Builder::new().name(name.to_owned());
            thread
                .stack_size(256 * 1024)
                .spawn(run)
                .expect("failed to spawn a socket thread");
        };
        spawn(
            "lumen-ws-sent",
            Box::new(move || {
                for cmd in commands {
                    match &cmd {
                        WebSocketCommand::Text(t) => sends.message(true, Some(t), t.len(), &[]),
                        WebSocketCommand::Binary(b) => sends.message(true, None, b.len(), b),
                        WebSocketCommand::Close { .. } => {}
                    }
                    if to.send(cmd).is_err() {
                        return;
                    }
                }
            }),
        );
        let from = inner.events;
        spawn(
            "lumen-ws-got",
            Box::new(move || {
                while rung.recv().is_ok() {
                    while let Ok(got) = from.try_recv() {
                        let over = matches!(got, WebSocketEvent::Close { .. });
                        let bytes = match &got {
                            WebSocketEvent::Open { protocol, .. } => {
                                tap.event(
                                    "Network.webSocketHandshakeResponseReceived",
                                    obj! {
                                        "response": obj! {
                                            "status": 101,
                                            "statusText": "Switching Protocols",
                                            "headers": obj! {
                                                "sec-websocket-protocol": protocol.as_str(),
                                            },
                                        },
                                    },
                                );
                                0
                            }
                            WebSocketEvent::Text(t) => {
                                tap.message(false, Some(t), t.len(), &[]);
                                t.len()
                            }
                            WebSocketEvent::Binary(b) => {
                                tap.message(false, None, b.len(), b);
                                b.len()
                            }
                            WebSocketEvent::Error(why) => {
                                tap.event(
                                    "Network.webSocketFrameError",
                                    obj! { "errorMessage": why.as_str() },
                                );
                                0
                            }
                            WebSocketEvent::Close { .. } => {
                                tap.event("Network.webSocketClosed", obj! {});
                                0
                            }
                        };
                        if event.send(got, bytes).is_err() {
                            return;
                        }
                        if let Some(waker) = &waker {
                            waker();
                        }
                        if over {
                            return;
                        }
                        while !event.wait_for_room(Duration::from_secs(1)) {}
                    }
                }
            }),
        );
        WebSocketConn { command, events }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}
