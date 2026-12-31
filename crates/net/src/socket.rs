//! WebSocket and EventSource connections.
//!
//! Both run on their own thread (blocking IO) and hand events to the tab
//! thread over [`lumen_common::queue`] channels; the scripting context polls
//! them next to fetch results. While [`QUEUE_LIMIT`] bytes wait there, the
//! thread does not read its socket. One thread per socket: a WebSocket reads
//! with a short socket timeout so close/commands are noticed promptly; an
//! `EventSource` drives the shared [`Fetcher::fetch_stream`] path and parses
//! `text/event-stream` incrementally, reconnecting per the EventSource rules.

use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::net::{
    CacheMode, Credentials, Destination, EventSourceConn, EventSourceEvent, EventSourceRequest,
    FetchStream, Fetcher, Mode, Request, ResponseHead, WebSocketCommand, WebSocketConn,
    WebSocketEvent, WebSocketRequest, user_agent_for,
};
use lumen_common::prefs::EnginePrefs;
use lumen_common::{Error, Url, fetch, queue};
use tungstenite::client::{ClientRequestBuilder, IntoClientRequest, client_with_config};
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{Message, WebSocketConfig};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, client_tls_with_config};
use tungstenite::{Error as WsError, HandshakeError};

use crate::cookie::Jar;
use crate::route::Routes;
use crate::{TIMEOUT, blocks_cookies, proxy, tcp};

/// How long a blocking WebSocket read waits before commands are checked.
const WS_POLL: Duration = Duration::from_millis(250);
/// Largest message either direction accepts (memory bound).
const WS_MAX_MESSAGE: usize = 16 << 20;
/// Per-socket read/write buffers (tungstenite defaults to 128 KiB each).
const WS_BUFFER: usize = 8 << 10;
/// How long a locally initiated close waits for the peer's close frame.
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes of events that may wait for the tab thread before the socket is no
/// longer read (one more message can follow).
const QUEUE_LIMIT: usize = 16 << 20;
/// What an event takes in the queue besides its text.
const EVENT_OVERHEAD: usize = 128;
/// EventSource reconnection delay when the server sends no `retry`, and the
/// range of what it may ask for. Failures in a row double the delay.
const EVENT_SOURCE_RETRY: Duration = Duration::from_secs(3);
const MIN_EVENT_SOURCE_RETRY: Duration = Duration::from_secs(1);
const MAX_EVENT_SOURCE_BACKOFF: Duration = Duration::from_secs(60);
/// Largest event (or line) of an EventSource stream.
const MAX_SSE_EVENT: usize = 16 << 20;

/// Event sender that wakes the tab thread after queueing (script passes the
/// host's waker in the request; `None` in tests and headless probes).
struct Events<T> {
    tx: queue::Sender<T>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T> Events<T> {
    /// Queue `event`, which holds about `bytes` bytes.
    fn send_sized(&self, event: T, bytes: usize) -> std::result::Result<(), ()> {
        self.tx.send(event, bytes + EVENT_OVERHEAD).map_err(drop)?;
        if let Some(waker) = &self.waker {
            waker();
        }
        Ok(())
    }

    fn send(&self, event: T) -> std::result::Result<(), ()> {
        self.send_sized(event, 0)
    }
}

fn ws_config() -> WebSocketConfig {
    let mut config = WebSocketConfig::default();
    config.read_buffer_size = WS_BUFFER;
    config.write_buffer_size = WS_BUFFER;
    config.max_message_size = Some(WS_MAX_MESSAGE);
    config.max_frame_size = Some(WS_MAX_MESSAGE);
    config
}

/// What a WebSocket needs of its fetcher.
pub(crate) struct Profile {
    pub jar: Arc<Mutex<Jar>>,
    pub prefs: Arc<EnginePrefs>,
    pub tcp: Arc<tcp::Tcp>,
    pub routes: Arc<Routes>,
}

/// Open a WebSocket: returns immediately, the handshake and IO run on the
/// socket thread. Failures arrive as `Error` + `Close` events.
pub(crate) fn websocket(request: WebSocketRequest, profile: Profile) -> WebSocketConn {
    let (command, commands) = mpsc::channel();
    let (tx, rx) = queue::channel(QUEUE_LIMIT);
    let failed = Events {
        tx: tx.clone(),
        waker: None,
    };
    let sender = Events {
        tx,
        waker: request.waker.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("lumen-websocket".into())
        .spawn(move || ws_thread(&request, &profile, &commands, &sender));
    if let Err(e) = spawned {
        let _ = failed.send(WebSocketEvent::Error(format!(
            "cannot start WebSocket thread: {e}"
        )));
        let _ = failed.send(WebSocketEvent::Close {
            code: 1006,
            reason: String::new(),
            was_clean: false,
        });
    }
    WebSocketConn {
        command,
        events: rx,
    }
}

fn ws_thread(
    request: &WebSocketRequest,
    profile: &Profile,
    commands: &Receiver<WebSocketCommand>,
    events: &Events<WebSocketEvent>,
) {
    // The tab hears of the end however the session ends.
    let session = AssertUnwindSafe(|| ws_session(request, profile, commands, events));
    let result = catch_unwind(session)
        .unwrap_or_else(|_| Err("the WebSocket failed unexpectedly".to_owned()));
    if let Err(message) = result {
        let _ = events.send(WebSocketEvent::Error(message));
        let _ = events.send(WebSocketEvent::Close {
            code: 1006,
            reason: String::new(),
            was_clean: false,
        });
    }
}

fn ws_session(
    request: &WebSocketRequest,
    profile: &Profile,
    commands: &Receiver<WebSocketCommand>,
    events: &Events<WebSocketEvent>,
) -> Result<(), String> {
    let url = &request.url;
    let tls = match url.scheme() {
        "ws" => false,
        "wss" => true,
        other => return Err(format!("unsupported WebSocket scheme {other}")),
    };
    let client = &request.client;
    if !tls && (client.url.scheme() == "https" || client.top_level.scheme() == "https") {
        return Err("mixed content: ws: from an HTTPS document is blocked".to_owned());
    }
    fetch::check_port(url).map_err(|e| e.to_string())?;
    let host = url
        .host_str()
        .ok_or_else(|| "WebSocket URL has no host".to_owned())?;
    let port = url
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });
    let stream = proxy::connect(
        profile.routes.first(url).as_ref(),
        &profile.tcp,
        host.trim_matches(['[', ']']),
        port,
    )
    .map_err(|e| format!("cannot connect to {host}:{port}: {e}"))?;

    let blocked = blocks_cookies(profile.prefs.get(), client, url);
    let context = client.site_context(url);
    let lock = || profile.jar.lock().unwrap_or_else(PoisonError::into_inner);
    let cookies = if blocked {
        String::new()
    } else {
        lock().header(url, context, true)
    };

    let uri: tungstenite::http::Uri = url
        .as_str()
        .parse()
        .map_err(|e| format!("invalid WebSocket URI: {e}"))?;
    let mut builder = ClientRequestBuilder::new(uri);
    builder = builder.with_header("Origin", client.initiator.serialized());
    if !cookies.is_empty() {
        builder = builder.with_header("Cookie", cookies);
    }
    builder = builder.with_header("User-Agent", user_agent_for(url));
    for protocol in &request.protocols {
        builder = builder.with_sub_protocol(protocol.clone());
    }
    let handshake = builder.into_client_request().map_err(|e| e.to_string())?;

    // Bound a handshake that stalls after TCP connect (watchdog shuts the
    // socket down); the handshake itself runs without read timeouts because
    // tungstenite's blocking handshake treats a timeout as "would block".
    let _ = stream.socket().set_read_timeout(None);
    let _ = stream.socket().set_write_timeout(None);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = stream.socket().try_clone().ok().map(|sock| {
        let done = done.clone();
        // (Without a thread nobody ends a handshake that hangs.)
        lumen_memory::spawn("lumen-ws-watch", None, move || {
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                if done.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = sock.shutdown(std::net::Shutdown::Both);
        })
    });
    let handshake_result = if tls {
        let connector = Connector::Rustls(profile.tcp.websocket_config());
        client_tls_with_config(handshake, stream, Some(ws_config()), Some(connector))
    } else {
        client_with_config(handshake, MaybeTlsStream::Plain(stream), Some(ws_config()))
    };
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    drop(watchdog);
    let (mut ws, response) = match handshake_result {
        Ok(ok) => ok,
        Err(HandshakeError::Failure(e)) => return Err(describe_handshake(e, url)),
        Err(HandshakeError::Interrupted(_)) => {
            return Err("WebSocket handshake interrupted".to_owned());
        }
    };
    if !blocked {
        for value in response.headers().get_all("set-cookie") {
            if let Ok(value) = value.to_str() {
                lock().set(value, url, context);
            }
        }
    }
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let protocol = header("sec-websocket-protocol");
    let extensions = header("sec-websocket-extensions");
    drop(response);

    let sock = match ws.get_ref() {
        MaybeTlsStream::Plain(stream) => stream.socket(),
        MaybeTlsStream::Rustls(tls) => tls.sock.socket(),
        _ => return Err("unknown WebSocket stream".to_owned()),
    };
    let _ = sock.set_read_timeout(Some(WS_POLL));
    let _ = sock.set_write_timeout(Some(Duration::from_secs(10)));
    if let Ok(WebSocketCommand::Close { code, reason }) = commands.try_recv() {
        let _ = ws.close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: reason.into(),
        }));
        return Ok(());
    }
    if events
        .send(WebSocketEvent::Open {
            protocol,
            extensions,
        })
        .is_err()
    {
        return Ok(());
    }

    let mut close_deadline: Option<Instant> = None;
    loop {
        loop {
            match commands.try_recv() {
                Ok(WebSocketCommand::Text(text)) => {
                    if let Err(e) = ws.send(Message::Text(text.into())) {
                        return ws_send_failed(e, events);
                    }
                }
                Ok(WebSocketCommand::Binary(bytes)) => {
                    if let Err(e) = ws.send(Message::Binary(bytes.into())) {
                        return ws_send_failed(e, events);
                    }
                }
                Ok(WebSocketCommand::Close { code, reason }) => {
                    let frame = CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.into(),
                    };
                    if let Err(e) = ws.close(Some(frame)) {
                        return ws_send_failed(e, events);
                    }
                    close_deadline = Some(Instant::now() + WS_CLOSE_TIMEOUT);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // The document is gone: close politely and stop.
                    let _ = ws.close(Some(CloseFrame {
                        code: CloseCode::Away,
                        reason: "".into(),
                    }));
                    return Ok(());
                }
            }
        }
        if close_deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = events.send(WebSocketEvent::Close {
                code: 1006,
                reason: String::new(),
                was_clean: false,
            });
            return Ok(());
        }
        // Script gets no more messages once it called `close()`: they are
        // read past, whatever is waiting, until the server's close frame.
        let closing = close_deadline.is_some();
        if !closing && !events.tx.wait_for_room(WS_POLL) {
            continue;
        }
        match ws.read() {
            Ok(Message::Text(_) | Message::Binary(_)) if closing => {}
            Ok(Message::Text(text)) => {
                let event = WebSocketEvent::Text(text.as_str().to_owned());
                if events.send_sized(event, text.len()).is_err() {
                    return Ok(());
                }
            }
            Ok(Message::Binary(bytes)) => {
                let event = WebSocketEvent::Binary(bytes.to_vec());
                if events.send_sized(event, bytes.len()).is_err() {
                    return Ok(());
                }
            }
            Ok(Message::Close(frame)) => {
                let (code, reason) = close_info(frame);
                let _ = ws.flush();
                let _ = events.send(WebSocketEvent::Close {
                    code,
                    reason,
                    was_clean: true,
                });
                return Ok(());
            }
            Ok(_) => {}
            Err(WsError::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(WsError::ConnectionClosed) => {
                let _ = events.send(WebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                });
                return Ok(());
            }
            Err(WsError::Protocol(
                tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
            )) => {
                let _ = events.send(WebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                });
                return Ok(());
            }
            Err(WsError::Capacity(_)) => {
                let _ = events.send(WebSocketEvent::Error(
                    "incoming WebSocket message is too large".to_owned(),
                ));
                let _ = ws.close(Some(CloseFrame {
                    code: CloseCode::Size,
                    reason: "message too large".into(),
                }));
                let _ = events.send(WebSocketEvent::Close {
                    code: 1009,
                    reason: "message too large".to_owned(),
                    was_clean: false,
                });
                return Ok(());
            }
            Err(e) => {
                let _ = events.send(WebSocketEvent::Error(e.to_string()));
                let _ = events.send(WebSocketEvent::Close {
                    code: 1006,
                    reason: String::new(),
                    was_clean: false,
                });
                return Ok(());
            }
        }
    }
}

/// A send failed: `error` + `close` unless the connection was already closed
/// normally.
fn ws_send_failed(e: WsError, events: &Events<WebSocketEvent>) -> Result<(), String> {
    if !matches!(e, WsError::ConnectionClosed) {
        let _ = events.send(WebSocketEvent::Error(e.to_string()));
    }
    let _ = events.send(WebSocketEvent::Close {
        code: 1006,
        reason: String::new(),
        was_clean: false,
    });
    Ok(())
}

fn close_info(frame: Option<CloseFrame>) -> (u16, String) {
    frame.map_or((1005, String::new()), |f| {
        (u16::from(f.code), f.reason.to_string())
    })
}

fn describe_handshake(e: WsError, url: &Url) -> String {
    match e {
        WsError::Http(res) => format!(
            "WebSocket handshake for {} failed with HTTP status {}",
            url.as_str(),
            res.status()
        ),
        other => format!("WebSocket handshake failed: {other}"),
    }
}

/// Open an `EventSource` (`text/event-stream`). The returned connection
/// reconnects on its own; sending on `command` (or dropping it) stops it.
pub(crate) fn event_source(
    fetcher: Arc<crate::NetFetcher>,
    request: EventSourceRequest,
) -> EventSourceConn {
    let (command, commands) = mpsc::channel();
    let (tx, rx) = queue::channel(QUEUE_LIMIT);
    let failed = Events {
        tx: tx.clone(),
        waker: None,
    };
    let sender = Events {
        tx,
        waker: request.waker.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("lumen-eventsource".into())
        .spawn(move || {
            let events = sender;
            let mut state = SseState {
                last_event_id: String::new(),
                retry: EVENT_SOURCE_RETRY,
                failures: 0,
            };
            loop {
                let connection = AssertUnwindSafe(|| {
                    sse_connection(&fetcher, &request, &commands, &events, &mut state)
                });
                let outcome = catch_unwind(connection).unwrap_or_else(|_| {
                    SseOutcome::Fatal("the EventSource failed unexpectedly".to_owned())
                });
                match outcome {
                    SseOutcome::Closed => return,
                    SseOutcome::Fatal(message) => {
                        let _ = events.send(EventSourceEvent::Fatal(message));
                        return;
                    }
                    SseOutcome::Retry(message) => {
                        if events.send(EventSourceEvent::Error(message)).is_err() {
                            return;
                        }
                        if !sleep_interruptible(&commands, state.next_delay()) {
                            return;
                        }
                    }
                }
            }
        });
    if let Err(e) = spawned {
        let _ = failed.send(EventSourceEvent::Fatal(format!(
            "cannot start EventSource thread: {e}"
        )));
    }
    EventSourceConn {
        command,
        events: rx,
    }
}

/// Per-connection EventSource state surviving reconnects.
struct SseState {
    last_event_id: String,
    retry: Duration,
    /// Connections in a row that brought no event.
    failures: u32,
}

impl SseState {
    /// How long to wait before the next connection.
    fn next_delay(&mut self) -> Duration {
        let retry = self.retry.max(MIN_EVENT_SOURCE_RETRY);
        let delay = retry.saturating_mul(1 << self.failures.min(6));
        self.failures += 1;
        delay.min(MAX_EVENT_SOURCE_BACKOFF.max(retry))
    }
}

enum SseOutcome {
    /// `close()` (or a dropped connection handle).
    Closed,
    /// Reconnect after the retry delay.
    Retry(String),
    /// Permanent failure: fire `error`, stay closed.
    Fatal(String),
}

/// Wait for `delay`, returning `false` when the consumer closed us.
fn sleep_interruptible(commands: &Receiver<()>, delay: Duration) -> bool {
    !matches!(
        commands.recv_timeout(delay),
        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected)
    )
}

fn sse_connection(
    fetcher: &crate::NetFetcher,
    request: &EventSourceRequest,
    commands: &Receiver<()>,
    events: &Events<EventSourceEvent>,
    state: &mut SseState,
) -> SseOutcome {
    let url = &request.url;
    if !matches!(url.scheme(), "http" | "https") {
        return SseOutcome::Fatal(format!("unsupported EventSource scheme {url:?}"));
    }
    if url.scheme() == "http" && request.client.url.scheme() == "https" {
        return SseOutcome::Fatal(
            "mixed content: http: EventSource from an HTTPS document is blocked".to_owned(),
        );
    }
    let mut headers = vec![
        ("Accept".to_owned(), "text/event-stream".to_owned()),
        ("Cache-Control".to_owned(), "no-cache".to_owned()),
    ];
    if !state.last_event_id.is_empty() {
        headers.push(("Last-Event-ID".to_owned(), state.last_event_id.clone()));
    }
    let req = Request {
        headers,
        cache: CacheMode::NoStore,
        mode: Mode::Cors,
        credentials: if request.with_credentials {
            Credentials::Include
        } else {
            Credentials::SameOrigin
        },
        ..Request::from_client(url.clone(), Destination::Other, &request.client)
    };
    let mut sink = SseSink {
        events,
        commands,
        parser: SseParser::default(),
        last_event_id: state.last_event_id.clone(),
        retry: state.retry,
        failure: None,
        fatal: None,
        closed: false,
        got_event: false,
    };
    let result = fetcher.fetch_stream(&req, &mut sink);
    state.last_event_id = sink.last_event_id.clone();
    state.retry = sink.retry;
    if sink.got_event {
        state.failures = 0;
    }
    if sink.closed {
        return SseOutcome::Closed;
    }
    if let Some(message) = sink.fatal {
        return SseOutcome::Fatal(message);
    }
    if let Some(message) = sink.failure {
        return SseOutcome::Retry(message);
    }
    match result {
        Ok(()) => SseOutcome::Retry("EventSource connection was closed".to_owned()),
        // CORS and the like: asking again gives the same answer.
        Err(Error::Blocked(why)) => SseOutcome::Fatal(why),
        Err(e) => SseOutcome::Retry(e.to_string()),
    }
}

/// Stream consumer validating the head and feeding the parser.
struct SseSink<'a> {
    events: &'a Events<EventSourceEvent>,
    commands: &'a Receiver<()>,
    parser: SseParser,
    last_event_id: String,
    retry: Duration,
    failure: Option<String>,
    fatal: Option<String>,
    closed: bool,
    got_event: bool,
}

impl SseSink<'_> {
    fn is_closed(&mut self) -> bool {
        if !self.closed {
            self.closed = match self.commands.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => true,
                Err(mpsc::TryRecvError::Empty) => false,
            };
        }
        self.closed
    }

    fn fatal(&mut self, message: String) -> bool {
        self.fatal = Some(message);
        false
    }
}

impl FetchStream for SseSink<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        if self.is_closed() {
            return false;
        }
        self.check_head(&head)
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        if self.is_closed() {
            return false;
        }
        for event in self.parser.feed(chunk) {
            while !self.events.tx.wait_for_room(WS_POLL) {
                if self.is_closed() {
                    return false;
                }
            }
            self.got_event = true;
            self.last_event_id = event.last_event_id.clone();
            let bytes = event.event.len() + event.data.len() + event.last_event_id.len();
            let message = EventSourceEvent::Message {
                event: event.event,
                data: event.data,
                last_event_id: event.last_event_id,
            };
            if self.events.send_sized(message, bytes).is_err() {
                self.closed = true;
                return false;
            }
        }
        if self.parser.pending() > MAX_SSE_EVENT {
            self.failure = Some("EventSource event is too large".to_owned());
            return false;
        }
        if let Some(retry) = self.parser.take_retry() {
            self.retry = retry;
        }
        true
    }
}

impl SseSink<'_> {
    fn check_head(&mut self, head: &ResponseHead) -> bool {
        if head.status != 200 {
            return self.fatal(format!(
                "EventSource request failed with HTTP status {}",
                head.status
            ));
        }
        let mime = head
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.split(';').next().unwrap_or("").trim());
        if !mime.is_some_and(|m| m.eq_ignore_ascii_case("text/event-stream")) {
            return self.fatal(format!(
                "EventSource response is not text/event-stream ({})",
                mime.unwrap_or("no Content-Type")
            ));
        }
        let _ = self.events.send(EventSourceEvent::Open);
        true
    }
}

/// One dispatched event block.
struct SseEvent {
    event: String,
    data: String,
    last_event_id: String,
}

/// Incremental `text/event-stream` line parser (CR, LF and CRLF separators;
/// a split CRLF is handled across chunk boundaries).
#[derive(Default)]
struct SseParser {
    buf: Vec<u8>,
    /// How much of `buf` is known to hold no line end.
    scanned: usize,
    data: Option<String>,
    event: Option<String>,
    pending_id: Option<String>,
    last_event_id: String,
    retry: Option<Duration>,
}

impl SseParser {
    /// Bytes held of the event and line that are not complete yet.
    fn pending(&self) -> usize {
        self.buf.len() + self.data.as_ref().map_or(0, String::len)
    }

    fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        let mut i = self.scanned;
        while i < self.buf.len() {
            let byte = self.buf[i];
            if byte != b'\n' && byte != b'\r' {
                i += 1;
                continue;
            }
            // A trailing CR may be the first half of a CRLF split across
            // chunks: wait for more bytes before treating it as a separator.
            if byte == b'\r' && i + 1 == self.buf.len() {
                break;
            }
            let line = String::from_utf8_lossy(&self.buf[start..i]).into_owned();
            if byte == b'\r' && self.buf.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            start = i + 1;
            i += 1;
            self.line(&line, &mut out);
        }
        self.buf.drain(..start);
        self.scanned = i - start;
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if let Some(event) = self.dispatch() {
                out.push(event);
            }
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "data" => {
                let data = self.data.get_or_insert_with(String::new);
                data.push_str(value);
                data.push('\n');
            }
            "event" => self.event = Some(value.to_owned()),
            "id" => {
                if !value.contains('\0') {
                    self.pending_id = Some(value.to_owned());
                }
            }
            "retry" => {
                if !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(ms) = value.parse::<u64>()
                {
                    self.retry = Some(Duration::from_millis(ms));
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        if let Some(id) = self.pending_id.take() {
            self.last_event_id = id;
        }
        let mut data = self.data.take()?;
        if data.ends_with('\n') {
            data.pop();
        }
        Some(SseEvent {
            event: self.event.take().unwrap_or_else(|| "message".to_owned()),
            data,
            last_event_id: self.last_event_id.clone(),
        })
    }

    fn take_retry(&mut self) -> Option<Duration> {
        self.retry.take()
    }
}

/// For `crate::damaged`: an event stream, whole and in pieces.
#[cfg(test)]
pub(crate) fn read_events(bytes: &[u8]) {
    let mut whole = SseParser::default();
    let count = whole.feed(bytes).len();
    let mut pieces = SseParser::default();
    let mut found = 0;
    for piece in bytes.chunks(3) {
        found += pieces.feed(piece).len();
    }
    assert_eq!((count, whole.take_retry()), (found, pieces.take_retry()));
}

/// For `crate::damaged`: what a server sends on an open WebSocket.
#[cfg(test)]
pub(crate) fn read_messages(bytes: &[u8]) {
    let socket = std::io::Cursor::new(bytes.to_vec());
    let role = tungstenite::protocol::Role::Client;
    let mut socket = tungstenite::WebSocket::from_raw_socket(socket, role, Some(ws_config()));
    while socket.read().is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_event_stream_blocks() {
        let mut parser = SseParser::default();
        let mut events = parser.feed(b"data: hello\n\n");
        assert_eq!(events.len(), 1);
        let event = events.pop().unwrap();
        assert_eq!(event.event, "message");
        assert_eq!(event.data, "hello");
        assert_eq!(event.last_event_id, "");

        events = parser.feed(b": comment\r\nevent: ping\r\nid: 7\r\ndata: a\r\ndata: b\r\n\r\n");
        assert_eq!(events.len(), 1);
        let event = events.pop().unwrap();
        assert_eq!(event.event, "ping");
        assert_eq!(event.data, "a\nb");
        assert_eq!(event.last_event_id, "7");
        assert_eq!(parser.last_event_id, "7");

        // A CRLF split across chunks is a single separator.
        let mut parser = SseParser::default();
        assert!(parser.feed(b"data: x\r").is_empty());
        let events = parser.feed(b"\n\r\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "x");
    }

    /// A line that arrives byte by byte is looked at once, not once per
    /// chunk, and the parser says how much it holds.
    #[test]
    fn long_lines_are_scanned_once() {
        let mut parser = SseParser::default();
        for i in 1..=10_000 {
            assert!(parser.feed(b"x").is_empty());
            assert_eq!((parser.scanned, parser.pending()), (i, i));
        }
        assert!(parser.feed(b"\r").is_empty());
        assert_eq!(parser.scanned, 10_000, "the CR may be half of a CRLF");
        assert!(parser.feed(b"\ndata: a\ndata: b").is_empty());
        assert_eq!(parser.pending(), "a\n".len() + "data: b".len());
        assert_eq!(parser.feed(b"\n\n")[0].data, "a\nb");
        assert_eq!((parser.scanned, parser.pending()), (0, 0));
    }

    #[test]
    fn reconnection_delays_have_a_minimum_and_grow() {
        let mut state = SseState {
            last_event_id: String::new(),
            retry: Duration::ZERO,
            failures: 0,
        };
        let delays: Vec<u64> = (0..8).map(|_| state.next_delay().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
        // A server may ask for more than the backoff ever takes.
        state.retry = Duration::from_secs(600);
        assert_eq!(state.next_delay(), state.retry);
        state.retry = Duration::MAX;
        assert_eq!(state.next_delay(), state.retry);
    }

    #[test]
    fn retry_field_updates_delay() {
        let mut parser = SseParser::default();
        parser.feed(b"retry: 1500\n\n");
        assert_eq!(parser.take_retry(), Some(Duration::from_millis(1500)));
        assert_eq!(parser.take_retry(), None);
        parser.feed(b"retry: 12x\n\n");
        assert_eq!(parser.take_retry(), None);
    }
}
