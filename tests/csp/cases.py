"""Pages of the CSP comparison: name -> headers and markup.

`{A}` is the page's own origin, `{B}` another one. `H` loads the collector
(h.js) in spite of the policy: its nonce is `h`.
"""

import base64
import hashlib
import urllib.parse

CASES = {}
H = '<script nonce=h src=/h.js></script>'


def case(name, policy, html, *more, report_only=None, headers=()):
    all_headers = [("Content-Security-Policy", p) for p in ([policy] if policy else []) + list(more)]
    if report_only:
        all_headers.append(("Content-Security-Policy-Report-Only", report_only))
    CASES[name] = {"headers": all_headers + list(headers), "html": "<!doctype html><meta charset=utf-8><title>c</title>" + html}


def run(code):
    return f"<script nonce=h>{code}</script>"


SELF = "script-src 'self' 'nonce-h'"
# --- scripts ---------------------------------------------------------------------
case("script-basic", SELF, H + "<body><script id=i>log('inline')</script><script src=/js?n=own></script><script src={B}/js?n=other></script><script nonce=x>log('bad nonce')</script><script nonce=h>log('good nonce')</script>")
case("script-default", "default-src 'nonce-h'", H + "<body><script id=i>log('inline')</script><script src=/js?n=own></script>")
case("script-elem", "script-src 'unsafe-inline' {B}; script-src-elem 'nonce-h'; script-src-attr 'none'", H + "<body><script>log('inline')</script><script src={B}/js?n=b></script><p id=p onclick='log(1)'>x" + run("document.getElementById('p').click()"))
case("script-attr", "script-src 'nonce-h' 'unsafe-inline'; script-src-attr 'unsafe-inline'", H + "<body><p id=p onclick='log(\"attr\")'>x" + run("document.getElementById('p').click()"))
case("script-inline-ignored", "script-src 'unsafe-inline' 'nonce-h'", H + "<script>log('inline')</script>")
case("script-hash", "script-src 'nonce-h' 'sha256-CDGLcNcZknR+fgsdwXW86Nb2ZUav8VZzYbB6I91hAyc='", H + "<script>log('hash')</script><script>log('hash') </script>")
case("script-hash-src", "script-src 'nonce-h' 'sha256-uVbuxADDlTwcIixkwoaqW5L7MEsUe4fsRFNoCaq3EIc='", H + "<script src=/js?n=h integrity='sha256-uVbuxADDlTwcIixkwoaqW5L7MEsUe4fsRFNoCaq3EIc='></script>")
case("script-unsafe-hashes", "script-src 'nonce-h' 'unsafe-hashes' 'sha256-CDGLcNcZknR+fgsdwXW86Nb2ZUav8VZzYbB6I91hAyc='", H + "<body><p id=p onclick=\"log('hash')\">x<p id=q onclick=\"log('no')\">y" + run("document.getElementById('p').click();document.getElementById('q').click()"))
case("strict-dynamic", "script-src 'strict-dynamic' 'nonce-h' 'self' https:", H + "<script src=/js?n=parser></script>" + run("""
const s = document.createElement('script'); s.src = '{B}/js?n=dynamic'; document.head.append(watch(s, 'dynamic'));
const t = document.createElement('script'); t.text = "log('dynamic inline')"; document.head.append(t);
document.write('<script src=/js?n=written></'+'script>');
"""))
case("script-dynamic", SELF, H + run("""
const s = document.createElement('script'); s.src = '{B}/js?n=dynamic'; document.head.append(watch(s, 'dynamic'));
const t = document.createElement('script'); t.id = 't'; t.text = "log('dynamic inline')"; document.head.append(t); log('after');
const u = document.createElement('script'); u.nonce = 'h'; u.text = "log('nonce property')"; document.head.append(u);
const v = document.createElement('script'); v.setAttribute('nonce', 'h'); v.src = '{B}/js?n=nonce'; document.head.append(watch(v, 'nonce'));
"""))
case("script-redirect", "script-src 'nonce-h' {A}/redir {B}/raw.js", H + "<script src='/redir?to=/js?n=path'></script><script src='/redir?to={B}/js?n=other'></script><script src=/js?n=direct></script>")
case("script-module", "script-src 'nonce-h' 'self'", H + "<script type=module>log('inline')</script><script type=module nonce=h>import '/mod.js?n=own'; import('{B}/mod.js?n=dyn').then(() => log('dyn ok'), e => log('dyn ' + e.name + ': ' + e.message.replace(/^.*(127.0.0.1:\\d+)/, '')));</script><script type=module src={B}/mod.js?n=ext></script>")
case("script-module-static", "script-src 'nonce-h' 'self'", H + "<script type=module nonce=h>import '{B}/mod.js?n=static'; log('ran');</script>")
case("script-data", "script-src 'nonce-h' *", H + "<script src=\"data:text/javascript,log('data')\"></script><script src={B}/js?n=b></script>")
case("script-data-ok", "script-src 'nonce-h' data:", H + "<script src=\"data:text/javascript,log('data')\"></script>")
case("script-many", "script-src 'nonce-h' 'self', script-src 'nonce-h' {B}", H + "<script src=/js?n=a></script><script src={B}/js?n=b></script>", "script-src 'nonce-h'")
case("handlers-dynamic", SELF, H + "<body>" + run("""
const d = document.createElement('div'); d.id = 'd'; d.setAttribute('onclick', "log('attr')"); log(typeof d.onclick); d.click();
document.body.append(d); d.click(); d.onclick = () => log('property'); d.click();
document.body.insertAdjacentHTML('beforeend', '<img id=m src=/img onload="log(1)">');
"""))
case("handlers-body", SELF, H + "<body onload=\"log('load')\"><a id=a href=\"javascript:log('url')\">x</a>" + run("document.getElementById('a').click(); setTimeout(() => { location.href = 'javascript:log(\"href\")' }, 50)"))
case("eval", SELF, H + run("""
attempt('eval', () => eval('1+1')); attempt('indirect', () => (0, eval)('1+1')); attempt('Function', () => new Function('a', 'return 3')());
attempt('generator', () => { new (Object.getPrototypeOf(function*(){}).constructor)('yield 1'); return 'ok'; });
attempt('object', () => eval({ toString() { return '1' } }).constructor.name);
attempt('timer', () => typeof setTimeout("log('timer')", 0)); attempt('interval', () => typeof setInterval("log('timer')", 0));
"""))
case("eval-allowed", "script-src 'nonce-h' 'unsafe-eval'", H + run("attempt('eval', () => eval('1+1')); attempt('Function', () => new Function('return 3')()); setTimeout(\"log('timer')\", 0)"))
case("eval-style-only", "style-src 'self'", H + run("attempt('eval', () => eval('1+1'))"))
case("eval-report", None, H + run("attempt('eval', () => eval('1+1')); attempt('Function', () => new Function('return 3')())"), report_only="script-src 'nonce-h' 'report-sample'")
WASM = "new Uint8Array([0,97,115,109,1,0,0,0])"
case("wasm", SELF, H + run(f"""
attempt('module', () => new WebAssembly.Module({WASM}));
WebAssembly.compile({WASM}).then(() => log('compiled'), e => log(e.name + ': ' + e.message));
WebAssembly.instantiate({WASM}).then(() => log('instantiated'), e => log(e.name + ': ' + e.message));
log(WebAssembly.validate({WASM}));
"""))
case("wasm-allowed", "script-src 'nonce-h' 'wasm-unsafe-eval'", H + run(f"attempt('module', () => String(new WebAssembly.Module({WASM}))); attempt('eval', () => eval('1'))"))
case("sample", "script-src 'nonce-h' 'report-sample'; style-src 'report-sample'", H + "<body><script>log('a long inline script text, longer than forty characters')</script><p onclick=\"log('handler text')\" style='color: red; background: blue; margin: 1px'>x<style>p { color: green; background: yellow; margin: 2px }</style>" + run("attempt('eval', () => eval('1+1 /* a long text that goes past forty characters */'))"))
case("nonce-hiding", SELF, H + "<script id=n nonce=h>log(1)</script>" + run("""
const n = document.getElementById('n'); log(JSON.stringify([n.nonce, n.getAttribute('nonce'), n.outerHTML, document.querySelectorAll('[nonce="h"]').length, n.cloneNode(true).nonce]));
n.setAttribute('nonce', 'z'); log(JSON.stringify([n.nonce, n.getAttribute('nonce')]));
const m = document.createElement('script'); m.nonce = 'q'; log(JSON.stringify([m.nonce, m.getAttribute('nonce')])); m.setAttribute('nonce', 'r'); document.head.append(m); log(JSON.stringify([m.nonce, m.getAttribute('nonce')]));
"""))
case("nonce-shown-without-csp", None, H + "<script id=n nonce=h>log(1)</script>" + run("const n = document.getElementById('n'); log(JSON.stringify([n.nonce, n.getAttribute('nonce')]))"))
case("nonce-hiding-meta", None, "<meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-h'\">" + H + "<script id=n nonce=h>log(1)</script>" + run("const n = document.getElementById('n'); log(JSON.stringify([n.nonce, n.getAttribute('nonce')]))"))
case("nonce-dangling", SELF, H + "<script data-x='<script' nonce=h>log('dangling')</script><script nonce=h src=/js?n=ok data-y='<style'></script>")
# --- styles ----------------------------------------------------------------------
STYLE = "style-src 'self' 'nonce-s'"
case("style-basic", STYLE, H + "<style id=st>#a{color:rgb(9,9,9)}</style><style nonce=s>#b{color:rgb(9,9,9)}</style><link rel=stylesheet href='/css?n=c'><link id=l rel=stylesheet href='{B}/css?n=d'><body><i id=a>a</i><i id=b>b</i><i id=c>c</i><i id=d>d</i><i id=e style='color:rgb(9,9,9)'>e</i>" + run("for (const i of 'abcde') color(i); log(document.getElementById('st').sheet); log(document.styleSheets.length); log(document.getElementById('e').getAttribute('style')); log(document.getElementById('e').style.cssText)"))
case("style-attr-script", STYLE, H + "<body><i id=a>a</i><i id=b>b</i><i id=c>c</i><i id=d style='color:rgb(8,8,8);margin:1px'>d</i>" + run("""
const $ = i => document.getElementById(i);
$('a').setAttribute('style', 'color:rgb(9,9,9)'); color('a'); $('a').style.margin = '2px'; log($('a').getAttribute('style')); color('a');
$('b').style.color = 'rgb(9,9,9)'; color('b'); $('b').style.cssText = 'color:rgb(7,7,7)'; color('b');
$('c').innerHTML = '<u id=u style="color:rgb(9,9,9)">u</u>'; color('u');
$('d').style.padding = '1px'; log($('d').getAttribute('style')); color('d');
const e = $('b').cloneNode(true); e.id = 'x'; document.body.append(e); color('x');
const s = document.createElement('style'); s.id = 'dyn'; s.textContent = '#a{color:rgb(6,6,6)}'; document.head.append(watch(s, 'style')); color('a'); log(s.sheet);
const t = document.createElement('style'); t.nonce = 's'; t.textContent = '#c{color:rgb(6,6,6)}'; document.head.append(t); color('c'); t.sheet.insertRule('#b{color:rgb(5,5,5) !important}'); color('b');
const c = new CSSStyleSheet(); c.replaceSync('#a{color:rgb(4,4,4)}'); document.adoptedStyleSheets = [c]; color('a');
"""))
case("style-elem-attr", "style-src-elem 'unsafe-inline'; style-src-attr 'none'", H + "<style>#a{color:rgb(9,9,9)}</style><body><i id=a>a</i><i id=b style='color:rgb(9,9,9)'>b</i>" + run("color('a');color('b')"))
case("style-hash", "style-src 'sha256-ltl+4LcgUiUUEUvpC8m0WDks7MHNPdiZuH9bsmojBx4='", H + "<style>#a{color:rgb(9,9,9)}</style><body><i id=a>a</i>" + run("color('a')"))
case("style-import", "style-src 'nonce-s' 'self'", H + "<style nonce=s>@import '{B}/css?n=a'; @import '/css?n=b';</style><body><i id=a>a</i><i id=b>b</i>" + run("window.onload = () => { color('a'); color('b') }"))
# --- fetches ---------------------------------------------------------------------
case("img", "img-src 'self'", H + "<body><img id=o src=/img?o onload=\"log('own')\"><img id=x src='{B}/img?x' onerror=\"log('other blocked')\"><img src='data:image/png;base64,iVBORw0KGgo=' id=d onerror=\"log('data error')\"><div style=\"background:url('{B}/img?bg');height:9px\">x</div><img id=r src='/redir?to={B}/img?r' onerror=\"log('redirect')\">" + run("const i = new Image(); i.onerror = () => log('new Image'); i.src = '{B}/img?new'"))
case("img-data", "img-src data: {B}/img", H + "<body><img src='data:image/gif;base64,R0lGODlhAQABAAAAACH5BAEKAAEALAAAAAABAAEAAAICTAEAOw==' onload=\"log('data')\"><img src='{B}/img?x' onload=\"log('b')\" onerror=\"log('b error')\"><img src='{B}/imgs' onerror=\"log('path')\">")
case("font", "font-src 'self'", H + "<style>@font-face{font-family:f;src:url('{B}/font')}@font-face{font-family:g;src:url('/font')}</style><body><i style='font-family:f'>x</i><i style='font-family:g'>x</i>" + run("new FontFace('h', \"url('{B}/font?ff')\").load().then(() => log('ok'), e => log(e.name + ': ' + e.message))"))
case("connect", "connect-src 'self'", H + run("""
fetch('/text').then(r => log('own ' + r.status)); fetch('{B}/text').then(() => log('other'), e => log(e.name + ': ' + e.message));
fetch('/redir?to={B}/text').then(() => log('redirect'), e => log('redirect ' + e.name + ': ' + e.message));
const x = new XMLHttpRequest(); x.open('GET', '{B}/text?xhr'); x.onerror = () => log('xhr error ' + x.status); x.onloadend = () => log('loadend'); attempt('send', () => x.send());
const y = new XMLHttpRequest(); y.open('GET', '{B}/text?sync', false); attempt('sync', () => y.send());
attempt('beacon', () => navigator.sendBeacon('{B}/text?beacon', 'x'));
attempt('ws', () => { const w = new WebSocket('{WSB}/ws'); w.onerror = () => log('ws error'); w.onclose = e => log('ws close ' + e.code + e.wasClean); return w.readyState; });
attempt('sse', () => { const s = new EventSource('{B}/sse'); s.onerror = () => { log('sse error ' + s.readyState); s.close(); }; return s.readyState; });
"""))
case("connect-ping", "connect-src 'none'", H + "<body><a id=a ping=/text?ping href=#x>x</a>" + run("document.getElementById('a').click()"))
case("media", "media-src 'none'", H + "<body><video id=v src=/vid></video><audio id=a><source src=/aud></audio><video><track default src=/vtt kind=captions></video>" + run("document.getElementById('v').onerror = () => log('video error ' + document.getElementById('v').error.code)"))
case("manifest", "manifest-src 'none'", H + "<link rel=manifest href=/manifest>")
case("object", "object-src 'none'", H + "<body><object id=o data=/img type=image/png>fallback</object><embed id=e src=/img type=image/png>" + run("document.getElementById('o').onerror = () => log('object error')"))
case("prefetch", "script-src 'nonce-h'; default-src 'none'", H + "<link rel=prefetch href=/text?pf><link rel=preload as=script href=/js?n=pl><link rel=preload as=image href=/img?pl>")
case("worker", "worker-src 'none'", H + run("""
attempt('worker', () => { const w = new Worker('/worker.js'); w.onmessage = e => log(e.data); w.onerror = e => log('worker error ' + e.message); return 'made'; });
attempt('shared', () => { const w = new SharedWorker('/worker.js'); w.onerror = e => log('shared error'); return 'made'; });
if (navigator.serviceWorker) navigator.serviceWorker.register('/worker.js').then(() => log('registered'), e => log(e.name + ': ' + e.message.replace(/127.0.0.1:\\d+/g, 'A')));
"""))
case("worker-fallback", "child-src 'self'; script-src 'nonce-h'", H + run("const w = new Worker('/worker.js'); w.onmessage = e => log(e.data); w.onerror = () => log('error')"))
case("worker-fallback-script", "script-src 'nonce-h'", H + run("const w = new Worker('/worker.js'); w.onmessage = e => log(e.data); w.onerror = () => log('error')"))
case("worker-blob", "script-src 'nonce-h' blob:; connect-src 'self'", H + run("""
const w = new Worker(URL.createObjectURL(new Blob([`
self.addEventListener('securitypolicyviolation', e => postMessage(['v', e.effectiveDirective, e.blockedURI.replace(/\\\\d{4,5}/, 'P'), e.disposition, e.documentURI.slice(0, 5)].join(' ')));
try { eval('1'); postMessage('eval ran') } catch (e) { postMessage(e.name + ': ' + e.message) }
fetch('{B}/text?w').then(() => postMessage('fetched'), e => postMessage('fetch ' + e.message));
try { importScripts('{B}/raw.js?s=postMessage(1)') } catch (e) { postMessage('import ' + e.name) }
`]))); w.onmessage = e => log(e.data); w.onerror = () => log('error')
"""))
case("worker-own-policy", "connect-src 'none'", H + run("""
const w = new Worker("/worker.js?csp=connect-src 'self'&s=" + encodeURIComponent(`fetch('/text?w').then(() => postMessage('own ok'), e => postMessage('own ' + e.message)); fetch('{B}/text?w').then(() => postMessage('b'), e => postMessage('b ' + e.message)); try { postMessage('eval ' + eval('1')) } catch (e) { postMessage(e.name) }`)); w.onmessage = e => log(e.data)
"""))
# --- frames ----------------------------------------------------------------------
FRAME = "<script>parent.postMessage('frame %s', '*')</script>"
case("frame", "frame-src 'self'", H + "<body><iframe id=a src=\"/page?html=" + FRAME % "own" + "\"></iframe><iframe id=b src=\"{B}/page?html=" + FRAME % "other" + "\" onload=\"log('blocked load')\"></iframe><iframe id=r src=\"/redir?to={B}/page?html=" + FRAME % "redirected" + "\"></iframe><iframe id=d src=\"data:text/html," + FRAME % "data" + "\"></iframe><iframe id=s srcdoc=\"" + FRAME % "srcdoc" + "\"></iframe>")
case("frame-child-src", "child-src 'none'", H + "<body><iframe id=a src=/page></iframe>")
case("frame-navigated", "frame-src 'self'", H + "<body><iframe id=a src=\"/page?html=<script>location.href='{B}/page?gone'</script>\"></iframe>")
INNER = "<script>parent.postMessage('inline ran','*')</script><script nonce=h>addEventListener('securitypolicyviolation', e => parent.postMessage('inner ' + e.effectiveDirective + ' ' + e.documentURI.slice(0, 12) + ' ' + e.blockedURI.replace(/:[0-9]{4,5}/, ''), '*')); parent.postMessage('nonce ran', '*'); fetch('{B}/text?inner').then(() => parent.postMessage('fetched', '*'), () => parent.postMessage('refused', '*'))</script>"
INHERIT = "script-src 'nonce-h' blob:; connect-src 'none'"
case("inherit-srcdoc", INHERIT, H + "<body>" + run(f"const f = document.createElement('iframe'); f.srcdoc = {INNER!r}.replace(/<\\\\/g, '<'); document.body.append(f)").replace("</script><script nonce=h>addEvent", "<\\/script><script nonce=h>addEvent").replace("'*'))</script>", "'*'))<\\/script>"))
case("inherit-blob", INHERIT + "; frame-src blob:", H + "<body>" + run(f"const f = document.createElement('iframe'); f.src = URL.createObjectURL(new Blob([{INNER!r}], {{type:'text/html'}})); document.body.append(f)").replace("</script><script nonce=h>addEvent", "<\\/script><script nonce=h>addEvent").replace("'*'))</script>", "'*'))<\\/script>"))
case("inherit-data", INHERIT + "; frame-src data:", H + "<body>" + run(f"const f = document.createElement('iframe'); f.src = 'data:text/html,' + encodeURIComponent({INNER!r}); document.body.append(f)").replace("</script><script nonce=h>addEvent", "<\\/script><script nonce=h>addEvent").replace("'*'))</script>", "'*'))<\\/script>"))
case("inherit-blank", INHERIT, H + "<body>" + run("const f = document.createElement('iframe'); document.body.append(f); const w = f.contentWindow; attempt('eval', () => w.eval('1')); const s = w.document.createElement('script'); s.text = \"parent.log('blank inline')\"; w.document.body.append(s); const d = w.document.createElement('script'); d.nonce = 'h'; d.text = \"parent.log('blank nonce')\"; w.document.body.append(d)"))
# --- document --------------------------------------------------------------------
case("base", "base-uri 'self'", H + "<base id=b href={B}/x/><script src=js?n=rel></script>" + run("log(document.baseURI.replace(/:\\d+/, '')); const b = document.createElement('base'); b.href = '{A}/ok/'; document.head.prepend(b); log(document.baseURI.replace(/:\\d+/, ''))"))
case("form", "form-action 'self'", H + "<body><iframe name=f></iframe><form id=a action={B}/page?blocked target=f><input name=x></form><form id=b action=/page?ok target=f><input name=x></form>" + run("document.getElementById('a').submit(); setTimeout(() => document.getElementById('b').submit(), 100)"))
case("form-self", "form-action 'none'", H + "<body><form id=a action=/page?blocked method=post><input name=x></form>" + run("document.getElementById('a').submit(); setTimeout(() => log('still here'), 100)"))
case("form-redirect", "form-action 'self'", H + "<body><iframe name=f></iframe><form id=a action='/redir' target=f><input name=to value='{B}/page?redirected'></form>" + run("document.getElementById('a').submit()"))
case("form-javascript", "form-action 'none'", H + "<body><form id=a action=\"javascript:log('ran')\"></form>" + run("document.getElementById('a').submit()"))
case("meta", None, H + "<script>log('before')</script><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-h'; img-src 'none'; frame-ancestors 'none'; report-uri /report; sandbox\"><script>log('after')</script><body><img src=/img onerror=\"log(2)\">")
case("meta-script", None, H + "<body>" + run("""
const m = document.createElement('meta'); m.httpEquiv = 'Content-Security-Policy'; m.content = "img-src 'none'"; document.head.append(m);
const i = new Image(); i.onerror = () => log('img blocked'); i.onload = () => log('img loaded'); i.src = '/img?1';
m.remove(); const j = new Image(); j.onerror = () => log('still blocked'); j.onload = () => log('img loaded'); j.src = '/img?2';
"""))
case("meta-body", None, H + "<body><meta http-equiv=Content-Security-Policy content=\"script-src 'nonce-h'\"><script>log('body meta ignored')</script>")
case("meta-report-only", None, "<meta http-equiv=Content-Security-Policy-Report-Only content=\"script-src 'nonce-h'\">" + H + "<script>log('ran')</script>")
case("sandbox", "sandbox allow-scripts", H + run("log(self.origin); attempt('storage', () => localStorage.length); attempt('cookie', () => document.cookie)"))
case("sandbox-none", "sandbox", "<script src=/js?n=never></script><noscript><img src=/img?noscript></noscript>")
case("sandbox-forms", "sandbox allow-scripts allow-same-origin", H + "<body><form id=a action=/page?blocked></form>" + run("document.getElementById('a').submit(); log(self.origin === location.origin); log(typeof alert('x')); log(confirm('x'))"))
case("upgrade", "upgrade-insecure-requests", H + "<body><img src=http://up.test/a.png onerror=\"log('img ' + this.src)\"><img src=/img?own onload=\"log('own loaded')\">" + run("fetch('http://up.test/x').catch(e => log(e.message))"))
# --- reporting -------------------------------------------------------------------
case("report-only", "img-src *", H + "<body><img src='{B}/img?x' onload=\"log('loaded')\"><script>log('inline')</script>", report_only="script-src 'nonce-h'; img-src 'self'; report-uri /report?ro")
case("report-uri", "script-src 'nonce-h' 'report-sample'; img-src 'self'; report-uri /report?a {B}/report?b", H + "<script>log('inline')</script><body><img src='{B}/img?x'><img src='/redir?to={B}/img?y&secret=1'>")
case("report-to", "script-src 'nonce-h'; report-to g; report-uri /report?uri", H + "<script>log('inline')</script>", headers=[("Reporting-Endpoints", 'g="/report?to"')])
case("invalid", "script-src 'nonce-h' 'foo' unquoted' self 'none'; nonsense x; script-src 'none'; img-src 'none' 'self'; frame-ancestors 'self'; reflected-xss block", H + "<script>log('inline')</script><body><img src=/img onload=\"log('x')\">")
case("no-policy", None, H + "<body onload=\"log('load')\"><i id=a style='color:rgb(9,9,9)'>a</i>" + run("color('a'); attempt('eval', () => eval('1')); fetch('{B}/text').then(r => log(r.status))"))
case("trusted-srcdoc", "require-trusted-types-for 'script'; trusted-types p", H + "<body>" + run("""
const p = trustedTypes.createPolicy('p', { createHTML: s => s });
const f = document.createElement('iframe'); f.srcdoc = p.createHTML("<script>try { document.body.innerHTML = 'x'; parent.log('set') } catch (e) { parent.log(e.name) } try { trustedTypes.createPolicy('q', {}); parent.log('made') } catch (e) { parent.log(e.name) }<\\/script>"); document.body.append(f);
"""))
case("trusted-worker", "require-trusted-types-for 'script'", H + "<body>" + run("""
const p = trustedTypes.createPolicy('p', { createScriptURL: s => s });
const w = new Worker(p.createScriptURL(URL.createObjectURL(new Blob(["try { eval('1'); postMessage('ran') } catch (e) { postMessage(e.name + ': ' + e.message) } postMessage(typeof trustedTypes)"])))); w.onmessage = e => log(e.data);
"""))

# --- integrity -------------------------------------------------------------------
def digest(text, bits=256):
    return f"sha{bits}-" + base64.b64encode(hashlib.new(f"sha{bits}", text.encode()).digest()).decode()


def js(n):
    return f"log('ran {n}');"


def css(n):
    return f"#{n} {{ color: rgb(1, 2, 3) }}"


def any_url(body, kind="text/javascript", *headers, origin="", **more):
    more = {**more, "type": kind, "body": body}
    return f"{origin}/any?" + urllib.parse.urlencode([*more.items(), *(("h", h) for h in headers)])


BAD = digest("something else")
SRI = {
    "good": ("/js?n={0}", digest(js("good")), ""),
    "bad": ("/js?n={0}", BAD, ""),
    "weakgood": ("/js?n={0}", digest(js("weakgood")) + " " + digest("x", 512), ""),
    "stronggood": ("/js?n={0}", BAD + " " + digest(js("stronggood"), 384), ""),
    "oneoftwo": ("/js?n={0}", BAD + "  " + digest(js("oneoftwo")), ""),
    "unknown": ("/js?n={0}", "md5-abcd", ""),
    "unknownbad": ("/js?n={0}", "md5-abcd " + BAD, ""),
    "malformed": ("/js?n={0}", "sha256-!!!", ""),
    "short": ("/js?n={0}", "sha256-abcd", ""),
    "empty": ("/js?n={0}", "", ""),
    "option": ("/js?n={0}", digest(js("option")) + "?ct=x", ""),
    "optionbad": ("/js?n={0}", BAD + "?ct=x", ""),
    "upper": ("/js?n={0}", BAD.replace("sha", "SHA"), ""),
    "urlsafe": ("/js?n={0}", digest(js("urlsafe")).replace("+", "-").replace("/", "_"), ""),
    "opaque": ("{{B}}/js?n={0}", digest(js("opaque")), ""),
    "opaquenone": ("{{B}}/js?n={0}", "md5-abcd", ""),
    "cors": ("{{B}}/js?n={0}", digest(js("cors")), "crossorigin"),
    "corsbad": ("{{B}}/js?n={0}", BAD, "crossorigin"),
    "redirect": ("/redir?to={{B}}/js?n={0}", digest(js("redirect")), ""),
}


def events(name):
    return f"""onload="log('{name} load')" onerror="log('{name} error')\""""


case("sri-script", None, H + "".join(f'<script src="{u.format(n)}" integrity="{i}" {a} {events(n)}></script>' for n, (u, i, a) in SRI.items()) + f"<script integrity='{BAD}'>log('inline')</script>")
case("sri-csp-hash", f"script-src 'nonce-h' '{digest(js('known'))}'", H + f"<script src=/js?n=evil integrity='{digest(js('known'))}'></script><script src=/js?n=known integrity='{digest(js('known'))}'></script>")
STYLES = {
    "good": ("/css?n=good", digest(css("good")), ""),
    "bad": ("/css?n=bad", BAD, ""),
    "opaque": ("{B}/css?n=opaque", digest(css("opaque")), ""),
    "cors": ("{B}/css?n=cors", digest(css("cors")), "crossorigin"),
    "corsbad": ("{B}/css?n=corsbad", BAD, "crossorigin"),
    "unknown": ("/css?n=unknown", "md5-x", ""),
}
case("sri-style", None, H + "".join(f'<link rel=stylesheet href="{u}" integrity="{i}" {a} {events(n)}>' for n, (u, i, a) in STYLES.items()) + "<body>" + "".join(f"<i id={n}>x</i>" for n in STYLES) + run("onload = () => { for (const e of document.querySelectorAll('i')) color(e.id); log([...document.styleSheets].map(s => s.href.replace(/^.*n=/, ''))) }"))
case("sri-dynamic", None, H + "<body><i id=late>x</i><i id=latebad>x</i>" + run(f"""
const add = (tag, name, props) => {{ const e = document.createElement(tag); e.onload = () => {{ log(name + ' load'); if (tag === 'link') color(name) }}; e.onerror = () => log(name + ' error'); Object.assign(e, props); document.head.append(e); }};
add('script', 'dynamic good', {{ src: '/js?n=dyn', integrity: '{digest(js("dyn"))}' }});
add('script', 'dynamic bad', {{ src: '/js?n=dynbad', integrity: '{BAD}' }});
add('script', 'dynamic module bad', {{ src: '/mod.js?n=dynbad', type: 'module', integrity: '{BAD}' }});
add('link', 'late', {{ rel: 'stylesheet', href: '/css?n=late', integrity: '{digest(css("late"))}' }});
add('link', 'latebad', {{ rel: 'stylesheet', href: '/css?n=latebad', integrity: '{BAD}' }});
"""))


def mod(n):
    return f"log('module {n}'); export default 1;"


MAP = '<script type=importmap>{"integrity": {%s}}</script>'
MAPPED = MAP % ", ".join(f'"{u}": "{i}"' for u, i in {"/mod.js?n=mapgood": digest(mod("mapgood")), "/mod.js?n=mapbad": BAD, "/mod.js?n=static": BAD, "/mod.js?n=top": BAD, "/mod.js?n=own": BAD, "/mod.js?n=classic": BAD, "/js?n=classic": BAD}.items())
case("sri-module", None, H + MAPPED + f"<script type=module src='/mod.js?n=good' integrity='{digest(mod('good'))}' {events('good')}></script><script type=module src='/mod.js?n=bad' integrity='{BAD}' {events('bad')}></script><script type=module src='/mod.js?n=top' {events('top')}></script><script type=module src='/mod.js?n=own' integrity='{digest(mod('own'))}' {events('own')}></script><script src='/js?n=classic' {events('classic')}></script><script type=module {events('static')}>import '/mod.js?n=static'; log('static ran')</script>" + run("for (const n of ['mapgood', 'mapbad']) import('/mod.js?n=' + n).then(() => log(n + ' ok'), e => log(n + ' ' + e.name + ': ' + e.message.replace(location.origin, '')))"))
case("sri-preload", None, "<link rel=preload as=script href=/js?n=both integrity='" + digest(js("both")) + "'><link rel=preload as=script href=/js?n=plain><link rel=preload as=script href=/js?n=wrong integrity='" + BAD + "'>" + H + run(f"""
const add = (n, integrity) => {{ const s = document.createElement('script'); s.src = '/js?n=' + n; if (integrity) s.integrity = integrity; document.head.append(watch(s, n)); }};
onload = () => {{ add('both', '{digest(js("both"))}'); add('plain', '{BAD}'); add('wrong', ''); }};
"""))
case("sri-fetch", None, H + run(f"""
const get = (name, url, o) => fetch(url, o).then(r => r.text()).then(t => log(name + ' ' + t), e => log(name + ' ' + e.name + ': ' + e.message));
get('good', '/text?1', {{ integrity: '{digest("text")}' }}); get('bad', '/text?2', {{ integrity: '{BAD}' }}); get('unknown', '/text?3', {{ integrity: 'md5-x' }});
get('cors', '{{B}}/text?4', {{ integrity: '{digest("text")}' }}); get('opaque', '{{B}}/text?5', {{ mode: 'no-cors', integrity: '{digest("text")}' }});
log(new Request('/x', {{ integrity: 'sha256-a' }}).integrity);
"""))
# --- written documents -----------------------------------------------------------
WRITE = "<iframe id=f></iframe>" + run("""
const d = document.getElementById('f').contentDocument; window.text = '';
const wrote = html => { d.write(html); };
%s
d.close(); setTimeout(() => { for (const e of d.querySelectorAll('[id]')) log(`${e.id} ${d.defaultView.getComputedStyle(e).color} nonce=${JSON.stringify([e.nonce, e.getAttribute('nonce')])}`) }, 300);
""")
case("write-meta", None, H + "<body>" + WRITE % """wrote(`<meta http-equiv=Content-Security-Policy content="script-src 'nonce-a'; style-src 'none'"><script>parent.log('inline')</`+`script><script nonce=a>parent.log('nonce')</`+`script><style>#p{color:rgb(9,9,9)}</style><p id=p style='color:rgb(8,8,8)' onclick='parent.log(1)'>x`);""")
case("write-strict-dynamic", "script-src 'nonce-h' 'strict-dynamic'", H + "<body>" + WRITE % """wrote(`<script>parent.log('inline')</`+`script><script nonce=h>parent.log('nonce inline')</`+`script><script src='/raw.js?s=parent.log("external")'></`+`script><script nonce=h src='/raw.js?s=parent.log("nonce external")'></`+`script>`);""")
case("write-styles", "style-src 'self' 'nonce-s'", H + "<body>" + WRITE % """wrote(`<style>#a{color:rgb(9,9,9)}</style><style id=s nonce=s>#b{color:rgb(9,9,9)}</style><p id=a>x<p id=b>x<p id=c style='color:rgb(9,9,9)'>x`);""")
case("write-parsing", "script-src 'nonce-h' 'strict-dynamic'", H + "<body>" + run("document.write('<script>log(\"written inline\")</'+'script><script nonce=h>log(\"written nonce\")</'+'script>'); document.write('<script src=/js?n=writtennonce nonce=h></'+'script>')"))
# --- the same document again -----------------------------------------------------
AGAIN = "<script nonce=h>const n = (name += 'x').length; let r; try { r = eval('1') } catch (e) { r = e.name } parent.postMessage(`load ${n} eval ${r} ` + location.protocol, '*'); if (n === 1) setTimeout(() => location.reload(), 50)</script>"
case("reload-blob", "script-src 'nonce-h' blob:", H + "<body>" + run("const f = document.createElement('iframe'); f.src = URL.createObjectURL(new Blob([" + repr(AGAIN).replace("</script>", "<\\/script>") + "], { type: 'text/html' })); document.body.append(f)"))
case("reload-srcdoc", "script-src 'nonce-h'", H + "<body><iframe srcdoc=\"" + AGAIN.replace('"', "&quot;") + "\"></iframe>")
case("reload-blank", "script-src 'nonce-h'", H + "<body><iframe id=f></iframe>" + run("""
const f = document.getElementById('f'); const probe = () => { attempt('eval in frame', () => f.contentWindow.eval('1')); };
onload = () => { probe(); f.onload = () => { log('again'); probe() }; f.contentWindow.location.reload(); };
"""))
case("parent-blank", "script-src 'nonce-h'; connect-src 'none'", H + "<body><iframe id=f name=f src=/page></iframe>" + run("""
const f = document.getElementById('f'); let n = 0;
f.onload = () => { if (++n === 1) { f.src = 'about:blank'; return } if (n > 2) return; attempt('eval in frame', () => f.contentWindow.eval('1')); f.contentWindow.fetch('/text?blank').then(() => log('fetched'), e => log(e.name)); };
"""))
# --- answers of the platform -----------------------------------------------------
SEEN = """
const show = e => log([e.name.replace(/^.*n=/, '').replace(/&.*$/, ''), e.transferSize > 0, e.encodedBodySize, e.decodedBodySize, e.responseStatus, e.contentType, e.nextHopProtocol, e.requestStart > 0, e.responseStart > 0, e.redirectStart > 0, e.redirectEnd > 0, e.secureConnectionStart > 0, e.connectStart > 0, e.domainLookupStart > 0, e.serverTiming.length, e.fetchStart > e.startTime, e.responseEnd > 0].join(' '));
"""


def hop(to, *headers, origin=""):
    return any_url("", "text/plain", "Location: " + to, *headers, origin=origin, status=302)


TAO, TIMED = "Timing-Allow-Origin: *", "Server-Timing: db;dur=5"
END = any_url("secret", "text/plain", TIMED, origin="{B}")
ENDTAO = any_url("secret", "text/plain", TIMED, TAO, origin="{B}")
OWN = any_url("secret", "text/plain", TIMED)
ROUTES = {
    "own": OWN,
    "own404": any_url("secret", "text/plain", TIMED, status=404),
    "other": END,
    "othertao": ENDTAO,
    "ownown": hop(OWN),
    "ownother": hop(END),
    "ownothertao": hop(ENDTAO),
    "ownotherown": hop(hop("{A}" + OWN, origin="{B}")),
    "ownothertaoown": hop(hop("{A}" + OWN, TAO, origin="{B}")),
    "othertaoothertao": hop(ENDTAO, TAO, origin="{B}"),
    "otherothertao": hop(ENDTAO, origin="{B}"),
}
for how, start in {
    "nocors": "fetch(u, { mode: 'no-cors', cache: 'no-store' }).then(r => r.text())",
    "cors": "fetch(u, { cache: 'no-store' }).then(r => r.text())",
    "xhr": "new Promise(done => { const x = new XMLHttpRequest(); x.open('GET', u); x.onloadend = done; x.send() })",
    "img": "new Promise(done => { const i = new Image(); i.onload = i.onerror = done; i.src = u })",
}.items():
    urls = {n: u + ("&" if "?" in u else "?") + "n=" + n for n, u in ROUTES.items()}
    case("timing-" + how, None, H + run(SEEN + "(async () => { for (const u of " + repr(list(urls.values())) + f") {{ try {{ await {start} }} catch (e) {{}} }} setTimeout(() => {{ for (const e of performance.getEntriesByType('resource')) if (/&n=/.test(e.name)) show(e) }}, 200) }})()"))
case("ports", "img-src https://a.test:443 http://b.test:443 http://c.test:80 https://d.test:80 http://e.test https://f.test g.test:443 h.test:80 http://i.test:8080 https://j.test:8443", H + run("""
for (const h of 'abcdefghij') for (const [scheme, port] of [['http', ''], ['https', ''], ['http', ':443'], ['https', ':80'], ['https', ':8080'], ['https', ':8443'], ['http', ':8443']]) new Image().src = `${scheme}://${h}.test${port}/x`;
"""))
case("css-rules", "style-src 'self'", H + "<body><link id=l rel=stylesheet crossorigin href='{B}/css?n=x&refused'><link id=m rel=stylesheet href='/css?n=y'>" + run("""
onload = () => { for (const i of 'lm') { const s = document.getElementById(i).sheet; log(i + ' ' + s); if (s) attempt('rules', () => s.cssRules.length) } log(document.styleSheets.length);
const e = document.createElement('link'); e.rel = 'stylesheet'; e.crossOrigin = ''; e.href = '{B}/css?n=z&dynamic'; document.head.append(watch(e, 'dynamic')); log('dynamic ' + e.sheet); };
"""))
case("sw-policy", None, H + run("""
const code = `addEventListener('install', () => skipWaiting()); const run = () => { try { return 'eval ' + eval('1') } catch (e) { return e.name } };
let scripts; try { importScripts('{B}/raw.js?s=1'); scripts = 'imported' } catch (e) { scripts = e.name }
addEventListener('message', async e => { const get = u => fetch(u).then(() => 'fetched', x => x.name); e.ports[0].postMessage([run(), scripts, await get('/text?own'), await get('{B}/text?other')].join(' ')) });`;
(async () => {
  const reg = await navigator.serviceWorker.register("/worker.js?csp=" + encodeURIComponent("script-src 'self'; connect-src 'self'") + '&s=' + encodeURIComponent(code), { scope: '/sw-policy/' });
  const w = reg.active || reg.waiting || reg.installing;
  if (w.state !== 'activated') await new Promise(done => { w.onstatechange = () => w.state === 'activated' && done() });
  const c = new MessageChannel(); c.port1.onmessage = async e => { log(e.data); await reg.unregister() }; w.postMessage('', [c.port2]);
})().catch(e => log(e.name + ': ' + e.message));
"""))
ATTACHED = any_url("x", "text/plain", "Content-Disposition: attachment")
case("sandbox-download", "sandbox allow-scripts", H + run(f"location.href = '{ATTACHED}'; log('asked')"))

# --- targets ---------------------------------------------------------------------
# Frames that navigate others by name or keyword, without a user gesture.


def page(origin, html):
    return f"{origin}/page?html=" + urllib.parse.quote(html)


def frame(origin, html, attrs=""):
    return f'<iframe {attrs} src="{page(origin, html)}"></iframe>'


def go(target, url="/landed", how="link"):
    if how == "link":
        return f"<a id=a target='{target}' href='{url}'>x</a><script>setTimeout(() => document.getElementById('a').click(), 150)</script>"
    if how == "form":
        return f"<form id=a target='{target}' action='{url}'></form><script>setTimeout(() => document.getElementById('a').submit(), 150)</script>"
    if how == "open":
        return f"<script>setTimeout(() => {{ let r; try {{ const w = window.open('{url}', '{target}'); r = w === null ? 'null' : w === window ? 'self' : 'window' }} catch (e) {{ r = e.name }} top.postMessage('open ' + r, '*') }}, 150)</script>"
    return f"<script>setTimeout(() => {{ try {{ {how} = '{url}'; }} catch (e) {{ top.postMessage(e.name + ': ' + e.message, '*') }} }}, 150)</script>"


def targets(name, html):
    case("target-" + name, None, H + "<body>" + html)


for how in ("link", "form", "open", "top.location", "top.location.href", "parent.location"):
    short = how.replace(".", "-")
    for origin in "AB":
        targets(f"top-{short}-{origin}", frame("{%s}" % origin, go("_top", how=how), "name=f"))
    targets(f"parent-{short}", frame("{B}", frame("{B}", go("_parent", how=how), "name=inner"), "name=outer"))
    targets(f"parent-cross-{short}", frame("{A}", frame("{B}", go("_parent", how=how), "name=inner"), "name=outer"))
targets("base", frame("{A}", "<base target=_top>" + "<a id=a href='/landed'>x</a><script>setTimeout(() => document.getElementById('a').click(), 150)</script>"))
targets("base-form", frame("{B}", "<base target=right><form id=a action='/landed'></form><script>setTimeout(() => document.getElementById('a').submit(), 150)</script>") + frame("{B}", "x", "name=right"))
for how in ("link", "form", "open"):
    for origin in "AB":
        targets(f"sibling-{how}-{origin}", frame("{B}", go("right", how=how), "name=left") + frame("{%s}" % origin, "x", "name=right"))
    targets(f"self-name-{how}", frame("{B}", go("left", how=how), "name=left"))
    targets(f"child-{how}", frame("{B}", go("deep", how=how) + frame("{A}", frame("{B}", "x", "name=deep")), "name=left"))
    targets(f"nephew-{how}", frame("{B}", go("deep", how=how), "name=left") + frame("{A}", frame("{B}", "x", "name=deep"), "name=right"))
    targets(f"unknown-{how}", frame("{B}", go("nobody", how=how), "name=left"))
targets("top-of-top", go("_top", "/landed?own"))
targets("parent-of-top", go("_parent", "/landed?own", "form"))
targets("open-frame-from-top", frame("{B}", "x", "name=right") + go("right", how="open"))
targets("case-insensitive", frame("{A}", go("_TOP")))
targets("renamed", frame("{B}", "<script>window.name = 'other'</script>", "name=right") + go("other"))
SANDBOXES = {
    "scripts": "allow-scripts",
    "popups": "allow-scripts allow-popups",
    "same-origin": "allow-scripts allow-same-origin",
    "top": "allow-scripts allow-top-navigation",
    "by-user": "allow-scripts allow-top-navigation-by-user-activation",
}
for name, tokens in SANDBOXES.items():
    targets(f"sandbox-{name}-top", frame("{A}", go("_top", how="top.location"), f"name=f sandbox='{tokens}'"))
    targets(f"sandbox-{name}-top-link", frame("{A}", go("_top"), f"name=f sandbox='{tokens}'"))
targets("sandbox-parent", frame("{A}", frame("{A}", go("_parent"), "sandbox='allow-scripts allow-top-navigation'"), "name=outer"))
targets("sandbox-sibling", frame("{B}", go("right"), "sandbox='allow-scripts allow-popups'") + frame("{B}", "x", "name=right"))
targets("sandbox-child", frame("{B}", go("deep") + frame("{B}", "x", "name=deep"), "sandbox='allow-scripts'"))
targets("sandbox-self", frame("{B}", go("_self"), "name=f sandbox='allow-scripts'"))
targets("csp-sandbox-top", frame("{A}", "x") + f'<iframe name=f src="{page("{A}", go("_top", how="top.location"))}&csp=sandbox%20allow-scripts"></iframe>')
