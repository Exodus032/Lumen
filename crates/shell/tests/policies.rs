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
    let mut site = vec![("/landed", "", HTML, landed), ("/blank", "", HTML, "x")];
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

/// `integrity` with the digest of `body`.
fn sri(body: &str) -> String {
    let digest = lumen_common::sha2::sha256(body.as_bytes());
    format!("sha256-{}", lumen_common::sha2::base64(&digest))
}

/// What does not match its `integrity` does not apply, whoever asked for it;
/// neither does what the page may not read.
#[test]
fn integrity_decides_what_applies() {
    let (good, bad) = (sri("say(document.currentScript.id)"), sri("other"));
    let page = format!(
        "{}<script type=importmap>{{\"integrity\": {{\"/mapped.js\": \"{bad}\"}}}}</script>
<link rel=stylesheet href=/style.css integrity={bad} onerror=\"say('style error')\">
<script id=good src=/x.js integrity='md5-x {good}'></script>
<script id=bad src=/x.js integrity={bad} onerror=\"say('script error')\"></script>
<script id=opaque src={{B}}/x.js integrity={good} onerror=\"say('opaque error')\"></script>
<script id=cors src={{B}}/x.js crossorigin integrity={good}></script>
<script type=module src=/module.js integrity={bad} onerror=\"say('module error')\"></script>
<body><script nonce=h>
import('/mapped.js').catch(e => say('mapped ' + e.name));
fetch('/x.js', {{ integrity: '{bad}' }}).catch(e => say('fetch ' + e.message));
const late = document.createElement('script'); late.integrity = '{bad}'; late.src = '/x.js'; late.onerror = () => say('late error'); document.body.append(late);
onload = () => say(getComputedStyle(document.body).color + ' ' + document.styleSheets.length);
</script>",
        head(10)
    );
    let (_server, _tab, said) = visit(
        "",
        &page,
        &[
            ("/x.js", "", JS, "say(document.currentScript.id)"),
            ("/module.js", "", JS, "say('module')"),
            ("/mapped.js", "", JS, "say('mapped')"),
            ("/style.css", "", "text/css", "body { color: red }"),
        ],
    );
    assert_eq!(
        said,
        "cors | fetch Failed to fetch | good | late error | mapped TypeError | module error | opaque error | rgb(0, 0, 0) 0 | script error | style error"
    );
}

/// A policy that knows a script's hash lets that script pass, not any other
/// that claims the hash.
#[test]
fn a_hash_source_covers_only_its_script() {
    let hash = sri("say('known')");
    let page = format!(
        "{}<script src=/evil.js integrity={hash}></script><script src=/known.js integrity={hash}></script><script nonce=h>say('end')</script>",
        head(2)
    );
    let (_server, _tab, said) = visit(
        &format!("script-src 'nonce-h' '{hash}'"),
        &page,
        &[
            ("/evil.js", "", JS, "say('evil')"),
            ("/known.js", "", JS, "say('known')"),
        ],
    );
    assert_eq!(said, "end | known");
}

/// A document that has its creator's policies has them after a reload, too.
#[test]
fn inherited_policies_survive_a_reload() {
    let page = head(3)
        + "<body><script nonce=h>
const again = `<script nonce=h>const n = (name += 'x').length; let r; try { r = eval('1') } catch (e) { r = e.name } parent.postMessage(n + ' ' + r, '*'); if (n < 3) setTimeout(() => location.reload())</` + `script>`;
document.body.appendChild(document.createElement('iframe')).src = URL.createObjectURL(new Blob([again], { type: 'text/html' }));
</script>";
    let (_server, _tab, said) = visit("script-src 'nonce-h' blob:", &page, &[]);
    assert_eq!(said, "1 EvalError | 2 EvalError | 3 EvalError");
}

/// `document.write` into a frame that has finished is the parser's doing: a
/// `<meta>` policy is for what follows it, and `'strict-dynamic'` does not
/// trust what was written.
#[test]
fn written_documents_obey() {
    let write = |html: &str, then: &str| {
        format!(
            "<body><iframe id=f></iframe><script nonce=h>const d = document.getElementById('f').contentDocument; d.write(`{html}`); d.close(); {then}</script>"
        )
    };
    let page = head(2)
        + &write(
            "<style>p { background: rgb(1, 2, 3) }</style><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-a'; style-src 'none'\"><script>parent.postMessage('inline', '*')</` + `script><script nonce=a>parent.postMessage('nonce', '*')</` + `script><style>p { color: red }</style><p id=p style='color: red' onclick=\"parent.postMessage('click', '*')\">x",
            "const p = d.getElementById('p'); p.click(); const s = d.defaultView.getComputedStyle(p); say(s.color + ' ' + s.backgroundColor)",
        );
    let (_server, _tab, said) = visit("", &page, &[]);
    assert_eq!(said, "nonce | rgb(0, 0, 0) rgb(1, 2, 3)");
    let page = head(2)
        + &write(
            "<script>parent.postMessage('inline', '*')</` + `script><script nonce=h>parent.postMessage('inline nonce', '*')</` + `script><script src=/other.js></` + `script><script nonce=h src=/nonce.js></` + `script>",
            "",
        );
    let (server, _tab, said) = visit(
        "script-src 'nonce-h' 'strict-dynamic'",
        &page,
        &[
            ("/other.js", "", JS, "parent.postMessage('other', '*')"),
            ("/nonce.js", "", JS, "parent.postMessage('nonce', '*')"),
        ],
    );
    assert_eq!(said, "inline nonce | nonce");
    assert_eq!(server.requests("GET a /other.js"), Vec::<String>::new());
}

/// Scripts that a script in the head writes run like those of the body.
#[test]
fn a_head_script_writes_scripts() {
    let page = head(3)
        + "<script nonce=h>document.write('<script nonce=h>say(\"inline\")</' + 'script><script src=/x.js></' + 'script><script src=/x.js nonce=h></' + 'script>')</script><body>";
    let (_server, _tab, said) = visit(
        "script-src 'nonce-h' 'strict-dynamic'",
        &page,
        &[("/x.js", "", JS, "say('external')")],
    );
    assert_eq!(said, "external | inline | script-src-elem own/x.js");
}

/// A `<meta>` policy spares what came before it, but not what script does to
/// those elements later.
#[test]
fn a_meta_policy_spares_only_what_was_there() {
    let early = "<style>html { background: rgb(1, 2, 3) }</style>";
    let look = "const s = getComputedStyle(document.documentElement); say(s.color + ' ' + s.backgroundColor)";
    let touch = "document.documentElement.setAttribute('style', 'color: red'); document.head.append(document.createElement('style'));";
    let meta = "<meta http-equiv=Content-Security-Policy content=\"style-src 'none'\">";
    for page in [
        format!(
            "{}{early}{meta}<body><script>{touch} {look}</script>",
            head(2)
        ),
        format!(
            "{}{early}<body><script>getComputedStyle(document.body).color; document.head.insertAdjacentElement('beforeend', Object.assign(document.createElement('meta'), {{ httpEquiv: 'Content-Security-Policy', content: \"style-src 'none'\" }})); {touch} {look}</script>",
            head(2)
        ),
    ] {
        let (_server, _tab, said) = visit("", &page, &[]);
        assert_eq!(said, "rgb(0, 0, 0) rgb(1, 2, 3) | style-src-attr inline");
    }
}

/// `cssRules` of a sheet that was refused neither fetches nor shows it.
#[test]
fn a_refused_sheet_stays_closed() {
    let page = head(2)
        + "<link id=l rel=stylesheet crossorigin href='{B}/style.css'><script nonce=h>onload = () => { try { say(document.getElementById('l').sheet.cssRules.length) } catch (e) { say(e.name) } }</script>";
    let (server, _tab, said) = visit(
        "style-src 'self'",
        &page,
        &[("/style.css", "", "text/css", "p { color: red }")],
    );
    assert_eq!(
        said,
        "SecurityError | style-src-elem http://localhost/style.css"
    );
    assert_eq!(server.requests("GET b "), Vec::<String>::new());
}

/// Resource Timing keeps to itself what another origin answered, also when
/// the request started here.
#[test]
fn timing_of_other_origins_is_hidden() {
    let page = head(4)
        + "<body><script nonce=h>
const row = async (name, url, mode) => {
  await (await fetch(url, { mode, cache: 'no-store' })).text().catch(() => {});
  let e;
  while (!(e = performance.getEntriesByName(new URL(url, location).href)[0])) await new Promise(r => setTimeout(r));
  say([name, e.encodedBodySize, e.decodedBodySize, e.transferSize > 0, e.responseStatus, e.contentType, e.nextHopProtocol, e.requestStart > 0].join());
};
row('own', '/text?1', 'cors'); row('readable', '/to?{B}/text?2', 'cors'); row('opaque', '/to?{B}/text?3', 'no-cors'); row('back', '/to?{B}/to?{A}/text?4', 'no-cors');
</script>";
    let (_server, _tab, said) = visit("", &page, &[("/text", "", "text/plain", "secret")]);
    assert_eq!(
        said,
        "back,0,0,false,0,,,false | opaque,0,0,false,0,,,false | own,6,6,true,200,text/plain,http/1.1,true | readable,0,0,false,200,text/plain,,false"
    );
}

/// A sandboxed document cannot download by navigating itself to a file.
#[test]
fn a_sandboxed_document_does_not_download() {
    let page = head(0) + "<script nonce=h>location.href = '/file'</script>";
    let attached = "x\r\nContent-Disposition: attachment";
    for (policy, allowed) in [
        ("sandbox allow-scripts", false),
        ("sandbox allow-scripts allow-downloads", true),
    ] {
        let server = Server::start(&[
            ("/page", policy, HTML, &page),
            ("/file", attached, "text/plain", "x"),
        ]);
        let tab = Tab::open();
        tab.go(&format!("{}/page", server.origin));
        let mut outcome = None;
        while outcome.is_none() {
            match tab.events.recv_timeout(PATIENCE).expect("an outcome").1 {
                EngineEvent::OpenUrl {
                    url,
                    post,
                    initiator,
                    ..
                } => {
                    let _ = tab.commands.send(EngineCommand::Navigate {
                        url,
                        kind: LoadKind::Normal,
                        post,
                        initiator,
                    });
                }
                EngineEvent::Download(_) => outcome = Some(true),
                EngineEvent::Console(m) if m.text.contains("Download is disallowed") => {
                    outcome = Some(false);
                }
                _ => {}
            }
        }
        assert_eq!(outcome, Some(allowed), "{policy}");
    }
}

/// A `<meta>` policy starts where the parser meets it: scripts before it
/// may load what it forbids.
#[test]
fn scripts_before_a_meta_policy_are_not_subject_to_it() {
    let ask = "const ask = n => { const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '/s' + n; document.head.append(l); new Image().src = '/i' + n; fetch('/f' + n).catch(() => {}); try { eval('1'); fetch('/e' + n).catch(() => {}); } catch {} };";
    let page = format!(
        "<!doctype html><head><script>{ask} ask(1)</script><script src=/ext></script><meta http-equiv=Content-Security-Policy content=\"default-src 'none'; script-src 'self' 'unsafe-inline'\"><link rel=stylesheet href=/s5><script>ask(6)</script><body><script>document.addEventListener('DOMContentLoaded', () => ask(7)); onload = () => {{ ask(8); document.title = 'done x' }}</script>"
    );
    let plain = |path| (path, "", "text/plain", "x");
    let mut site = vec![
        ("/ext", "", "text/javascript", "ask(3)"),
        ("/s1", "", "text/css", ""),
        ("/s3", "", "text/css", ""),
    ];
    site.extend(["/i1", "/i3", "/f1", "/f3", "/e1", "/e3"].map(plain));
    let (server, _tab, _) = visit("", &page, &site);
    let mut asked: Vec<String> = server.requests("GET ");
    asked.retain(|r| {
        r.contains(" /s")
            || r.contains(" /i")
            || r.contains(" /f")
            || r.contains(" /e") && !r.contains("/ext")
    });
    asked.sort();
    let paths: Vec<&str> = (asked.iter())
        .filter_map(|r| r.split(' ').find(|w| w.starts_with('/')))
        .collect();
    assert_eq!(
        paths,
        ["/e1", "/e3", "/f1", "/f3", "/i1", "/i3", "/s1", "/s3"]
    );
}
