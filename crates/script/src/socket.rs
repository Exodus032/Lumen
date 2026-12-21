//! WebSocket/EventSource natives, built when the `ws` chunk first loads
//! (`N.ws()`): open a connection through the shared fetcher, queue frames
//! into its thread, drop it — and nothing else. Events travel the other way
//! through [`Shared::sockets`](crate::shared::Shared), delivered to the page
//! by the event loop (`context.rs`).

use std::rc::Rc;

use lumen_common::Url;
use lumen_common::net::{EventSourceRequest, WebSocketCommand, WebSocketRequest};
use rquickjs::{Ctx, Exception, Function, Object, Result, Value};

use crate::natives::js_bytes;
use crate::shared::{EsConn, Shared, WsConn};

fn syntax(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_dom(ctx, "SyntaxError", message)
}

fn network(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_dom(ctx, "NetworkError", message)
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let n = Object::new(ctx.clone())?;

    // `open(url, "p1,p2", origin, documentURL)` → connection id.
    {
        let sh = s.clone();
        n.set(
            "open",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      url: String,
                      protocols: String,
                      origin: String,
                      top_level: Option<String>|
                      -> Result<u32> {
                    let url = Url::parse(&url).map_err(|e| syntax(&ctx, &e.to_string()))?;
                    let protocols = if protocols.is_empty() {
                        Vec::new()
                    } else {
                        protocols.split(',').map(str::to_owned).collect()
                    };
                    let top_level = top_level.and_then(|u| Url::parse(&u).ok());
                    let request = WebSocketRequest {
                        url,
                        protocols,
                        origin,
                        top_level,
                        waker: sh.waker.borrow().clone(),
                    };
                    let conn = sh
                        .services
                        .fetcher
                        .websocket(request)
                        .map_err(|e| network(&ctx, &e.to_string()))?;
                    let mut sockets = sh.sockets.borrow_mut();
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
                sh.sockets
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
                sh.sockets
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
                if let Some(conn) = sh.sockets.borrow().ws.get(&id) {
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
                sh.sockets.borrow_mut().ws.remove(&id);
            })?,
        )?;
    }

    // `sourceOpen(url, withCredentials, documentURL)` → connection id.
    {
        let sh = s.clone();
        n.set(
            "sourceOpen",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      url: String,
                      with_credentials: bool,
                      document: Option<String>|
                      -> Result<u32> {
                    let url = Url::parse(&url).map_err(|e| syntax(&ctx, &e.to_string()))?;
                    let request = EventSourceRequest {
                        url,
                        with_credentials,
                        document: document.and_then(|u| Url::parse(&u).ok()),
                        waker: sh.waker.borrow().clone(),
                    };
                    let fetcher = sh.services.fetcher.clone();
                    let conn = fetcher
                        .event_source(request)
                        .map_err(|e| network(&ctx, &e.to_string()))?;
                    let mut sockets = sh.sockets.borrow_mut();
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
                if let Some(conn) = sh.sockets.borrow_mut().sources.remove(&id) {
                    let _ = conn.command.send(());
                }
            })?,
        )?;
    }

    Ok(n)
}
