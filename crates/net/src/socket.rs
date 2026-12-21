//! WebSocket and EventSource connections.
//!
//! Both run on their own thread (blocking IO) and hand events to the tab
//! thread over `std::sync::mpsc` channels; the scripting context polls them
//! next to fetch results. One thread per socket: a WebSocket reads with a
//! short socket timeout so close/commands are noticed promptly; an
//! `EventSource` drives the shared [`Fetcher::fetch_stream`] path and parses
//! `text/event-stream` incrementally, reconnecting per the EventSource rules.

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::net::{
    CacheMode, Credentials, Destination, EventSourceConn, EventSourceEvent, EventSourceRequest,
    FetchStream, Fetcher, Request, ResponseHead, WebSocketCommand, WebSocketConn, WebSocketEvent,
    WebSocketRequest, user_agent_for,
};
use lumen_common::prefs::EnginePrefs;
use tungstenite::client::{ClientRequestBuilder, IntoClientRequest, client_with_config};
use tungstenite::client_tls_with_config;
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{Message, WebSocketConfig};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, HandshakeError};

use crate::{TIMEOUT, cookie, site};

/// How long a blocking WebSocket read waits before commands are checked.
const WS_POLL: Duration = Duration::from_millis(250);
/// Largest message either direction accepts (memory bound).
const WS_MAX_MESSAGE: usize = 16 << 20;
/// Per-socket read/write buffers (tungstenite defaults to 128 KiB each).
const WS_BUFFER: usize = 8 << 10;
/// How long a locally initiated close waits for the peer's close frame.
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// EventSource reconnection delay when the server sends no `retry`.
const EVENT_SOURCE_RETRY: Duration = Duration::from_secs(3);

/// Event sender that wakes the tab thread after queueing (script passes the
/// host's waker in the request; `None` in tests and headless probes).
struct Events<T> {
    tx: Sender<T>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T> Events<T> {
    fn send(&self, event: T) -> std::result::Result<(), ()> {
        if self.tx.send(event).is_err() {
            return Err(());
        }
        if let Some(waker) = &self.waker {
            waker();
        }
        Ok(())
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

/// Open a WebSocket: returns immediately, the handshake and IO run on the
/// socket thread. Failures arrive as `Error` + `Close` events.
pub(crate) fn websocket(
    request: WebSocketRequest,
    agent: ureq::Agent,
    prefs: Arc<EnginePrefs>,
) -> WebSocketConn {
    let (command, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let sender = Events {
        tx: events.clone(),
        waker: request.waker.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("lumen-websocket".into())
        .spawn(move || ws_thread(&request, &agent, &prefs, &commands, &sender));
    if let Err(e) = spawned {
        let _ = events.send(WebSocketEvent::Error(format!(
            "cannot start WebSocket thread: {e}"
        )));
        let _ = events.send(WebSocketEvent::Close {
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

/// `http`/`https` form of a `ws`/`wss` URL (cookie jar lookups).
fn http_equivalent(url: &Url) -> Url {
    let mut http = url.clone();
    let scheme = if url.scheme() == "wss" {
        "https"
    } else {
        "http"
    };
    let _ = http.set_scheme(scheme);
    http
}

fn ws_thread(
    request: &WebSocketRequest,
    agent: &ureq::Agent,
    prefs: &EnginePrefs,
    commands: &Receiver<WebSocketCommand>,
    events: &Events<WebSocketEvent>,
) {
    if let Err(message) = ws_session(request, agent, prefs, commands, events) {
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
    agent: &ureq::Agent,
    prefs: &EnginePrefs,
    commands: &Receiver<WebSocketCommand>,
    events: &Events<WebSocketEvent>,
) -> Result<(), String> {
    let url = &request.url;
    let tls = match url.scheme() {
        "ws" => false,
        "wss" => true,
        other => return Err(format!("unsupported WebSocket scheme {other}")),
    };
    if !tls
        && request
            .top_level
            .as_ref()
            .is_some_and(|top| top.scheme() == "https")
    {
        return Err("mixed content: ws: from an HTTPS document is blocked".to_owned());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "WebSocket URL has no host".to_owned())?;
    let port = url
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });
    let stream = connect(host.trim_matches(['[', ']']), port)
        .map_err(|e| format!("cannot connect to {host}:{port}: {e}"))?;
    let _ = stream.set_nodelay(true);

    let prefs = prefs.get();
    let third_party = prefs.block_third_party_cookies
        && request
            .top_level
            .as_ref()
            .is_some_and(|top| site::is_third_party(url, top));
    let cookies = if third_party {
        String::new()
    } else {
        cookie::jar_cookies(agent, &http_equivalent(url), true)
    };

    let uri: tungstenite::http::Uri = url
        .as_str()
        .parse()
        .map_err(|e| format!("invalid WebSocket URI: {e}"))?;
    let mut builder = ClientRequestBuilder::new(uri);
    if !request.origin.is_empty() {
        builder = builder.with_header("Origin", request.origin.clone());
    }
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
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = stream.try_clone().ok().map(|sock| {
        let done = done.clone();
        std::thread::spawn(move || {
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
        client_tls_with_config(handshake, stream, Some(ws_config()), None)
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
    if !third_party {
        cookie::store_set_cookies(
            agent,
            &http_equivalent(url),
            response
                .headers()
                .get_all("set-cookie")
                .into_iter()
                .filter_map(|v| v.to_str().ok()),
        );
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

    set_timeouts(ws.get_mut(), Some(WS_POLL), Some(Duration::from_secs(10)));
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
        match ws.read() {
            Ok(Message::Text(text)) => {
                if events
                    .send(WebSocketEvent::Text(text.as_str().to_owned()))
                    .is_err()
                {
                    return Ok(());
                }
            }
            Ok(Message::Binary(bytes)) => {
                if events.send(WebSocketEvent::Binary(bytes.to_vec())).is_err() {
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

fn connect(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let addrs = (host, port).to_socket_addrs()?;
    let mut last = std::io::Error::new(ErrorKind::NotFound, "no address");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn set_timeouts(
    stream: &mut MaybeTlsStream<TcpStream>,
    read: Option<Duration>,
    write: Option<Duration>,
) {
    match stream {
        MaybeTlsStream::Plain(sock) => {
            let _ = sock.set_read_timeout(read);
            let _ = sock.set_write_timeout(write);
        }
        MaybeTlsStream::Rustls(tls) => {
            let _ = tls.sock.set_read_timeout(read);
            let _ = tls.sock.set_write_timeout(write);
        }
        _ => {}
    }
}

/// Open an `EventSource` (`text/event-stream`). The returned connection
/// reconnects on its own; sending on `command` (or dropping it) stops it.
pub(crate) fn event_source(
    fetcher: Arc<crate::NetFetcher>,
    request: EventSourceRequest,
) -> EventSourceConn {
    let (command, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let sender = Events {
        tx: events.clone(),
        waker: request.waker.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("lumen-eventsource".into())
        .spawn(move || {
            let events = sender;
            let mut state = SseState {
                last_event_id: String::new(),
                retry: EVENT_SOURCE_RETRY,
            };
            loop {
                match sse_connection(&fetcher, &request, &commands, &events, &mut state) {
                    SseOutcome::Closed => return,
                    SseOutcome::Fatal(message) => {
                        let _ = events.send(EventSourceEvent::Fatal(message));
                        return;
                    }
                    SseOutcome::Retry(message) => {
                        if events.send(EventSourceEvent::Error(message)).is_err() {
                            return;
                        }
                        if !sleep_interruptible(&commands, state.retry) {
                            return;
                        }
                    }
                }
            }
        });
    if let Err(e) = spawned {
        let _ = events.send(EventSourceEvent::Fatal(format!(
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
    if url.scheme() == "http"
        && request
            .document
            .as_ref()
            .is_some_and(|doc| doc.scheme() == "https")
    {
        return SseOutcome::Fatal(
            "mixed content: http: EventSource from an HTTPS document is blocked".to_owned(),
        );
    }
    let document = request.document.as_ref();
    let same_origin = document.is_some_and(|doc| doc.origin() == url.origin());
    let mut header_map: Vec<(&str, String)> = vec![
        ("Accept", "text/event-stream".to_owned()),
        ("Cache-Control", "no-cache".to_owned()),
    ];
    if !same_origin && let Some(doc) = document {
        header_map.push(("Origin", doc.origin().ascii_serialization()));
    }
    if !state.last_event_id.is_empty() {
        header_map.push(("Last-Event-ID", state.last_event_id.clone()));
    }
    let req = Request {
        url: url.clone(),
        method: lumen_common::net::Method::Get,
        headers: header_map
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
        body: None,
        destination: Destination::Other,
        referrer: None,
        cache: CacheMode::NoStore,
        credentials: if request.with_credentials || same_origin {
            Credentials::Include
        } else {
            Credentials::Omit
        },
        top_level: document.cloned(),
    };
    let mut sink = SseSink {
        events,
        commands,
        parser: SseParser::default(),
        last_event_id: state.last_event_id.clone(),
        allow_cors: document
            .and_then(|doc| (!same_origin).then(|| doc.origin().ascii_serialization())),
        with_credentials: request.with_credentials,
        retry: state.retry,
        failure: None,
        fatal: None,
        closed: false,
    };
    let result = fetcher.fetch_stream(&req, &mut sink);
    state.last_event_id = sink.last_event_id.clone();
    state.retry = sink.retry;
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
        Err(e) => SseOutcome::Retry(e.to_string()),
    }
}

/// Stream consumer validating the head and feeding the parser.
struct SseSink<'a> {
    events: &'a Events<EventSourceEvent>,
    commands: &'a Receiver<()>,
    parser: SseParser,
    last_event_id: String,
    allow_cors: Option<String>,
    with_credentials: bool,
    retry: Duration,
    failure: Option<String>,
    fatal: Option<String>,
    closed: bool,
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

    fn header<'h>(head: &'h ResponseHead, name: &str) -> Option<&'h str> {
        head.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

impl FetchStream for SseSink<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        if self.is_closed() {
            return false;
        }
        let Some(origin) = self.allow_cors.as_deref() else {
            return self.check_head(&head);
        };
        let allowed = match Self::header(&head, "access-control-allow-origin") {
            Some("*") => !self.with_credentials,
            Some(value) => value == origin,
            None => false,
        };
        if !allowed {
            return self.fatal(format!(
                "EventSource CORS check failed for {}",
                head.url.as_str()
            ));
        }
        self.check_head(&head)
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        if self.is_closed() {
            return false;
        }
        for event in self.parser.feed(chunk) {
            self.last_event_id = event.last_event_id.clone();
            if self
                .events
                .send(EventSourceEvent::Message {
                    event: event.event,
                    data: event.data,
                    last_event_id: event.last_event_id,
                })
                .is_err()
            {
                self.closed = true;
                return false;
            }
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
    data: Option<String>,
    event: Option<String>,
    pending_id: Option<String>,
    last_event_id: String,
    retry: Option<Duration>,
}

impl SseParser {
    fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        let mut i = 0;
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
