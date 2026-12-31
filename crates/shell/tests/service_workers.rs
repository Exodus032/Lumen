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
