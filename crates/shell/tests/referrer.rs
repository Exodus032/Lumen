//! What a document says about itself to the pages it leads to: the `Referer`
//! of navigations and `document.referrer`.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use lumen_common::fakes::{ChannelSink, MapFetcher, NoMedia};
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::net::{Initiator, Response, Tainting};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const FROM: &str = "https://a.test/dir/page?q=1";
/// Pages that report where they were led from.
const TARGETS: [&str; 2] = ["https://a.test/target", "https://b.test/target"];

struct Tab {
    tx: Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
    fetcher: Arc<MapFetcher>,
}

impl Tab {
    /// A tab at [`FROM`] with this body and `Referrer-Policy` header.
    fn open(body: &str, policy: &str) -> Tab {
        let page = Response {
            url: Url::parse(FROM).unwrap(),
            status: 200,
            headers: vec![
                ("Content-Type".to_owned(), "text/html".to_owned()),
                ("Referrer-Policy".to_owned(), policy.to_owned()),
            ],
            body: body.into(),
            tainting: Tainting::Basic,
        };
        let report = "<script>console.log('from ' + document.referrer);
            if (parent !== window) parent.postMessage('from ' + document.referrer, '*');</script>";
        let fetcher = TARGETS
            .iter()
            .fold(MapFetcher::new().with_response(FROM, page), |f, url| {
                f.with(url, "text/html", report)
            });
        let fetcher = Arc::new(fetcher);
        let services = EngineServices {
            fetcher: fetcher.clone(),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(NoMedia),
            canvas: Arc::new(lumen_paint::PaintCanvas::new()),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, rx) = std::sync::mpsc::channel();
        let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
            .spawn(TabId(1), Arc::new(ChannelSink(sink)));
        let tab = Tab { tx, rx, fetcher };
        tab.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        });
        tab.navigate(Url::parse(FROM).unwrap(), Initiator::Browser);
        tab
    }

    fn send(&self, command: EngineCommand) {
        self.tx.send(command).unwrap();
    }

    fn navigate(&self, url: Url, initiator: Initiator) {
        self.send(EngineCommand::Navigate {
            url,
            kind: LoadKind::Normal,
            post: None,
            initiator,
        });
    }

    /// What the page led to says: its `document.referrer`, which has to be
    /// what the request said.
    fn told(&self) -> String {
        let said = loop {
            let patience = Duration::from_secs(60);
            match self.rx.recv_timeout(patience).expect("a report").1 {
                // The shell sends the tab where its page wants to go.
                EngineEvent::OpenUrl { url, initiator, .. } => self.navigate(url, initiator),
                EngineEvent::Console(m) if m.text.starts_with("from ") => break m.text,
                EngineEvent::Console(m) => println!("{}", m.text),
                _ => {}
            }
        };
        let log = self.fetcher.request_log();
        let request = log.last().unwrap();
        let sent = request
            .referrer
            .as_ref()
            .and_then(|from| request.referrer_policy.referrer(from, &request.url));
        let said = said.trim_start_matches("from ").to_owned();
        assert_eq!(said, sent.unwrap_or_default());
        said
    }
}

fn told(body: &str, policy: &str) -> String {
    Tab::open(body, policy).told()
}

#[test]
fn navigations_by_script_and_links_say_where_they_come_from() {
    for (go, from) in [
        ("location.href = '/target'", FROM),
        (
            "location.replace('https://b.test/target')",
            "https://a.test/",
        ),
        (
            "link('https://b.test/target', {}).click()",
            "https://a.test/",
        ),
        ("link('/target', { rel: 'noreferrer' }).click()", ""),
        (
            "link('https://b.test/target', { rel: 'nofollow NoReferrer' }).click()",
            "",
        ),
        (
            "link('/target', { referrerpolicy: 'origin' }).click()",
            "https://a.test/",
        ),
        (
            "link('https://b.test/target', { referrerpolicy: 'unsafe-url' }).click()",
            FROM,
        ),
    ] {
        let page = format!(
            "<body><script>function link(href, attributes) {{
               const a = document.body.appendChild(document.createElement('a'));
               a.href = href; for (const [k, v] of Object.entries(attributes)) a.setAttribute(k, v);
               return a; }}
             addEventListener('load', () => setTimeout(() => {{ {go} }}, 0));</script>"
        );
        assert_eq!(told(&page, ""), from, "{go}");
    }
}

#[test]
fn the_document_decides_how_much_it_says() {
    let go = "<body><script>location.href = 'https://b.test/target'</script>";
    assert_eq!(told(go, "no-referrer"), "");
    assert_eq!(told(go, "unknown, unsafe-url"), FROM);
    assert_eq!(told(go, "same-origin"), "");
    let meta = format!("<meta name=referrer content=never>{go}");
    assert_eq!(told(&meta, "unsafe-url"), "");
}

#[test]
fn a_frame_knows_its_parent() {
    let page = |attributes: &str| {
        format!(
            "<body><script>onmessage = e => console.log(e.data)</script>
             <iframe src='https://b.test/target' {attributes}></iframe>"
        )
    };
    assert_eq!(told(&page(""), ""), "https://a.test/");
    assert_eq!(told(&page("referrerpolicy=no-referrer"), ""), "");
    assert_eq!(told(&page(""), "unsafe-url"), FROM);
}

/// Typed into the address bar: nobody led there.
#[test]
fn the_browser_itself_says_nothing() {
    let tab = Tab::open("<body>", "");
    tab.navigate(Url::parse(TARGETS[1]).unwrap(), Initiator::Browser);
    assert_eq!(tab.told(), "");
}
