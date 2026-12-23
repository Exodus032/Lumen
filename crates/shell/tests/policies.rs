//! Content security policies and navigation targets in the whole pipeline
//! against a local server: `127.0.0.1` (`{A}`) and `localhost` (`{B}`) on one
//! port are two sites. Expected results are Chromium 159's
//! (`tests/csp/diff.py` compares many more pages).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::net::Initiator;
use lumen_common::{EngineServices, Size, Url};

const PATIENCE: Duration = Duration::from_secs(40);

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// Path → (extra header lines, MIME type, body). `/to?<url>` redirects.
type Site = HashMap<&'static str, (String, &'static str, String)>;

struct Server {
    origin: String,
    /// `METHOD a|b path body` of every request.
    log: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(site: &[(&'static str, &str, &'static str, &str)]) -> Server {
        // `localhost` resolves to `::1` first.
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = v4.local_addr().unwrap().port();
        let v6 = TcpListener::bind(("::1", port)).ok();
        let origin = format!("http://127.0.0.1:{port}");
        let fill = |text: &str| {
            text.replace("{A}", &origin)
                .replace("{B}", &format!("http://localhost:{port}"))
        };
        let site: Site = site
            .iter()
            .map(|&(path, policy, kind, body)| {
                let headers = if policy.is_empty() {
                    String::new()
                } else {
                    format!("Content-Security-Policy: {}\r\n", fill(policy))
                };
                (path, (headers, kind, fill(body)))
            })
            .collect();
        let (site, log) = (Arc::new(site), Arc::new(Mutex::new(Vec::new())));
        for listener in std::iter::once(v4).chain(v6) {
            let (site, log) = (Arc::clone(&site), Arc::clone(&log));
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (site, log) = (Arc::clone(&site), Arc::clone(&log));
                    std::thread::spawn(move || serve(stream, &site, &log));
                }
            });
        }
        Server { origin, log }
    }

    fn requests(&self, start: &str) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|r| r.starts_with(start))
            .cloned()
            .collect()
    }
}

fn serve(stream: TcpStream, site: &Site, log: &Mutex<Vec<String>>) -> Option<()> {
    let mut writer = stream.try_clone().ok()?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut words = line.split_whitespace();
        let (method, path) = (words.next()?.to_owned(), words.next()?.to_owned());
        let (mut host, mut length) = ('a', 0);
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).ok()?;
            let Some((name, value)) = header.trim_end().split_once(':') else {
                break;
            };
            match name.to_ascii_lowercase().as_str() {
                "host" if value.trim().starts_with("localhost") => host = 'b',
                "content-length" => length = value.trim().parse().ok()?,
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
        let body = String::from_utf8_lossy(&body);
        log.lock()
            .unwrap()
            .push(format!("{method} {host} {path} {body}"));
        let (file, query) = path.split_once('?').unwrap_or((&path, ""));
        let missing = (String::new(), "text/plain", String::new());
        let (status, location) = match file {
            "/to" => ("302 Found", format!("Location: {query}\r\n")),
            _ if site.contains_key(file) => ("200 OK", String::new()),
            _ => ("404 Not Found", String::new()),
        };
        let (headers, kind, body) = site.get(file).unwrap_or(&missing);
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\n{location}{headers}\r\n{body}",
            body.len()
        );
        writer.write_all(answer.as_bytes()).ok()?;
    }
}

/// A tab without a shell.
struct Tab {
    commands: Sender<EngineCommand>,
    events: Receiver<(TabId, EngineEvent)>,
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
            images: Arc::new(lumen_paint::ImageCodec::new()),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, events) = std::sync::mpsc::channel();
        let commands = lumen_page::PageSpawner::new(services)
            .spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(sink)));
        let tab = Tab { commands, events };
        let _ = tab.commands.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        });
        tab
    }

    fn go(&self, url: &str) {
        let _ = self.commands.send(EngineCommand::Navigate {
            url: Url::parse(url).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: Initiator::Browser,
        });
    }

    /// The rest of the first title that starts with `done `.
    fn done(&self) -> String {
        let deadline = Instant::now() + PATIENCE;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.events.recv_timeout(left) {
                Ok((_, EngineEvent::TitleChanged(title))) => {
                    if let Some(rest) = title.strip_prefix("done ") {
                        return rest.to_owned();
                    }
                }
                Ok((_, EngineEvent::OpenUrl { url, .. })) => return format!("navigated to {url}"),
                Ok((_, EngineEvent::Dialog(_))) => return "a dialog".to_owned(),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        panic!("the page did not finish");
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        let _ = self.commands.send(EngineCommand::Shutdown);
    }
}

/// Collects violations and other `say()`ings; `n` of them end the test.
fn head(n: usize) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><script nonce=h>
const said = [];
const say = s => {{ said.push(String(s)); if (said.length === {n}) document.title = 'done ' + said.sort().join(' | '); }};
document.addEventListener('securitypolicyviolation', e => say(e.effectiveDirective + ' ' + e.blockedURI.replace(location.origin, 'own').replace(/:\\d+/, '')));
addEventListener('message', e => {{ if (typeof e.data === 'string') say(e.data); }});
</script>"
    )
}

/// Load the page `html` with `policy`; `more`: the other files.
fn visit(
    policy: &str,
    html: &str,
    more: &[(&'static str, &str, &'static str, &str)],
) -> (Server, Tab, String) {
    let mut site = vec![("/page", policy, "text/html", html)];
    site.extend_from_slice(more);
    let server = Server::start(&site);
    let tab = Tab::open();
    tab.go(&format!("{}/page", server.origin));
    let said = tab.done();
    (server, tab, said)
}

const JS: &str = "text/javascript";
const HTML: &str = "text/html";

/// Every kind of fetch, also after a redirect, is refused before a request
/// leaves, tells the document, and reports to the policy's address.
#[test]
fn refused_fetches_never_leave() {
    let page = head(10)
        + "<link rel=stylesheet href='{B}/style.css'><body><script src='{B}/other.js'></script><script>say('inline ran')</script>
<img src='{B}/pic.svg' onerror='never()'><img src='/to?{B}/moved.svg'><iframe src='{B}/framed'></iframe>
<script nonce=h>
fetch('{B}/data').catch(e => say('fetch ' + e.message));
const w = new Worker('/w.js'); w.onerror = () => say('worker error');
</script>";
    let policy = "script-src 'nonce-h' 'unsafe-hashes'; script-src-attr 'unsafe-inline'; default-src 'self'; worker-src 'none'; report-uri /report";
    let (server, _tab, said) = visit(policy, &page, &[]);
    assert_eq!(
        said,
        "connect-src http://localhost/data | fetch Failed to fetch | frame-src http://localhost | img-src http://localhost/pic.svg | img-src own/to?http://localhost/moved.svg | script-src-elem http://localhost/other.js | script-src-elem inline | style-src-elem http://localhost/style.css | worker error | worker-src own/w.js"
    );
    let deadline = Instant::now() + PATIENCE;
    while server.requests("POST a /report").len() < 8 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let reports = server.requests("POST a /report");
    assert!(
        reports
            .iter()
            .any(|r| r.contains("\"effective-directive\":\"img-src\"")
                && r.contains("/to?")
                && r.contains("\"disposition\":\"enforce\"")),
        "the redirected image is reported by its first address: {reports:?}"
    );
    assert_eq!(server.requests("GET b "), Vec::<String>::new());
}

/// `form-action` applies on every hop, and a form may aim at a frame the
/// parser made just before.
#[test]
fn a_form_cannot_be_redirected_away() {
    let page = head(1)
        + "<body><iframe name=f></iframe><form id=a action=/to target=f method=post></form><script nonce=h>const f = document.getElementById('a'); f.action = '/to?{B}/sent'; f.submit()</script>";
    let (server, _tab, said) = visit("form-action 'self'", &page, &[]);
    assert_eq!(said, "form-action own/to?http://localhost/sent");
    assert_eq!(server.requests("POST a /to").len(), 1);
    assert_eq!(server.requests("GET b "), Vec::<String>::new());
}

/// Documents and workers without an address of their own have the policies
/// of whoever made them, Trusted Types included; others have their own.
#[test]
fn local_documents_and_workers_inherit() {
    let page = head(6)
        + "<body><script nonce=h>
const probe = who => `<script>parent.say('${who} inline')</` + `script><script nonce=h>try { document.body.innerHTML = 'x'; parent.postMessage('${who} set', '*') } catch (e) { parent.postMessage('${who} ' + e.name, '*') }</` + `script>`;
const p = trustedTypes.createPolicy('p', { createHTML: s => s, createScriptURL: s => s });
const frame = () => document.body.appendChild(document.createElement('iframe'));
frame().srcdoc = p.createHTML('<body>' + probe('srcdoc'));
frame().src = URL.createObjectURL(new Blob(['<body>' + probe('blob')], { type: 'text/html' }));
frame().src = 'data:text/html,' + encodeURIComponent('<body>' + probe('data'));
const start = (url, who) => { new Worker(p.createScriptURL(url)).onmessage = e => say(who + ' ' + e.data); };
const code = \"try { eval('1'); postMessage('evaluated') } catch (e) { postMessage(e.name) } try { trustedTypes.createPolicy('q', {}); postMessage('made') } catch (e) { postMessage(e.name) }\";
start(URL.createObjectURL(new Blob([code])), 'blob worker');
start('/worker.js', 'own worker');
</script>";
    let (_server, _tab, said) = visit(
        "script-src 'nonce-h' 'self' blob:; require-trusted-types-for 'script'; trusted-types p",
        &page,
        &[(
            "/worker.js",
            "",
            JS,
            "postMessage('evaluated ' + eval('1'))",
        )],
    );
    assert_eq!(
        said,
        "blob TypeError | blob worker EvalError | blob worker TypeError | data TypeError | own worker evaluated 1 | srcdoc TypeError"
    );
}

/// What the user types is not the page's doing.
#[test]
fn the_users_javascript_urls_run() {
    let page =
        head(1) + "<body><script nonce=h>location.href = \"javascript:say('page ran')\"</script>";
    let (_server, tab, said) = visit("script-src 'nonce-h'", &page, &[]);
    assert_eq!(said, "script-src-elem inline");
    tab.go("javascript:void(document.title = 'done typed')");
    assert_eq!(tab.done(), "typed");
}

/// The `sandbox` directive restricts the document like the attribute does.
#[test]
fn a_policy_sandboxes_its_document() {
    let page = head(1)
        + "<script nonce=h>alert(1); say(self.origin + ' ' + confirm('x') + ' ' + (window.open('/other') === null))</script>";
    let (_server, _tab, said) = visit("sandbox allow-scripts", &page, &[]);
    assert_eq!(said, "null false true");
}

/// Links, forms and `window.open` in a frame find the browsing context they
/// name; a frame of another site moves the top only after a click.
#[test]
fn targets_reach_their_browsing_context() {
    let go = |target: &str, how: &str| {
        format!(
            "<a id=a target={target} href=/landed>x</a><form id=f target={target} action=/landed></form><script>setTimeout(() => {{ {how} }})</script>"
        )
    };
    let link = "document.getElementById('a').click()";
    let landed = "<script>let n = 0; for (let w = window; w !== w.parent; w = w.parent) n++; top.postMessage(name + ' ' + n, '*')</script>";
    let files: Vec<(&'static str, String)> = vec![
        // `_parent` of a frame two levels down, by a link.
        ("/outer", "<iframe src=/inner></iframe>".to_owned()),
        ("/inner", go("_parent", link)),
        // The sibling `right`, by a form.
        (
            "/left",
            go("right", "document.getElementById('f').submit()"),
        ),
        // `_top` is refused.
        (
            "/up",
            go(
                "_top",
                &format!(
                    "{link}; const w = window.open('/landed', '_top'); try {{ top.location = '/landed' }} catch (e) {{ top.postMessage('up ' + (w === null) + ' ' + e.name, '*') }}"
                ),
            ),
        ),
    ];
    let mut site = vec![("/landed", "", HTML, landed)];
    site.extend(files.iter().map(|(p, body)| (*p, "", HTML, body.as_str())));
    let page = head(3)
        + "<body><iframe name=outer src='{B}/outer'></iframe><iframe name=right src='{B}/blank'></iframe><iframe name=left src='{B}/left'></iframe><iframe src='{B}/up'></iframe>";
    let (_server, _tab, said) = visit("", &page, &site);
    assert_eq!(said, "outer 1 | right 1 | up true SecurityError");
}

/// A sandboxed frame navigates only itself and what is in it, unless
/// `allow-top-navigation` lets it move the top.
#[test]
fn sandboxes_restrict_targets() {
    let up = "<a id=a target=_top href=/landed>x</a><script>document.getElementById('a').click(); parent.postMessage('clicked', '*')</script>";
    let page = head(1) + "<body><iframe sandbox='allow-scripts' src=/up></iframe>";
    let (_server, _tab, said) = visit("", &page, &[("/up", "", HTML, up)]);
    assert_eq!(said, "clicked");
    let page =
        head(1) + "<body><iframe sandbox='allow-scripts allow-top-navigation' src=/up></iframe>";
    let (server, _tab, said) = visit("", &page, &[("/up", "", HTML, up)]);
    assert_eq!(said, format!("navigated to {}/landed", server.origin));
}

/// `top.postMessage` goes to the top window, not to the parent, and its
/// answer comes back; a frame keeps the name it gave itself.
#[test]
fn the_top_window_is_not_the_parent() {
    let deep = "<script>onmessage = e => { top.postMessage('answered ' + (e.source === top) + ' ' + name, '*') }; name = 'deep'; if (location.search) top.postMessage('hello', '*'); else location.search = '?again';</script>";
    let middle = "<script>onmessage = () => top.postMessage('stolen', '*')</script><iframe src='{A}/deep'></iframe>";
    let page = head(2)
        + "<body><script nonce=h>addEventListener('message', e => { if (e.data === 'hello') e.source.postMessage('hi', '*') })</script><iframe src='{B}/middle'></iframe>";
    let (_server, _tab, said) = visit(
        "",
        &page,
        &[("/middle", "", HTML, middle), ("/deep", "", HTML, deep)],
    );
    assert_eq!(said, "answered true deep | hello");
}
