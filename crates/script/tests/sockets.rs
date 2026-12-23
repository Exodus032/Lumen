//! `WebSocket`/`EventSource` script API tests: URL/protocol validation,
//! readyState, event dispatch, binaryType, sends and close/error paths, over
//! a fake fetcher that hands the test the other end of each connection.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::MapFetcher;
use lumen_common::net::{
    EventSourceConn, EventSourceEvent, EventSourceRequest, Fetcher, WebSocketCommand,
    WebSocketConn, WebSocketEvent, WebSocketRequest,
};
use lumen_common::script::{ScriptContext, ScriptService};
use lumen_common::{Result, Url, queue};
use lumen_script::ScriptEngine;
use support::{DOC_URL, Recorder, TestHost, TestStyle, doc, services};

/// The fake fetcher: records handshake requests and keeps the test end of
/// both channels so the test can play the server.
#[derive(Default)]
struct FakeSockets {
    ws_requests: Mutex<Vec<WebSocketRequest>>,
    ws_commands: Mutex<Option<Receiver<WebSocketCommand>>>,
    ws_events: Mutex<Option<queue::Sender<WebSocketEvent>>>,
    es_requests: Mutex<Vec<EventSourceRequest>>,
    es_commands: Mutex<Option<Receiver<()>>>,
    es_events: Mutex<Option<queue::Sender<EventSourceEvent>>>,
}

impl FakeSockets {
    fn ws_requests(&self) -> Vec<WebSocketRequest> {
        self.ws_requests.lock().unwrap().clone()
    }

    fn es_requests(&self) -> Vec<EventSourceRequest> {
        self.es_requests.lock().unwrap().clone()
    }

    fn ws_command(&self) -> Option<WebSocketCommand> {
        self.ws_commands
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(2)).ok())
    }

    fn ws_pending(&self) -> Option<WebSocketCommand> {
        self.ws_commands
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
    }

    fn es_command(&self) -> bool {
        self.es_commands
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|rx| rx.recv_timeout(Duration::from_secs(2)).is_ok())
    }

    fn send_ws(&self, event: WebSocketEvent) {
        self.ws_events
            .lock()
            .unwrap()
            .as_ref()
            .expect("no WebSocket connection")
            .send(event, 0)
            .unwrap();
    }

    fn send_es(&self, event: EventSourceEvent) {
        self.es_events
            .lock()
            .unwrap()
            .as_ref()
            .expect("no EventSource connection")
            .send(event, 0)
            .unwrap();
    }
}

impl Fetcher for FakeSockets {
    fn fetch(&self, _: &lumen_common::net::Request) -> Result<lumen_common::net::Response> {
        Err(lumen_common::Error::Network("not used".to_owned()))
    }

    fn websocket(&self, request: WebSocketRequest) -> Result<WebSocketConn> {
        self.ws_requests.lock().unwrap().push(request);
        let (command, commands) = channel();
        let (events, receiver) = queue::channel(1 << 20);
        *self.ws_commands.lock().unwrap() = Some(commands);
        *self.ws_events.lock().unwrap() = Some(events);
        Ok(WebSocketConn {
            command,
            events: receiver,
        })
    }

    fn event_source(self: Arc<Self>, request: EventSourceRequest) -> Result<EventSourceConn> {
        self.es_requests.lock().unwrap().push(request);
        let (command, commands) = channel();
        let (events, receiver) = queue::channel(1 << 20);
        *self.es_commands.lock().unwrap() = Some(commands);
        *self.es_events.lock().unwrap() = Some(events);
        Ok(EventSourceConn {
            command,
            events: receiver,
        })
    }
}

fn fixture(fake: Arc<FakeSockets>) -> (Rc<RefCell<TestHost>>, Box<dyn ScriptContext>) {
    let host = Rc::new(RefCell::new(TestHost::new(doc())));
    let style = Arc::new(TestStyle::default());
    let recorder = Arc::new(Recorder::new(MapFetcher::new()));
    let mut services = services(style, recorder);
    services.fetcher = fake;
    let engine = ScriptEngine::new();
    let ctx = engine.create_context(host.clone(), &services);
    (host, ctx)
}

fn run(ctx: &mut dyn ScriptContext, js: &str) {
    ctx.run_classic(js, &Url::parse(DOC_URL).unwrap(), None);
    ctx.run_pending(Instant::now());
}

fn logs(host: &Rc<RefCell<TestHost>>) -> Vec<String> {
    host.borrow().logs()
}

const HANDLERS: &str = "globalThis.log = s => console.log(s);\
const ws = new WebSocket('wss://example.test/chat', ['chat', 'superchat']);\
ws.onopen = () => log('open:' + ws.protocol + ':' + ws.extensions);\
ws.onmessage = e => log('msg:' + (typeof e.data === 'string' ? e.data : 'bin' + e.data.byteLength) + ':' + e.origin);\
ws.onerror = () => log('error');\
ws.onclose = e => log('close:' + e.code + ':' + e.reason + ':' + e.wasClean);";

#[test]
fn websocket_open_send_message_binary_and_close() {
    let fake = Arc::new(FakeSockets::default());
    let (host, mut ctx) = fixture(fake.clone());
    run(&mut *ctx, HANDLERS);

    let request = fake.ws_requests().remove(0);
    assert_eq!(request.url.as_str(), "wss://example.test/chat");
    assert_eq!(request.protocols, ["chat", "superchat"]);
    assert_eq!(request.client.initiator.serialized(), "https://example.com");

    run(
        &mut *ctx,
        "log('state:' + ws.readyState); ws.send('early');",
    );
    assert_eq!(logs(&host), ["state:0"]);
    assert_eq!(fake.ws_pending(), None, "CONNECTING must buffer sends");

    fake.send_ws(WebSocketEvent::Open {
        protocol: "chat".to_owned(),
        extensions: String::new(),
    });
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host).last().unwrap(), "open:chat:");
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Text("early".to_owned()))
    );

    run(
        &mut *ctx,
        "ws.send('hello'); ws.send(new Uint8Array([1, 2, 3])); ws.send(42); \
         ws.binaryType = 'arraybuffer'; log('state:' + ws.readyState + ':' + ws.url);",
    );
    assert_eq!(
        logs(&host).last().unwrap(),
        "state:1:wss://example.test/chat"
    );
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Text("hello".to_owned()))
    );
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Binary(vec![1, 2, 3]))
    );
    // Other values go as their string (WebIDL's USVString branch).
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Text("42".to_owned()))
    );

    fake.send_ws(WebSocketEvent::Text("reply".to_owned()));
    fake.send_ws(WebSocketEvent::Binary(vec![9, 8, 7, 6]));
    ctx.run_pending(Instant::now());
    assert_eq!(
        logs(&host),
        [
            "state:0",
            "open:chat:",
            "state:1:wss://example.test/chat",
            "msg:reply:wss://example.test",
            "msg:bin4:wss://example.test",
        ]
    );

    run(
        &mut *ctx,
        "ws.close(4000, 'bye'); log('closed:' + ws.readyState);",
    );
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Close {
            code: 4000,
            reason: "bye".to_owned()
        })
    );
    assert_eq!(logs(&host).last().unwrap(), "closed:2");

    fake.send_ws(WebSocketEvent::Close {
        code: 4000,
        reason: "bye".to_owned(),
        was_clean: true,
    });
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host).last().unwrap(), "close:4000:bye:true");
    run(&mut *ctx, "log('final:' + ws.readyState);");
    assert_eq!(logs(&host).last().unwrap(), "final:3");

    // Anything script sends now is rejected.
    run(
        &mut *ctx,
        "try { ws.send('late'); } catch (e) { log('throw:' + e.name); }",
    );
    assert_eq!(logs(&host).last().unwrap(), "throw:InvalidStateError");
}

#[test]
fn websocket_url_validation_and_mixed_content() {
    let fake = Arc::new(FakeSockets::default());
    let (host, mut ctx) = fixture(fake.clone());
    run(
        &mut *ctx,
        "globalThis.log = s => console.log(s);\
         const err = f => { try { f(); log('ok'); } catch (e) { log(e.name); } };\
         err(() => new WebSocket('ftp://example.test/'));\
         err(() => new WebSocket('ws://example.test/#frag'));\
         err(() => new WebSocket('wss://example.test/', 'bad protocol'));\
         err(() => new WebSocket('wss://example.test/', ['x', 'x']));\
         err(() => new WebSocket('ws://example.test/'));\
         new WebSocket('https://example.test/secure');",
    );
    assert_eq!(
        logs(&host),
        [
            "SyntaxError",
            "SyntaxError",
            "SyntaxError",
            "SyntaxError",
            "SecurityError",
        ]
    );
    let request = fake.ws_requests().remove(0);
    assert_eq!(request.url.as_str(), "wss://example.test/secure");
}

#[test]
fn event_source_lifecycle_and_named_events() {
    let fake = Arc::new(FakeSockets::default());
    let (host, mut ctx) = fixture(fake.clone());
    run(
        &mut *ctx,
        "globalThis.log = s => console.log(s);\
         const es = new EventSource('/events', { withCredentials: true });\
         es.onopen = () => log('open:' + es.readyState);\
         es.onerror = () => log('error:' + es.readyState);\
         es.onmessage = e => log('message:' + e.data + ':' + e.lastEventId);\
         es.addEventListener('ping', e => log('ping:' + e.data + ':' + e.lastEventId));",
    );
    let request = fake.es_requests().remove(0);
    assert_eq!(request.url.as_str(), "https://example.com/events");
    assert!(request.with_credentials);
    assert_eq!(request.client.url.as_str(), DOC_URL);

    fake.send_es(EventSourceEvent::Open);
    ctx.run_pending(Instant::now());
    fake.send_es(EventSourceEvent::Message {
        event: "message".to_owned(),
        data: "hello".to_owned(),
        last_event_id: "3".to_owned(),
    });
    fake.send_es(EventSourceEvent::Message {
        event: "ping".to_owned(),
        data: "pong".to_owned(),
        last_event_id: "4".to_owned(),
    });
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host), ["open:1", "message:hello:3", "ping:pong:4"]);

    fake.send_es(EventSourceEvent::Error("offline".to_owned()));
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host).last().unwrap(), "error:0");
    fake.send_es(EventSourceEvent::Open);
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host).last().unwrap(), "open:1");

    fake.send_es(EventSourceEvent::Fatal("HTTP status 404".to_owned()));
    ctx.run_pending(Instant::now());
    assert_eq!(logs(&host).last().unwrap(), "error:2");
    run(&mut *ctx, "log('closed:' + es.readyState); es.close();");
    assert_eq!(logs(&host).last().unwrap(), "closed:2");
    // A connection that already failed needs no close command.
    assert!(!fake.es_command());
}

/// Workers open their own sockets: the events wake the worker's loop.
#[test]
fn worker_websocket_and_event_source() {
    let fake = Arc::new(FakeSockets::default());
    let (host, mut ctx) = fixture(fake.clone());
    run(
        &mut *ctx,
        "const src = `const ws = new WebSocket('wss://example.test/chat'); ws.binaryType = 'arraybuffer';
           ws.onopen = () => { ws.send('hi'); postMessage('open'); };
           ws.onmessage = e => postMessage(typeof e.data === 'string' ? e.data : e.data.byteLength);
           ws.onclose = e => {
             const es = new EventSource('https://example.com/events');
             es.onmessage = m => { es.close(); postMessage([e.code, e.wasClean, m.data, m.lastEventId].join()); };
             postMessage('closed');
           };
           postMessage('ready');`;
         new Worker('data:text/javascript,' + encodeURIComponent(src)).onmessage = e => console.log(e.data);",
    );
    let mut wait = |line: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        while logs(&host).last().map(String::as_str) != Some(line) {
            assert!(Instant::now() < end, "no {line:?} in {:?}", logs(&host));
            ctx.run_pending(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait("ready");
    let request = fake.ws_requests().remove(0);
    assert_eq!(
        request.client.initiator.serialized(),
        "null",
        "a data: worker is opaque"
    );
    let wake = request.waker.expect("a worker wakes its own loop");
    fake.send_ws(WebSocketEvent::Open {
        protocol: String::new(),
        extensions: String::new(),
    });
    wake();
    wait("open");
    assert_eq!(
        fake.ws_command(),
        Some(WebSocketCommand::Text("hi".to_owned()))
    );
    fake.send_ws(WebSocketEvent::Binary(vec![1, 2, 3]));
    wake();
    wait("3");
    fake.send_ws(WebSocketEvent::Close {
        code: 1000,
        reason: String::new(),
        was_clean: true,
    });
    wake();
    wait("closed");
    let wake = fake.es_requests().remove(0).waker.expect("waker");
    fake.send_es(EventSourceEvent::Open);
    fake.send_es(EventSourceEvent::Message {
        event: "message".to_owned(),
        data: "sse".to_owned(),
        last_event_id: "7".to_owned(),
    });
    wake();
    wait("1000,true,sse,7");
    assert!(fake.es_command());
}
