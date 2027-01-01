//! WebSocket and EventSource integration tests against in-process servers on
//! 127.0.0.1 (no internet access needed).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use lumen_common::net::{
    Client, EventSourceEvent, EventSourceRequest, Fetcher, WebSocketCommand, WebSocketConn,
    WebSocketEvent, WebSocketRequest,
};
use lumen_common::{Url, queue};
use lumen_net::NetFetcher;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, accept_hdr};

const TIMEOUT: Duration = Duration::from_secs(5);

fn next(conn: &WebSocketConn) -> WebSocketEvent {
    conn.events
        .recv_timeout(TIMEOUT)
        .expect("no WebSocket event")
}

fn headers_of(request: &Request) -> Vec<(String, String)> {
    request
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// An echo WebSocket server that answers with `Sec-WebSocket-Protocol: chat`
/// and reports the handshake headers.
#[allow(clippy::result_large_err)]
fn echo_server() -> (u16, Receiver<Vec<(String, String)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut seen = Vec::new();
        let mut ws = accept_hdr(
            stream,
            |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
                seen = headers_of(request);
                response
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", "chat".parse().unwrap());
                Ok(response)
            },
        )
        .unwrap();
        let _ = tx.send(seen);
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => ws.send(Message::Text(text)).unwrap(),
                Ok(Message::Binary(bytes)) => ws.send(Message::Binary(bytes)).unwrap(),
                Ok(Message::Close(_)) => {
                    let _ = ws.flush();
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    (port, rx)
}

/// A server that closes the connection right after the handshake.
#[allow(clippy::result_large_err)]
fn closing_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |_: &Request, response: Response| Ok(response)).unwrap();
        ws.send(Message::Close(Some(CloseFrame {
            code: CloseCode::Away,
            reason: "shutdown".into(),
        })))
        .unwrap();
        let _ = ws.flush();
        let _ = ws.read();
    });
    port
}

#[test]
#[allow(clippy::result_large_err)]
fn websocket_roundtrip_protocols_and_headers() {
    let (port, seen) = echo_server();
    let fetcher = NetFetcher::new();
    let http = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    fetcher.set_document_cookie(&Client::top(http.clone()), "sid=42; Path=/");
    let conn = fetcher
        .websocket(WebSocketRequest {
            url: Url::parse(&format!("ws://127.0.0.1:{port}/echo?x=1")).unwrap(),
            protocols: vec!["chat".to_owned(), "superchat".to_owned()],
            client: Client::top(http.clone()),
            waker: None,
        })
        .unwrap();

    let headers = seen.recv_timeout(TIMEOUT).expect("server saw no handshake");
    assert_eq!(
        header(&headers, "origin"),
        Some(http.origin().ascii_serialization().as_str())
    );
    assert_eq!(
        header(&headers, "sec-websocket-protocol"),
        Some("chat, superchat")
    );
    assert!(
        header(&headers, "user-agent").is_some_and(|ua| ua.contains("Lumen")),
        "{headers:?}"
    );
    assert_eq!(header(&headers, "cookie"), Some("sid=42"), "{headers:?}");

    match next(&conn) {
        WebSocketEvent::Open { protocol, .. } => assert_eq!(protocol, "chat"),
        other => panic!("expected open, got {other:?}"),
    }
    conn.command
        .send(WebSocketCommand::Text("hello".to_owned()))
        .unwrap();
    match next(&conn) {
        WebSocketEvent::Text(text) => assert_eq!(text, "hello"),
        other => panic!("expected text, got {other:?}"),
    }
    conn.command
        .send(WebSocketCommand::Binary(vec![1, 2, 3, 255]))
        .unwrap();
    match next(&conn) {
        WebSocketEvent::Binary(bytes) => assert_eq!(bytes, [1, 2, 3, 255]),
        other => panic!("expected binary, got {other:?}"),
    }
    conn.command
        .send(WebSocketCommand::Close {
            code: 4000,
            reason: "bye".to_owned(),
        })
        .unwrap();
    match next(&conn) {
        WebSocketEvent::Close {
            code,
            reason,
            was_clean,
        } => {
            assert_eq!(code, 4000);
            assert_eq!(reason, "bye");
            assert!(was_clean);
        }
        other => panic!("expected close, got {other:?}"),
    }
}

#[test]
#[allow(clippy::result_large_err)]
fn websocket_reports_server_close() {
    let port = closing_server();
    let fetcher = NetFetcher::new();
    let conn = fetcher
        .websocket(WebSocketRequest {
            url: Url::parse(&format!("ws://127.0.0.1:{port}/")).unwrap(),
            protocols: Vec::new(),
            client: Client::top(Url::parse("http://example.com/").unwrap()),
            waker: None,
        })
        .unwrap();
    assert!(matches!(next(&conn), WebSocketEvent::Open { .. }));
    match next(&conn) {
        WebSocketEvent::Close {
            code,
            reason,
            was_clean,
        } => {
            assert_eq!(code, 1001);
            assert_eq!(reason, "shutdown");
            assert!(was_clean);
        }
        other => panic!("expected close, got {other:?}"),
    }
}

#[test]
fn websocket_mixed_content_is_refused() {
    let fetcher = NetFetcher::new();
    let conn = fetcher
        .websocket(WebSocketRequest {
            url: Url::parse("ws://example.test/socket").unwrap(),
            protocols: Vec::new(),
            client: Client::top(Url::parse("https://example.test/").unwrap()),
            waker: None,
        })
        .unwrap();
    // (Not for want of such a server.)
    assert!(matches!(next(&conn), WebSocketEvent::Error(why) if why.contains("Mixed Content")));
    assert!(matches!(
        next(&conn),
        WebSocketEvent::Close {
            code: 1006,
            was_clean: false,
            ..
        }
    ));
}

/// Messages (1 MiB each) the flooding server sends, and how many it may get
/// rid of while nobody takes them: 17 in the queue, the rest in buffers.
const FLOOD: usize = 100;
const FLOOD_WAITING: usize = 40;

/// A server that sends `FLOOD` messages, counting them, then answers the
/// close.
#[allow(clippy::result_large_err)]
fn flooding_server() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&sent);
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = accept_hdr(stream, |_: &Request, response: Response| Ok(response)).unwrap();
        for i in 0..FLOOD {
            let message = Message::Binary(vec![i as u8; 1 << 20].into());
            if ws.send(message).is_err() {
                return;
            }
            counter.fetch_add(1, Ordering::SeqCst);
        }
        while ws.read().is_ok() {}
    });
    (port, sent)
}

/// How many messages the server got rid of when it no longer makes progress
/// (on a very slow machine: fewer than it could have).
fn stopped(sent: &AtomicUsize) -> usize {
    let mut last = 0;
    loop {
        thread::sleep(Duration::from_millis(500));
        let now = sent.load(Ordering::SeqCst);
        if now == last && now > 0 {
            return now;
        }
        last = now;
    }
}

fn open(port: u16) -> WebSocketConn {
    let conn = NetFetcher::new()
        .websocket(WebSocketRequest {
            url: Url::parse(&format!("ws://127.0.0.1:{port}/")).unwrap(),
            protocols: Vec::new(),
            client: Client::top(Url::parse("http://example.com/").unwrap()),
            waker: None,
        })
        .unwrap();
    assert!(matches!(next(&conn), WebSocketEvent::Open { .. }));
    conn
}

/// While the tab does not take messages, the server is not read; then
/// everything arrives.
#[test]
fn unread_websocket_messages_stop_the_server() {
    let (port, sent) = flooding_server();
    let conn = open(port);
    let sent = stopped(&sent);
    assert!(sent < FLOOD_WAITING, "{sent} MiB");
    for i in 0..FLOOD {
        match next(&conn) {
            WebSocketEvent::Binary(bytes) => {
                assert_eq!((bytes.len(), bytes[0]), (1 << 20, i as u8));
            }
            other => panic!("expected message {i}, got {other:?}"),
        }
    }
}

/// A full queue does not keep a socket from closing properly.
#[test]
fn a_websocket_closes_with_a_full_queue() {
    let (port, sent) = flooding_server();
    let conn = open(port);
    stopped(&sent);
    conn.command
        .send(WebSocketCommand::Close {
            code: 4000,
            reason: String::new(),
        })
        .unwrap();
    let mut messages = 0;
    loop {
        match next(&conn) {
            WebSocketEvent::Binary(_) => messages += 1,
            WebSocketEvent::Close {
                code, was_clean, ..
            } => {
                assert_eq!((code, was_clean), (4000, true));
                break;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(messages < FLOOD, "no messages after close()");
}

#[test]
fn websockets_do_not_connect_to_bad_ports() {
    let conn = NetFetcher::new()
        .websocket(WebSocketRequest {
            url: Url::parse("ws://127.0.0.1:6667/").unwrap(),
            protocols: Vec::new(),
            client: Client::top(Url::parse("http://example.com/").unwrap()),
            waker: None,
        })
        .unwrap();
    match next(&conn) {
        WebSocketEvent::Error(why) => assert!(why.contains("restricted"), "{why}"),
        other => panic!("expected an error, got {other:?}"),
    }
    assert!(matches!(
        next(&conn),
        WebSocketEvent::Close { code: 1006, .. }
    ));
}

/// One EventSource HTTP connection as seen by the test server.
struct SseSeen {
    headers: String,
}

/// Serve `text/event-stream` twice: first with a retry, an id, named events,
/// then close; the second connection must carry `Last-Event-ID`.
fn sse_server() -> (u16, Receiver<SseSeen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = channel();
    thread::spawn(move || {
        for attempt in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                headers.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let _ = tx.send(SseSeen {
                headers: headers.clone(),
            });
            let mut stream = stream;
            if attempt == 0 {
                let body = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                            Cache-Control: no-cache\r\nConnection: close\r\n\r\n\
                            retry: 50\nid: 1\ndata: one\n\nevent: ping\ndata: p\n\n";
                stream.write_all(body.as_bytes()).unwrap();
            } else {
                let body = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                            Connection: close\r\n\r\n\
                            data: two\n\n";
                stream.write_all(body.as_bytes()).unwrap();
            }
            stream.flush().unwrap();
            drop(stream);
        }
    });
    (port, rx)
}

fn next_source(events: &queue::Receiver<EventSourceEvent>) -> EventSourceEvent {
    events.recv_timeout(TIMEOUT).expect("no EventSource event")
}

#[test]
fn event_source_streams_and_reconnects() {
    let (port, seen) = sse_server();
    let fetcher = Arc::new(NetFetcher::new());
    let conn = fetcher
        .clone()
        .event_source(EventSourceRequest {
            url: Url::parse(&format!("http://127.0.0.1:{port}/events")).unwrap(),
            with_credentials: false,
            client: Client::top(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()),
            waker: None,
        })
        .unwrap();

    assert!(matches!(next_source(&conn.events), EventSourceEvent::Open));
    match next_source(&conn.events) {
        EventSourceEvent::Message {
            event,
            data,
            last_event_id,
        } => {
            assert_eq!(event, "message");
            assert_eq!(data, "one");
            assert_eq!(last_event_id, "1");
        }
        other => panic!("expected message, got {other:?}"),
    }
    match next_source(&conn.events) {
        EventSourceEvent::Message { event, data, .. } => {
            assert_eq!(event, "ping");
            assert_eq!(data, "p");
        }
        other => panic!("expected named message, got {other:?}"),
    }
    assert!(matches!(
        next_source(&conn.events),
        EventSourceEvent::Error(_)
    ));
    assert!(matches!(next_source(&conn.events), EventSourceEvent::Open));
    match next_source(&conn.events) {
        EventSourceEvent::Message { data, .. } => assert_eq!(data, "two"),
        other => panic!("expected reconnected message, got {other:?}"),
    }

    let first = seen.recv_timeout(TIMEOUT).unwrap();
    assert!(
        first.headers.contains("accept: text/event-stream"),
        "{}",
        first.headers
    );
    let second = seen.recv_timeout(TIMEOUT).unwrap();
    assert!(
        second
            .headers
            .to_ascii_lowercase()
            .contains("last-event-id: 1"),
        "{}",
        second.headers
    );
    drop(conn);
}

#[test]
fn event_source_fails_on_non_event_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        stream
            .write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
    });
    let fetcher = Arc::new(NetFetcher::new());
    let conn = fetcher
        .clone()
        .event_source(EventSourceRequest {
            url: Url::parse(&format!("http://127.0.0.1:{port}/events")).unwrap(),
            with_credentials: false,
            client: Client::top(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()),
            waker: None,
        })
        .unwrap();
    match next_source(&conn.events) {
        EventSourceEvent::Fatal(message) => assert!(message.contains("404"), "{message}"),
        other => panic!("expected fatal, got {other:?}"),
    }
    let _ = conn.events.recv_timeout(Duration::from_millis(200));
}

#[test]
fn event_source_reads_from_a_raw_socket() {
    // The parser also sees a chunked body (no Content-Length, connection
    // kept open) and emits each event as it arrives.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
            .unwrap();
        let chunk = b"data: early\n\n";
        stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .unwrap();
        stream.write_all(chunk).unwrap();
        stream.write_all(b"\r\n").unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(100));
        let chunk = b"data: late\n\n";
        stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .unwrap();
        stream.write_all(chunk).unwrap();
        stream.write_all(b"\r\n").unwrap();
        stream.flush().unwrap();
        thread::sleep(Duration::from_millis(100));
    });
    let fetcher = Arc::new(NetFetcher::new());
    let conn = fetcher
        .clone()
        .event_source(EventSourceRequest {
            url: Url::parse(&format!("http://127.0.0.1:{port}/events")).unwrap(),
            with_credentials: false,
            client: Client::top(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()),
            waker: None,
        })
        .unwrap();
    assert!(matches!(next_source(&conn.events), EventSourceEvent::Open));
    match next_source(&conn.events) {
        EventSourceEvent::Message { data, .. } => assert_eq!(data, "early"),
        other => panic!("expected first chunk, got {other:?}"),
    }
    match next_source(&conn.events) {
        EventSourceEvent::Message { data, .. } => assert_eq!(data, "late"),
        other => panic!("expected second chunk, got {other:?}"),
    }
}
