//! Which images script may read back from a canvas, through the real
//! pipeline: the document on one local origin, images on it and another.
//! The expected results are Chromium's for the same page.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const JPEG: &[u8] = include_bytes!("../../paint/tests/fixtures/red_8x8.jpg");

/// `A` is the page's origin, `B` the other one. `read` draws a loaded image
/// and reads the canvas back.
const PRELUDE: &str = r#"
const A = location.origin, B = 'http://127.0.0.1:' + location.search.slice(1);
const load = (url, cors, attach) => new Promise((done, fail) => {
  const i = new Image();
  if (cors !== undefined) i.crossOrigin = cors;
  i.onload = () => done(i);
  i.onerror = () => fail(Object.assign(new Error(), { name: 'error event' }));
  i.src = url;
  if (attach) document.body.append(i);
});
const read = i => {
  const c = document.createElement('canvas');
  c.width = c.height = 8;
  const x = c.getContext('2d');
  x.drawImage(i, 0, 0);
  return x.getImageData(1, 1, 1, 1).data[0] > 200 ? 'red' : 'blank';
};
const to = url => '/r?to=' + encodeURIComponent(url);
// What a frame reads from this origin's image, reported as an error's name.
const framed = sandbox => load(A + "/i?f", undefined, true).then(() => new Promise((_, fail) => {
  onmessage = e => fail({ name: e.data });
  const f = document.createElement("iframe");
  if (sandbox) f.sandbox = "allow-scripts";
  f.srcdoc = `<body><script>const load = ${load}, read = ${read};
    load("${A}/i?f", undefined, true).then(read).catch(e => e.name).then(r => parent.postMessage(r, "*"));<\/script>`;
  document.body.append(f);
}));
"#;

/// `[case, how, expected]`; `how` returns the image to read.
const CASES: &[(&str, &str, &str)] = &[
    ("same origin", "load('/i')", "red"),
    ("same origin, attached", "load('/i?1', null, true)", "red"),
    (
        "data:",
        "fetch('/b64').then(r => r.text()).then(t => load('data:image/jpeg;base64,' + t))",
        "red",
    ),
    (
        "blob:",
        "fetch('/i').then(r => r.blob()).then(b => load(URL.createObjectURL(b)))",
        "red",
    ),
    ("cross-origin", "load(B + '/i')", "SecurityError"),
    (
        "cross-origin, attached",
        "load(B + '/i?2', null, true)",
        "SecurityError",
    ),
    (
        "allowed but not asked",
        "load(B + '/i?cors=*')",
        "SecurityError",
    ),
    (
        "anonymous, allowed",
        "load(B + '/i?cors=*', 'anonymous')",
        "red",
    ),
    (
        "anonymous, attached",
        "load(B + '/i?cors=*&3', '', true)",
        "red",
    ),
    (
        "anonymous, own origin allowed",
        "load(B + '/i?cors=origin', 'x')",
        "red",
    ),
    (
        "anonymous, not allowed",
        "load(B + '/i?4', 'anonymous')",
        "error event",
    ),
    (
        "anonymous, another origin allowed",
        "load(B + '/i?cors=http://x.test', 'anonymous')",
        "error event",
    ),
    (
        "credentials, *",
        "load(B + '/i?cors=*&5', 'use-credentials')",
        "error event",
    ),
    (
        "credentials, allowed",
        "load(B + '/i?cors=creds', 'use-credentials')",
        "red",
    ),
    (
        "same URL without CORS first",
        "load(B + '/i?cors=*&6', null, true).then(() => load(B + '/i?cors=*&6', 'anonymous', true))",
        "red",
    ),
    (
        "same URL with CORS first",
        "load(B + '/i?cors=*&7', 'anonymous', true).then(() => load(B + '/i?cors=*&7', null, true))",
        "SecurityError",
    ),
    (
        "refused although shown elsewhere",
        "load(B + '/i?8', null, true).then(() => load(B + '/i?8', 'anonymous', true))",
        "error event",
    ),
    (
        "crossorigin set later",
        "load(B + '/i?cors=*&9', null, true).then(i => new Promise(r => { i.onload = () => r(i); i.crossOrigin = 'anonymous'; }))",
        "red",
    ),
    (
        "redirect to the other origin",
        "load(to(B + '/i'))",
        "SecurityError",
    ),
    (
        "redirect back home",
        "load(B + to(A + '/i'))",
        "SecurityError",
    ),
    (
        "redirect away and back",
        "load(to(B + to(A + '/i')))",
        "SecurityError",
    ),
    ("SVG", "load('/s')", "red"),
    ("SVG, cross-origin", "load(B + '/s')", "SecurityError"),
    ("SVG with foreignObject", "load('/f')", "SecurityError"),
    (
        "ImageBitmap",
        "load(B + '/i').then(i => createImageBitmap(i))",
        "SecurityError",
    ),
    (
        "ImageBitmap, resized",
        "load(B + '/i').then(i => createImageBitmap(i, { resizeWidth: 4, resizeHeight: 4 }))",
        "SecurityError",
    ),
    (
        "ImageBitmap, clean",
        "load('/i').then(i => createImageBitmap(i))",
        "red",
    ),
    ("in a frame of the same origin", "framed(false)", "red"),
    ("in a sandboxed frame", "framed(true)", "SecurityError"),
];

fn respond(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let target = line.split(' ').nth(1).unwrap_or("/").to_owned();
    let mut origin = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("origin")
        {
            origin = value.trim().to_owned();
        }
    }
    let url = Url::parse(&format!("http://x{target}")).unwrap();
    let query = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    let mut status = "200 OK";
    let mut headers = String::new();
    match query("cors").as_deref() {
        Some("origin") => headers += &format!("Access-Control-Allow-Origin: {origin}\r\n"),
        Some("creds") => {
            headers += &format!(
                "Access-Control-Allow-Origin: {origin}\r\nAccess-Control-Allow-Credentials: true\r\n"
            );
        }
        Some(value) => headers += &format!("Access-Control-Allow-Origin: {value}\r\n"),
        None => {}
    }
    let rect = "<rect width='8' height='8' fill='red'/></svg>";
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'>";
    let (kind, body) = match url.path() {
        "/r" => {
            status = "302 Found";
            headers += &format!("Location: {}\r\n", query("to").unwrap_or_default());
            ("text/plain", Vec::new())
        }
        "/i" => ("image/jpeg", JPEG.to_vec()),
        "/s" => ("image/svg+xml", format!("{svg}{rect}").into_bytes()),
        "/f" => (
            "image/svg+xml",
            format!("{svg}<foreignObject width='8' height='8'/>{rect}").into_bytes(),
        ),
        "/b64" => ("text/plain", base64(JPEG).into_bytes()),
        _ => ("text/html", page().into_bytes()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: max-age=600\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .chain(&[0, 0])
            .take(3)
            .fold(0u32, |n, &b| n << 8 | u32::from(b));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

fn page() -> String {
    let mut cases = String::new();
    for (name, how, _) in CASES {
        cases += &format!("[{name:?}, () => {how}],\n");
    }
    format!(
        "<!doctype html><body><script>{PRELUDE}\
         (async () => {{ const out = [];\
         for (const [name, how] of [{cases}]) {{\
           let r;\
           try {{ r = read(await Promise.race([how(), new Promise((_, no) => setTimeout(() => no({{ name: 'timeout' }}), 5000))])); }} catch (e) {{ r = e.name; }}\
           out.push(name + ' -> ' + r);\
         }}\
         document.title = 'done ' + out.join('\\u2028'); }})();</script>"
    )
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || respond(stream));
        }
    });
    port
}

#[test]
fn only_readable_images_leave_a_canvas_readable() {
    let (home, other) = (serve(), serve());
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_paint::PaintCanvas::new()),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (sink, events) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
        .spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(sink)));
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("http://127.0.0.1:{home}/?{other}")).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut title = None;
    while title.is_none() && Instant::now() < deadline {
        if let Ok((_, EngineEvent::TitleChanged(t))) =
            events.recv_timeout(Duration::from_millis(200))
        {
            title = t.strip_prefix("done ").map(str::to_owned);
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    let title = title.expect("the page finished");
    let expected: Vec<String> = CASES
        .iter()
        .map(|(name, _, result)| format!("{name} -> {result}"))
        .collect();
    assert_eq!(title.split('\u{2028}').collect::<Vec<_>>(), expected);
}
