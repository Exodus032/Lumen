//! WebSocket/EventSource natives, built when the `ws` chunk first loads
//! (`N.ws()`): open a connection through the shared fetcher, queue frames
//! into its thread, drop it — and nothing else. Events travel the other way
//! through the realm's [`SocketState`], delivered by its event loop
//! ([`next_call`]).

use std::rc::Rc;

use lumen_common::Url;
use lumen_common::net::{
    Destination, EventSourceEvent, EventSourceRequest, Request, WebSocketCommand, WebSocketEvent,
    WebSocketRequest,
};
use rquickjs::{ArrayBuffer, Ctx, Exception, Function, IntoJs, Object, Result, Value};

use crate::natives::js_bytes;
use crate::shared::{EsConn, NetRealm, SocketState, WsConn};

fn syntax(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_dom(ctx, "SyntaxError", message)
}

fn network(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_dom(ctx, "NetworkError", message)
}

/// The next event of any socket as a call of the `ws` chunk's hooks: name and
/// arguments. A closed socket leaves the table first.
pub(crate) fn next_call<'js>(
    ctx: &Ctx<'js>,
    sockets: &mut SocketState,
) -> Option<(&'static str, Result<Vec<Value<'js>>>)> {
    macro_rules! call {
        ($name:literal $(, $arg:expr)*) => {
            Some(($name, (|| Ok(vec![$($arg.into_js(ctx)?),*]))()))
        };
    }
    let ws = sockets
        .ws
        .iter()
        .find_map(|(&id, c)| Some((id, c.events.try_recv().ok()?)));
    if let Some((id, event)) = ws {
        return match event {
            WebSocketEvent::Open {
                protocol,
                extensions,
            } => call!("wsOpen", id, protocol, extensions),
            WebSocketEvent::Text(text) => call!("wsText", id, text),
            WebSocketEvent::Binary(bytes) => {
                call!("wsBinary", id, ArrayBuffer::new(ctx.clone(), bytes)?)
            }
            WebSocketEvent::Error(message) => call!("wsError", id, message),
            WebSocketEvent::Close {
                code,
                reason,
                was_clean,
            } => {
                sockets.ws.remove(&id);
                call!("wsClose", id, code, reason, was_clean)
            }
        };
    }
    let source = sockets
        .sources
        .iter()
        .find_map(|(&id, c)| Some((id, c.events.try_recv().ok()?)));
    let Some((id, event)) = source else {
        return sockets.rtc.next_call(ctx);
    };
    match event {
        EventSourceEvent::Open => call!("esOpen", id),
        EventSourceEvent::Message {
            event,
            data,
            last_event_id,
        } => call!("esMessage", id, event, data, last_event_id),
        EventSourceEvent::Error(message) => call!("esError", id, message),
        EventSourceEvent::Fatal(message) => {
            sockets.sources.remove(&id);
            call!("esFatal", id, message)
        }
    }
}

pub(crate) fn install<'js, R: NetRealm>(ctx: &Ctx<'js>, s: &Rc<R>) -> Result<Object<'js>> {
    let n = crate::natives::private_object(ctx)?;

    // `open(url, "p1,p2")` → connection id.
    // `upgrade-insecure-requests` for a socket URL.
    {
        let sh = s.clone();
        n.set(
            "upgraded",
            Function::new(ctx.clone(), move |href: String| -> String {
                let csp = sh.client().csp;
                let url = csp.and_then(|csp| csp.upgraded(&Url::parse(&href).ok()?));
                url.map_or(href, String::from)
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "open",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, url: String, protocols: String| -> Result<u32> {
                    let url = Url::parse(&url).map_err(|e| syntax(&ctx, &e.to_string()))?;
                    let protocols = if protocols.is_empty() {
                        Vec::new()
                    } else {
                        protocols.split(',').map(str::to_owned).collect()
                    };
                    let client = sh.client();
                    // (The policies' answer is an `error` event.)
                    let probe = Request::from_client(url, Destination::Other, &client);
                    if probe.check_policies().is_err() {
                        return Ok(0);
                    }
                    let request = WebSocketRequest {
                        url: probe.url,
                        protocols,
                        client,
                        waker: sh.waker(),
                    };
                    let conn = match sh.services().fetcher.websocket(request) {
                        Ok(conn) => conn,
                        // (Like one the policies refuse.)
                        Err(lumen_common::Error::Blocked(_)) => return Ok(0),
                        Err(e) => return Err(network(&ctx, &e.to_string())),
                    };
                    let mut sockets = sh.sockets().borrow_mut();
                    let id = sockets.next_id();
                    sockets.ws.insert(
                        id,
                        WsConn {
                            command: conn.command,
                            events: conn.events,
                        },
                    );
                    Ok(id)
                },
            )?,
        )?;
    }

    // `sendText(id, text)` / `sendBinary(id, bytes)` / `close(id, code, reason)`.
    {
        let sh = s.clone();
        n.set(
            "sendText",
            Function::new(ctx.clone(), move |id: u32, text: String| -> bool {
                sh.sockets()
                    .borrow()
                    .ws
                    .get(&id)
                    .is_some_and(|c| c.command.send(WebSocketCommand::Text(text)).is_ok())
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "sendBinary",
            Function::new(ctx.clone(), move |id: u32, data: Value<'_>| -> bool {
                let Some(bytes) = js_bytes(data) else {
                    return false;
                };
                sh.sockets()
                    .borrow()
                    .ws
                    .get(&id)
                    .is_some_and(|c| c.command.send(WebSocketCommand::Binary(bytes)).is_ok())
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "close",
            Function::new(ctx.clone(), move |id: u32, code: u16, reason: String| {
                if let Some(conn) = sh.sockets().borrow().ws.get(&id) {
                    let _ = conn.command.send(WebSocketCommand::Close { code, reason });
                }
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "forget",
            Function::new(ctx.clone(), move |id: u32| {
                sh.sockets().borrow_mut().ws.remove(&id);
            })?,
        )?;
    }

    // `sourceOpen(url, withCredentials)` → connection id.
    {
        let sh = s.clone();
        n.set(
            "sourceOpen",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, url: String, with_credentials: bool| -> Result<u32> {
                    let url = Url::parse(&url).map_err(|e| syntax(&ctx, &e.to_string()))?;
                    let request = EventSourceRequest {
                        url,
                        with_credentials,
                        client: sh.client(),
                        waker: sh.waker(),
                    };
                    let fetcher = sh.services().fetcher.clone();
                    let conn = fetcher
                        .event_source(request)
                        .map_err(|e| network(&ctx, &e.to_string()))?;
                    let mut sockets = sh.sockets().borrow_mut();
                    let id = sockets.next_id();
                    sockets.sources.insert(
                        id,
                        EsConn {
                            command: conn.command,
                            events: conn.events,
                        },
                    );
                    Ok(id)
                },
            )?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "sourceClose",
            Function::new(ctx.clone(), move |id: u32| {
                if let Some(conn) = sh.sockets().borrow_mut().sources.remove(&id) {
                    let _ = conn.command.send(());
                }
            })?,
        )?;
    }

    Ok(n)
}
