//! The same-origin policy of the whole pipeline (script, loader, engine and
//! the real fetcher) against a local server: `127.0.0.1` and `localhost` on
//! one port are two sites. Expected results are Chrome 159's.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// `METHOD host path cookie origin` of one request.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    /// `a` (127.0.0.1) or `b` (localhost).
    site: char,
    path: String,
    cookie: String,
    origin: String,
}

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    /// Answers: `/pages/<n>` the page `n`; `/to?<status>,<url>` a redirect
    /// (`/open-to`: one that allows CORS);
    /// everything else by its extension, with the headers named in the
    /// query (`acao=*`, `xfo=DENY`, `csp=…`).
    fn start(pages: Vec<String>) -> Server {
        // `localhost` resolves to `::1` first.
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = v4.local_addr().unwrap().port();
        let v6 = TcpListener::bind(("::1", port)).ok();
        let log = Arc::new(Mutex::new(Vec::new()));
        let pages: Arc<[String]> = pages
            .into_iter()
            .map(|page| {
                page.replace("{A}", &format!("http://127.0.0.1:{port}"))
                    .replace("{B}", &format!("http://localhost:{port}"))
            })
            .collect();
        for listener in std::iter::once(v4).chain(v6) {
            let (log, pages) = (Arc::clone(&log), Arc::clone(&pages));
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (log, pages) = (Arc::clone(&log), Arc::clone(&pages));
                    std::thread::spawn(move || serve(stream, &log, &pages));
                }
            });
        }
        Server { port, log }
    }

    fn page(&self, n: usize) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}/pages/{n}", self.port)).unwrap()
    }

    /// The requests for `path` (query ignored) at `site`.
    fn seen(&self, site: char, path: &str) -> Vec<Seen> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.site == site && s.path.split('?').next() == Some(path))
            .cloned()
            .collect()
    }
}

fn serve(stream: TcpStream, log: &Mutex<Vec<Seen>>, pages: &[String]) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut words = line.split_whitespace();
        let method = words.next().unwrap_or_default().to_owned();
        let path = words.next().unwrap_or_default().to_owned();
        let (mut cookie, mut origin, mut host) = (String::new(), String::new(), String::new());
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            let Some((name, value)) = header.trim_end().split_once(':') else {
                break;
            };
            let value = value.trim().to_owned();
            match name.to_ascii_lowercase().as_str() {
                "cookie" => cookie = value,
                "origin" => origin = value,
                "host" => host = value,
                "content-length" => length = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let site = if host.starts_with("localhost") {
            'b'
        } else {
            'a'
        };
        log.lock().unwrap().push(Seen {
            method,
            site,
            path: path.clone(),
            cookie,
            origin,
        });
        let (file, query) = path.split_once('?').unwrap_or((&path, ""));
        let mut status = "200 OK".to_owned();
        let mut headers = String::from("Cache-Control: no-store\r\n");
        let (kind, body): (&str, Vec<u8>) = if file == "/to" || file == "/open-to" {
            let (code, location) = query.split_once(',').unwrap();
            status = format!("{code} Moved");
            headers.push_str(&format!("Location: {location}\r\n"));
            if file == "/open-to" {
                headers.push_str("Access-Control-Allow-Origin: *\r\n");
            }
            ("text/plain", Vec::new())
        } else {
            for part in query.split('&') {
                match part.split_once('=') {
                    Some(("acao", v)) => {
                        headers.push_str(&format!("Access-Control-Allow-Origin: {v}\r\n"));
                    }
                    Some(("xfo", v)) => headers.push_str(&format!("X-Frame-Options: {v}\r\n")),
                    Some(("csp", v)) => headers.push_str(&format!(
                        "Content-Security-Policy: {}\r\n",
                        v.replace('+', " ")
                    )),
                    _ => {}
                }
            }
            if file == "/login" {
                for cookie in [
                    "none=1; SameSite=None; Secure",
                    "lax=1; SameSite=Lax",
                    "plain=1",
                ] {
                    headers.push_str(&format!("Set-Cookie: {cookie}; Path=/\r\n"));
                }
            }
            match file.rsplit_once('.').map_or(file, |(_, ext)| ext) {
                "js" if query == "plain=1" => ("text/javascript", b"var plain = 1".to_vec()),
                "js" if query.starts_with("fail=") => {
                    if file == "/late.js" {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    let code: &[u8] = match query[5..].split('&').next() {
                        Some("run") => b"SECRET",
                        Some("syntax") => b"a SECRET b",
                        Some("parse") => b"JSON.parse('SECRET')",
                        Some("throw") => b"throw 'SECRET'",
                        Some("reject") => b"Promise.reject(new Error('SECRET'))",
                        _ => b"setTimeout(() => SECRET, 1)",
                    };
                    ("text/javascript", code.to_vec())
                }
                "js" => ("text/javascript", b"export default 1".to_vec()),
                "es" => ("text/event-stream", b"data: secret\n\n".to_vec()),
                "svg" => ("image/svg+xml", SVG.to_vec()),
                "framed" => (
                    "text/html",
                    b"<script>parent.postMessage(location.search, '*')</script>".to_vec(),
                ),
                _ => match file.strip_prefix("/pages/") {
                    Some(n) => (
                        "text/html",
                        pages[n.parse::<usize>().unwrap()].clone().into(),
                    ),
                    None => ("text/plain", b"secret".to_vec()),
                },
            }
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{headers}\r\n",
            body.len()
        );
        if writer
            .write_all(&[head.as_bytes(), &body].concat())
            .is_err()
        {
            return;
        }
    }
}

const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'/>";

/// A tab without a shell: navigations the page asks for are started, as the
/// shell does.
struct Tab {
    commands: std::sync::mpsc::Sender<EngineCommand>,
    events: Receiver<(TabId, EngineEvent)>,
    /// URLs of the documents committed so far.
    committed: Vec<Url>,
    downloads: Vec<lumen_common::msg::DownloadRequest>,
}

impl Tab {
    fn open() -> Tab {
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
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, events) = std::sync::mpsc::channel();
        let commands = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
            .spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(sink)));
        let tab = Tab {
            commands,
            events,
            committed: Vec::new(),
            downloads: Vec::new(),
        };
        tab.commands
            .send(EngineCommand::Resize {
                viewport: Size::new(800.0, 600.0),
                scale: 1.0,
            })
            .unwrap();
        tab
    }

    /// Load `url` as the user and wait for a title starting with `done`;
    /// returns the rest of it.
    fn run(&mut self, url: Url) -> String {
        self.commands
            .send(EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post: None,
                initiator: lumen_common::net::Initiator::Browser,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(40);
        while Instant::now() < deadline {
            match self.events.recv_timeout(Duration::from_millis(200)) {
                Ok((_, EngineEvent::TitleChanged(title))) => {
                    if let Some(rest) = title.strip_prefix("done ") {
                        return rest.to_owned();
                    }
                }
                Ok((_, EngineEvent::NavigationCommitted { url })) => self.committed.push(url),
                Ok((_, EngineEvent::Download(request))) => self.downloads.push(request),
                Ok((
                    _,
                    EngineEvent::OpenUrl {
                        url,
                        post,
                        initiator,
                        ..
                    },
                )) => {
                    let _ = self.commands.send(EngineCommand::Navigate {
                        url,
                        kind: LoadKind::Normal,
                        post,
                        initiator,
                    });
                }
                _ => {}
            }
        }
        panic!("the page did not finish; committed: {:?}", self.committed);
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        let _ = self.commands.send(EngineCommand::Shutdown);
    }
}

/// Runs the named checks (`name: () => Promise`) in order and puts
/// `name=result` pairs into the title.
fn checks(list: &str) -> String {
    format!(
        r"<!doctype html><body><script>
const settle = make => new Promise(done => {{ make(done); setTimeout(() => done('timeout'), 5000); }});
const element = (tag, props) => settle(done => {{
  const e = document.createElement(tag);
  e.onload = () => done('load');
  e.onerror = () => done('error');
  for (const k in props) e.setAttribute(k, props[k]);
  document.body.appendChild(e);
}});
const list = {{ {list} }};
(async () => {{
  const out = [];
  for (const name in list) {{
    let r;
    try {{ r = await list[name](); }} catch (e) {{ r = e.name; }}
    out.push(name + '=' + r);
  }}
  document.title = 'done ' + out.join(' ');
}})();
</script>"
    )
}

/// A same-origin URL that redirects to another site gives script nothing
/// without that site's consent, and sends no cookies there.
#[test]
fn redirects_out_of_the_origin_need_cors() {
    let reads = |target: &str| {
        format!(
            "fetch: () => fetch('/to?302,{target}').then(async r => r.type + ':' + await r.text()),
             xhr: () => settle(done => {{
               const x = new XMLHttpRequest();
               x.open('GET', '/to?302,{target}');
               x.onload = () => done(x.responseText);
               x.onerror = () => done('error');
               x.send();
             }}),
             sync: () => {{
               const x = new XMLHttpRequest();
               x.open('GET', '/to?302,{target}', false);
               x.send();
               return x.responseText;
             }},"
        )
    };
    let page = checks(&format!(
        "{}
         events: () => settle(done => {{
           const s = new EventSource('/to?302,{{B}}/x.es');
           s.onmessage = e => {{ s.close(); done(e.data); }};
           s.onerror = () => {{ const state = s.readyState; s.close(); done('error' + state); }};
         }}),
         module: () => element('script', {{ type: 'module', src: '/to?302,{{B}}/m.js' }}),
         import: () => import('/to?302,{{B}}/n.js').then(() => 'ok', () => 'refused'),
         worker: () => settle(done => {{
           const code = `fetch('{{A}}/to?302,{{B}}/secret').then(r => r.text()).then(postMessage, e => postMessage(e.name))`;
           const w = new Worker(URL.createObjectURL(new Blob([code])));
           w.onmessage = e => done(e.data);
         }}),
         back: () => fetch('/to?302,{{B}}/to?302,{{A}}/secret').then(r => r.text()),",
        reads("{B}/secret")
    ));
    let open = checks(&format!(
        "{}
         events: () => settle(done => {{
           const s = new EventSource('/to?302,{{B}}/x.es?acao=*');
           s.onmessage = e => {{ s.close(); done(e.data); }};
           s.onerror = () => {{ s.close(); done('error'); }};
         }}),
         module: () => element('script', {{ type: 'module', src: '/to?302,{{B}}/m.js?acao=*' }}),
         same: () => fetch('/to?302,/secret').then(async r => r.type + ':' + await r.text()),
         home: () => fetch('{{B}}/open-to?302,{{A}}/home?acao=null').then(async r => r.type + ':' + await r.text()),
         opaque: () => fetch('/to?302,{{B}}/secret', {{ mode: 'no-cors' }}).then(async r => r.type + ':' + await r.text()),",
        reads("{B}/secret?acao=*")
    ));
    let login = "<script>location = '{B}/pages/1'</script>".to_owned();
    let login_b = "<img src=/login onerror=\"document.title = 'done logged in'\">".to_owned();
    let server = Server::start(vec![login, login_b, page, open]);
    let mut tab = Tab::open();
    tab.run(server.page(0));
    assert_eq!(
        tab.run(server.page(2)),
        "fetch=TypeError xhr=error sync=NetworkError events=error2 module=error import=refused \
         worker=TypeError back=TypeError"
    );
    assert_eq!(
        tab.run(server.page(3)),
        "fetch=cors:secret xhr=secret sync=secret events=secret module=load same=basic:secret home=cors:secret \
         opaque=opaque:"
    );
    let there: Vec<Seen> = ["/secret", "/x.es", "/m.js", "/n.js"]
        .iter()
        .flat_map(|path| server.seen('b', path))
        .collect();
    assert!(there.len() >= 11, "{there:?}");
    for seen in &there {
        assert_eq!(seen.cookie, "", "{seen:?}");
    }
    // The page's origin is sent, but not on behalf of a third site.
    let own = format!("http://127.0.0.1:{}", server.port);
    assert!(there[..3].iter().all(|s| s.origin == own), "{there:?}");
    assert_eq!(server.seen('a', "/home")[0].origin, "null");
    // Simple requests cost no preflight.
    let log = server.log.lock().unwrap();
    assert!(log.iter().all(|s| s.method == "GET"), "{log:?}");
}

/// `@font-face` files are CORS requests on every hop.
#[test]
fn fonts_need_cors_after_a_redirect() {
    let page = "<!doctype html><style>
@font-face { font-family: W; src: url('/to?302,{B}/closed.woff') }
@font-face { font-family: O; src: url('{B}/open.woff?acao=*') }
</style><p style='font-family: W'>closed</p><p style='font-family: O'>open</p>
<script>setTimeout(() => { document.title = 'done -' }, 1500)</script>"
        .to_owned();
    let login = "<img src=/login onerror=\"location = '/pages/0'\">".to_owned();
    let server = Server::start(vec![page, login]);
    let mut tab = Tab::open();
    let b = Url::parse(&format!("http://localhost:{}/pages/1", server.port)).unwrap();
    tab.run(b);
    // Same origin there: cookies and all.
    assert_eq!(
        server.seen('b', "/closed.woff")[0].cookie,
        "none=1; lax=1; plain=1"
    );
    tab.run(server.page(0));
    let own = format!("http://127.0.0.1:{}", server.port);
    for path in ["/closed.woff", "/open.woff"] {
        let seen = server.seen('b', path).pop().unwrap();
        assert_eq!((seen.cookie.as_str(), &seen.origin), ("", &own), "{path}");
    }
}

/// Cookies by `SameSite`: cross-site images and frames get only `None`,
/// links also `Lax`, form posts new cookies without the attribute.
#[test]
fn cross_site_requests_carry_cookies_by_same_site() {
    let post = "<form method=post action='{B}/pages/3'><input name=x></form>
<script>document.forms[0].submit()</script>";
    let pages = vec![
        "<script>location = '{B}/pages/1'</script>".to_owned(),
        "<img src=/login onerror=\"location = '{A}/pages/2'\">".to_owned(),
        checks(
            "image: () => element('img', { src: '{B}/i.svg' }),
                frame: () => element('iframe', { src: '{B}/x.framed' }),
                next: () => { location = '{A}/pages/4'; return settle(() => {}); }",
        ),
        "<script>document.title = 'done posted'</script>".to_owned(),
        format!("<body>{post}"),
    ];
    let server = Server::start(pages);
    let mut tab = Tab::open();
    assert_eq!(tab.run(server.page(0)), "posted");
    let cookies = |path: &str| -> Vec<String> {
        server
            .seen('b', path)
            .into_iter()
            .map(|s| s.cookie)
            .collect()
    };
    assert_eq!(cookies("/pages/1"), [""]);
    assert_eq!(cookies("/i.svg"), ["none=1"]);
    assert_eq!(cookies("/x.framed"), ["none=1"]);
    assert_eq!(cookies("/pages/3"), ["none=1; plain=1"]);
    assert_eq!(server.seen('b', "/pages/3")[0].method, "POST");
}

/// Web pages reach no local file, by any element, navigation or redirect;
/// a local page may use the files next to it.
#[test]
fn local_files_are_for_local_pages() {
    let dir = std::env::temp_dir().join(format!("lumen-origin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("i.svg"), SVG).unwrap();
    std::fs::write(dir.join("s.js"), "window.local = 1").unwrap();
    std::fs::write(
        dir.join("f.html"),
        "<script>parent.postMessage('ran', '*')</script>",
    )
    .unwrap();
    let base = Url::from_directory_path(&dir).unwrap();
    let list = |base: &str| {
        checks(&format!(
            "image: () => element('img', {{ src: '{base}i.svg' }}),
             script: () => element('script', {{ src: '{base}s.js' }}),
             fetch: () => fetch('{base}s.js').then(() => 'ok'),
             frame: () => settle(done => {{
               onmessage = e => done(e.data);
               const f = document.createElement('iframe');
               f.src = '{base}f.html';
               document.body.appendChild(f);
               setTimeout(() => done('nothing'), 1500);
             }}),"
        ))
    };
    std::fs::write(dir.join("page.html"), list("")).unwrap();
    let navigate = format!(
        "<script>
location = '{base}f.html';
setTimeout(() => {{ document.title = 'done stayed' }}, 700);
</script>"
    );
    let redirect = "<body><script>
const i = new Image();
i.onload = () => { document.title = 'done load' };
i.onerror = () => { document.title = 'done error' };
i.src = '/to?302,{F}i.svg';
</script>"
        .replace("{F}", base.as_str());
    let server = Server::start(vec![list(base.as_str()), navigate, redirect]);
    let mut tab = Tab::open();
    assert_eq!(
        tab.run(server.page(0)),
        "image=error script=error fetch=TypeError frame=nothing"
    );
    assert_eq!(tab.run(server.page(1)), "stayed");
    assert_eq!(tab.run(server.page(2)), "error");
    assert!(
        tab.committed.iter().all(|url| url.scheme() == "http"),
        "{:?}",
        tab.committed
    );
    assert_eq!(
        tab.run(base.join("page.html").unwrap()),
        "image=load script=load fetch=TypeError frame=ran"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `X-Frame-Options` and `frame-ancestors` keep a document out of a frame
/// before any of it runs; the frame's `load` event tells the page nothing.
#[test]
fn refused_frames_do_not_run() {
    let page = "<!doctype html><body><script>
const got = [];
let loads = 0;
onmessage = e => got.push(e.data.slice(1));
const frames = [
  '{B}/x.framed?plain',
  '{B}/x.framed?xfo=DENY',
  '{B}/x.framed?xfo=SAMEORIGIN',
  '{A}/x.framed?xfo=SAMEORIGIN',
  \"{B}/x.framed?csp=frame-ancestors+'self'\",
  '{B}/x.framed?csp=frame-ancestors+{A}&xfo=DENY',
];
for (const src of frames) {
  const f = document.createElement('iframe');
  f.onload = () => loads++;
  f.src = src;
  document.body.appendChild(f);
}
const t = setInterval(() => {
  if (loads < frames.length) return;
  clearInterval(t);
  setTimeout(() => { document.title = 'done ' + loads + ' ' + got.sort().join(' ') }, 500);
}, 50);
</script>"
        .to_owned();
    let server = Server::start(vec![page]);
    let own = format!("http://127.0.0.1:{}", server.port);
    assert_eq!(
        Tab::open().run(server.page(0)),
        format!("6 csp=frame-ancestors+{own}&xfo=DENY plain xfo=SAMEORIGIN")
    );
}

/// Workers of every kind request as the page that started them (`data:`
/// ones as an opaque origin), and their own scripts stay in its origin.
#[test]
fn workers_request_as_their_page() {
    let page = checks(
        "redirected: () => settle(done => {
           const w = new Worker('/to?302,{B}/x.js');
           w.onerror = () => done('refused');
           setTimeout(() => done('ran'), 1500);
         }),
         shared: () => settle(done => {
           const w = new SharedWorker('/to?302,{B}/y.js');
           w.onerror = () => done('refused');
           setTimeout(() => done('ran'), 1500);
         }),
         foreign: () => { new Worker('{B}/x.js'); return 'started'; },
         blob: () => settle(done => {
           const w = new Worker(URL.createObjectURL(new Blob([
             `importScripts('{B}/import.js?plain=1');
              fetch('{B}/blob.txt?acao=*').then(r => r.text()).then(postMessage, e => postMessage(e.name))`,
           ])));
           w.onmessage = e => done(e.data);
           w.onerror = e => done('error ' + e.message);
         }),
         nested: () => settle(done => {
           const inner = `fetch('{A}/to?302,{B}/nested.txt').then(r => r.text()).then(postMessage, e => postMessage(e.name))`;
           const w = new Worker(URL.createObjectURL(new Blob([
             `const w = new Worker(URL.createObjectURL(new Blob([${JSON.stringify(inner)}])));
              w.onmessage = e => postMessage(e.data)`,
           ])));
           w.onmessage = e => done(e.data);
         }),
         module: () => settle(done => {
           const w = new Worker(URL.createObjectURL(new Blob(
             [`import('{B}/module.js').then(() => postMessage('ok'), () => postMessage('refused'))`],
             { type: 'text/javascript' })), { type: 'module' });
           w.onmessage = e => done(e.data);
         }),
         data: () => settle(done => {
           const w = new Worker('data:text/javascript,' + encodeURIComponent(
             `fetch('{A}/data.txt').then(r => r.text()).then(postMessage, e => postMessage(e.name))`));
           w.onmessage = e => done(e.data);
         }),",
    );
    let login = "<script>location = '{B}/pages/1'</script>".to_owned();
    let login_b = "<img src=/login onerror=\"document.title = 'done logged in'\">".to_owned();
    let server = Server::start(vec![login, login_b, page]);
    let mut tab = Tab::open();
    tab.run(server.page(0));
    assert_eq!(
        tab.run(server.page(2)),
        "redirected=refused shared=refused foreign=SecurityError blob=secret nested=TypeError \
         module=refused data=TypeError"
    );
    let own = format!("http://127.0.0.1:{}", server.port);
    for (site, path, cookie, origin) in [
        ('b', "/import.js", "none=1", ""),
        ('b', "/blob.txt", "", own.as_str()),
        ('b', "/nested.txt", "", own.as_str()),
        ('b', "/module.js", "", own.as_str()),
        ('a', "/data.txt", "", "null"),
    ] {
        let seen = server.seen(site, path);
        assert_eq!(seen.len(), 1, "{path}: {seen:?}");
        assert_eq!(
            (seen[0].cookie.as_str(), seen[0].origin.as_str()),
            (cookie, origin),
            "{path}"
        );
    }
    assert!(server.seen('b', "/x.js").is_empty() && server.seen('b', "/y.js").is_empty());
}

/// `fetch()`'s `redirect` option: `manual` stops at the redirect without
/// showing where it leads, `error` fails; the target is not requested.
#[test]
fn fetch_stops_at_redirects_on_request() {
    let page = checks(
        "own: () => fetch('/to?302,{A}/m1.txt', { redirect: 'manual' }).then(async r =>
           [r.type, r.status, r.ok, r.redirected, [...r.headers].length, r.body,
            r.url.includes('/to?'), (await r.text()).length].join()),
         again: () => fetch('/to?302,{A}/m2.txt', { redirect: 'manual' })
           .then(() => fetch('/to?302,{A}/m2.txt')).then(r => r.type + r.redirected),
         other: () => fetch('{B}/to?302,{A}/m3.txt', { redirect: 'manual' })
           .then(r => r.type, e => e.name),
         error: () => fetch('/to?302,{A}/m4.txt', { redirect: 'error' })
           .then(r => r.type, e => e.name),
         none: () => fetch('/m5.txt', { redirect: 'error' }).then(r => r.type),",
    );
    let server = Server::start(vec![page]);
    let mut tab = Tab::open();
    assert_eq!(
        tab.run(server.page(0)),
        "own=opaqueredirect,0,false,false,0,,true,0 again=basictrue other=TypeError \
         error=TypeError none=basic"
    );
    for path in ["/m1.txt", "/m3.txt", "/m4.txt"] {
        assert!(server.seen('a', path).is_empty(), "{path}");
    }
}

/// What goes wrong in a script that was not shared by CORS tells the page
/// nothing, wherever a redirect took the request and whatever the page did
/// to the built-ins; its own scripts' errors do.
#[test]
fn errors_of_other_origins_scripts_are_muted() {
    let page = checks(
        "tamper: () => {
           globalThis.hooked = [];
           Error.prepareStackTrace = (e, frames) => { hooked.push(String(e)); return ''; };
           Error.stackTraceLimit = 0;
           const exec = RegExp.prototype.exec;
           RegExp.prototype.exec = function (s) { return String(s).includes('e.js') ? null : exec.call(this, s); };
           Set.prototype.has = () => false;
         },
         all: async () => {
           const run = (src, late) => settle(done => {
             const log = [];
             onerror = (m, f, l, c, e) => { log.push(m === 'Script error.' && !f && !l && e === null ? 'muted' : m); return true; };
             onunhandledrejection = e => { log.push(String(e.reason)); e.preventDefault(); };
             const s = document.createElement('script');
             s.src = src;
             s.onload = s.onerror = () => setTimeout(() => done(log.join('+') || 'silent'), 60);
             document.body.append(s);
             if (late) setTimeout(() => { s.crossOrigin = 'anonymous'; }, 50);
           });
           const out = [];
           for (const fail of ['run', 'syntax', 'parse', 'throw', 'later', 'reject'])
             for (const src of ['{B}/e.js?fail=' + fail, '/to?302,{B}/e.js?fail=' + fail, '{B}/to?302,{A}/e.js?fail=' + fail])
               out.push(await run(src));
           out.push(await run('{B}/late.js?fail=run', true));
           out.push('hooked:' + hooked.filter(e => e.includes('SECRET')).join('|'));
           return out.join();
         },
         own: () => settle(done => {
           onerror = m => { done(m); return true; };
           const s = document.createElement('script');
           s.src = '/own.js?fail=run';
           document.body.append(s);
         }),
         worker: () => settle(done => {
           const w = new Worker(URL.createObjectURL(new Blob([
             `Set.prototype.has = () => false;
              const out = [];
              for (const src of ['{B}/w.js?fail=run', '{A}/to?302,{B}/w.js?fail=run', '{A}/w.js?fail=run'])
                try { importScripts(src); } catch (e) { out.push(e.name); }
              onerror = m => { out.push(m); postMessage(out.join()); return true; };
              importScripts('{A}/to?302,{B}/w.js?fail=later')`])));
           w.onmessage = e => done(e.data);
           w.onerror = e => done('worker ' + e.message);
         }),
         names: () => Promise.all([import('/to?302,{B}/names.js?token'), fetch('/to?302,{B}/names.txt?token')]
           .map(p => p.then(() => 'ok', e => /CORS|redirected/.test(e)))),",
    );
    let server = Server::start(vec![page]);
    let muted = |n: usize| vec!["muted"; n].join(",");
    assert_eq!(
        Tab::open().run(server.page(0)),
        format!(
            "tamper=undefined all={},silent,silent,silent,muted,hooked: \
             own=Uncaught ReferenceError: SECRET is not defined \
             worker=NetworkError,NetworkError,ReferenceError,Script error. names=false,false",
            muted(15)
        )
    );
}

/// Downloads a page starts with script are its own requests, marked as
/// made without the user; a sandboxed frame needs `allow-downloads`.
#[test]
fn downloads_belong_to_the_page() {
    let page = "<body><script>
        const save = \"const a = document.createElement('a'); a.href = 'data:,x'; a.download = NAME; a.click()\";
        for (const [name, sandbox] of [['blocked', 'allow-scripts'], ['allowed', 'allow-scripts allow-downloads']]) {
          const f = document.createElement('iframe');
          f.sandbox = sandbox;
          f.srcdoc = `<script>${save.replace('NAME', `'${name}'`)}<\\/script>`;
          document.body.append(f);
        }
        onload = () => {
          const a = document.createElement('a');
          a.href = '/to?302,{B}/action';
          a.download = 'own';
          a.click();
          a.href = '{B}/other';
          setTimeout(() => { document.title = 'done ok'; }, 300);
        };
        </script>"
        .to_owned();
    let server = Server::start(vec![page]);
    let mut tab = Tab::open();
    assert_eq!(tab.run(server.page(0)), "ok");
    let mut downloads = std::mem::take(&mut tab.downloads);
    downloads.sort_by(|a, b| a.filename.cmp(&b.filename));
    let names: Vec<&str> = downloads.iter().map(|d| d.filename.as_str()).collect();
    assert_eq!(names, ["allowed", "own"]);
    assert!(downloads.iter().all(|d| !d.gesture));
    let own = downloads[1].client.as_ref().unwrap();
    assert_eq!(
        own.initiator,
        lumen_common::net::Initiator::of(&server.page(0))
    );
    assert!(matches!(
        &downloads[0].client.as_ref().unwrap().initiator,
        lumen_common::net::Initiator::Origin(origin) if !origin.is_tuple()
    ));
}
