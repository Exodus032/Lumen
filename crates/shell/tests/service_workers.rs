//! Service workers answer for documents: of the tab, of frames, wherever the
//! page that wants them runs.

mod support;

use std::sync::Arc;

use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind};
use support::Page;

const WORKER: &str = "
oninstall = () => skipWaiting();
onactivate = e => e.waitUntil(registration.navigationPreload.enable().then(() => clients.claim()));
onfetch = e => {
  const { pathname } = new URL(e.request.url), html = { headers: { 'content-type': 'text/html' } };
  const from = `<script>parent !== self && parent.postMessage(document.title, '*')</script>`;
  if (pathname === '/made') {
    e.respondWith(new Response(`<title>made for ${e.request.destination}</title>${from}`, html));
  } else if (pathname === '/preloaded') {
    e.respondWith((async () => {
      const text = await (await e.preloadResponse).text();
      return new Response(`<title>preloaded ${text}</title>`, html);
    })());
  } else if (pathname === '/fetched') {
    e.respondWith(fetch(e.request));
  }
};";

fn go(page: &Page, url: &str) -> String {
    page.send(EngineCommand::Navigate {
        url: lumen_common::Url::parse(url).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    });
    page.until(|e| matches!(e, EngineEvent::LoadFinished));
    page.eval("document.title")
}

#[test]
fn documents_come_from_the_worker_of_their_site() {
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", "<title>start</title>")
        .with("https://a.test/sw.js", "text/javascript", WORKER)
        .with("https://a.test/fetched", "text/html", "<title>net</title>")
        .with("https://a.test/preloaded", "text/html", "text")
        .with("https://b.test/", "text/html", "<title>other</title>");
    let page = Page::visit(Arc::new(web), "https://a.test/");
    let active = page.run(
        "await navigator.serviceWorker.register('/sw.js');
         const { active } = await navigator.serviceWorker.ready;
         while (active.state !== 'activated') await new Promise(r => setTimeout(r, 10));
         return active.state;",
    );
    assert_eq!(active, "activated");
    assert_eq!(go(&page, "https://a.test/made"), "made for document");
    assert_eq!(go(&page, "https://a.test/fetched"), "net");
    assert_eq!(go(&page, "https://a.test/preloaded"), "preloaded text");
    // From a page of another site, and in a frame there.
    assert_eq!(go(&page, "https://b.test/"), "other");
    let framed = page.run(
        "const f = document.createElement('iframe'); f.src = 'https://a.test/made';
         const told = new Promise(r => { onmessage = e => r(e.origin + ' ' + e.data); });
         document.body.append(f); return await told;",
    );
    assert_eq!(framed, "https://a.test made for iframe");
    assert_eq!(go(&page, "https://a.test/made"), "made for document");
}

/// A picture of a secure page is asked for over `https`, and that is the
/// address its worker sees.
#[test]
fn workers_see_the_address_a_picture_comes_from() {
    const SEES: &str = "
oninstall = () => skipWaiting();
onactivate = e => e.waitUntil(clients.claim());
onfetch = e => {
  if (e.request.destination !== 'image') return;
  const width = e.request.url === 'https://pictures.test/p.svg' ? 20 : 10;
  e.respondWith(new Response(`<svg xmlns='http://www.w3.org/2000/svg' width='${width}' height='5'/>`, { headers: { 'content-type': 'image/svg+xml' } }));
};";
    for apart in [false, cfg!(windows)] {
        let web = MapFetcher::new()
            .with("https://a.test/", "text/html", "<title>start</title>")
            .with("https://a.test/sw.js", "text/javascript", SEES);
        let web = Arc::new(web);
        let page = match apart {
            #[cfg(windows)]
            true => Page::visit_apart(web, "https://a.test/"),
            _ => Page::visit(web, "https://a.test/"),
        };
        let width = page.run(
            "await navigator.serviceWorker.register('/sw.js');
             while (!navigator.serviceWorker.controller) await new Promise(r => setTimeout(r, 10));
             const i = new Image(); i.src = 'http://pictures.test/p.svg';
             await new Promise((r, j) => { i.onload = r; i.onerror = () => j('no picture'); });
             return i.naturalWidth;",
        );
        assert_eq!(width, "20", "{apart}");
    }
}
