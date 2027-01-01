"""The same visit to a site in Lumen, Chromium and Firefox: what it shows, whether its
videos run, what it costs. Everything headless, silent, each run with a fresh profile, films start by themselves as each browser allows it.

    python survey.py --lumen <exe> --out <dir> [--sites file] [--only a,b] [--browsers lumen,chrome,firefox] [--jobs 2]

Each visit: load, settle, accept the cookie window with a real click, picture, scroll
two screens, start the biggest video if none runs (its middle, then the player's own
buttons, also in frames of other origins), picture, ten seconds left alone.
Of Lumen, `requests` counts what left.
With --play N the video found then runs N seconds more (`play`: seconds it went on, stops,
sound decoded, lost pictures, processor), jumps, and its full screen button is pressed.
Memory is the private memory of the whole process tree; the processor is counted in
cycles (Windows' process times are wrong here for short slices) and given in seconds of one core.
Results: <out>/results.jsonl (one line per site and browser), <out>/<browser>/<site>{,-2}.png.
"""
import argparse, asyncio, base64, ctypes as C, ctypes.wintypes as W, json, os, re, shutil, socket, subprocess, sys, threading, time
from pathlib import Path
import aiohttp, psutil

ROOT = Path(__file__).resolve().parents[2]
CHROME = next(iter(sorted(Path.home().glob(".omp/puppeteer/chrome/*/chrome-win64/chrome.exe"), reverse=True)), None)
FIREFOX = Path(r"C:\Program Files\Mozilla Firefox\firefox.exe")
SIZE = (1280, 900)
VIEWPORT = (SIZE[0], SIZE[1] - 76)  # what Lumen's own bars leave: the same for all

ALL = "const all=(r=document,o=[])=>{for(const e of r.querySelectorAll('*')){o.push(e);if(e.shadowRoot)all(e.shadowRoot,o);if(e.tagName=='IFRAME'){try{e.contentDocument&&all(e.contentDocument,o)}catch(_){}}}return o};"
PROBE = "(()=>{" + ALL + """const a=all(),vis=e=>{const r=e.getBoundingClientRect();return r.width>8&&r.height>8};
const im=a.filter(e=>e.tagName=='IMG'),near=e=>{const r=e.getBoundingClientRect();return vis(e)&&r.bottom>0&&r.top<innerHeight&&r.right>0&&r.left<innerWidth};
const T=(document.body&&document.body.innerText||'').replace(/\\s+/g,' ');
return JSON.stringify({url:location.href.slice(0,160),title:document.title.slice(0,80),text:T.length,head:T.slice(0,160),nodes:a.length,height:document.documentElement.scrollHeight,
images:im.length,near:im.filter(near).length,broken:im.filter(e=>near(e)&&e.complete&&!e.naturalWidth&&e.currentSrc).map(e=>e.currentSrc.slice(0,140)).slice(0,6),waiting:im.filter(e=>near(e)&&!e.complete).length,
buttons:a.filter(e=>/^(BUTTON|A|INPUT|SELECT)$/.test(e.tagName)&&vis(e)).length,frames:a.filter(e=>e.tagName=='IFRAME'&&vis(e)).length,
videos:a.filter(e=>e.tagName=='VIDEO').map(v=>{const r=v.getBoundingClientRect();return {t:+v.currentTime.toFixed(2),p:v.paused,rs:v.readyState,w:v.videoWidth,h:v.videoHeight,err:v.error&&(v.error.code+' '+v.error.message).slice(0,120),src:(v.currentSrc||'').slice(0,80),box:[r.x,r.y,r.width,r.height].map(Math.round),near:near(v)}}).slice(0,12)})})()"""
CONSENT = "(()=>{" + ALL + """const R=/^(accept all( cookies)?|accept|allow all( cookies)?|accept cookies|i accept|agree|agree and continue|i agree|yes,? i.?m happy|accept & continue|accept and continue|accept all optional cookies|accept additional cookies|consent and continue|agree & continue|zustimmen|zustimmen und weiter|einwilligen und weiter|alle akzeptieren|ok|got it)$/i;
const b=all().filter(e=>/^(BUTTON|A|INPUT)$/.test(e.tagName)||e.getAttribute('role')=='button').filter(e=>R.test(String(e.textContent||e.value||'').trim())&&e.getBoundingClientRect().width>10);const e=b[b.length-1];if(!e)return 'null';{const q=e.getBoundingClientRect(),h=(e.ownerDocument.defaultView||window).innerHeight;if(q.bottom>h||q.top<0)e.scrollIntoView({block:'center',behavior:'instant'})}
let r=e.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2,w=e.ownerDocument.defaultView;while(w!=window&&w.frameElement){const f=w.frameElement.getBoundingClientRect();x+=f.x;y+=f.y;w=w.parent}
let h=e.ownerDocument.elementFromPoint(r.x+r.width/2,r.y+r.height/2);while(h&&h.shadowRoot){const i=h.shadowRoot.elementFromPoint(r.x+r.width/2,r.y+r.height/2);if(!i||i==h)break;h=i}
return JSON.stringify(h&&(e.contains(h)||h.contains(e))&&x>0&&y>0&&x<innerWidth&&y<innerHeight?[x,y]:null)})()"""
VIDEO = "(()=>{" + ALL + """const v=all().filter(e=>e.tagName=='VIDEO');v.forEach(e=>e.muted=true);if(v.some(e=>!e.paused&&e.currentTime>0))return 'null';
const s=v.map(e=>[e,e.getBoundingClientRect()]).filter(([e,r])=>r.width>150&&r.height>80&&e.ownerDocument==document).sort((a,b)=>b[1].width*b[1].height-a[1].width*a[1].height)[0];if(!s)return 'null';s[0].scrollIntoView({block:'center'});const r=s[0].getBoundingClientRect();return JSON.stringify([r.x+r.width/2,r.y+r.height/2])})()"""
# What a frame has: its films, what looks like a start button (best first), its frames and their places.
START = "(()=>{" + ALL + """const a=all(),box=e=>{const r=e.getBoundingClientRect();let x=r.x,y=r.y,w=e.ownerDocument.defaultView;while(w&&w!=window&&w.frameElement){const f=w.frameElement.getBoundingClientRect();x+=f.x;y+=f.y;w=w.parent}return [x,y,r.width,r.height]};
const v=a.filter(e=>e.tagName=='VIDEO').map(e=>{e.muted=true;return [e,box(e)]}),shown=b=>b[2]>150&&b[3]>80,big=v.filter(x=>shown(x[1])).sort((p,q)=>q[1][2]*q[1][3]-p[1][2]*p[1][3]);
const name=e=>[e.getAttribute('aria-label'),e.title,(e.textContent||'').trim().slice(0,40),typeof e.className=='string'?e.className:'',e.id,e.getAttribute('data-testid')].join(' | ');
const R=/(^|[^a-z])(play|watch|abspielen|wiedergabe|lecture)([^a-z]|$)|play-?_?(btn|button|icon)|(btn|button|icon)-?_?play|playbutton|bigplay/i,N=/playlist|playback|autoplay|play ?store|display|google play|replay|watch ?later|gameplay/i;
const near=b=>big.length?Math.min(...big.map(([,g])=>Math.hypot(Math.max(g[0]-b[0]-b[2]/2,0,b[0]+b[2]/2-g[0]-g[2]),Math.max(g[1]-b[1]-b[3]/2,0,b[1]+b[3]/2-g[1]-g[3])))):0;
const bt=a.filter(e=>/^(BUTTON|A|INPUT)$/.test(e.tagName)||e.getAttribute('role')=='button'||/play/i.test(typeof e.className=='string'?e.className:'')&&/^(DIV|SPAN|I|SVG)$/i.test(e.tagName)).filter(e=>{const n=name(e);return R.test(n)&&!N.test(n)}).map(e=>[e,box(e)]).filter(x=>x[1][2]>12&&x[1][3]>12&&x[1][2]<900).map(([e,b])=>[near(b)+(e.tagName=='BUTTON'?0:40)+(e.tagName=='A'?200:0),b,name(e).slice(0,90),e]).sort((p,q)=>p[0]-q[0]);
if(!v.length&&bt.length<3)bt.push(...a.filter(e=>e.tagName=='A'&&(/(^|\\s)\\d?\\d:\\d\\d(\\s|$)|(^|\\s)live(\\s|$)/i.test(e.textContent)||/\\bLIVE|\\d:\\d\\d/.test(e.innerText||''))&&e.querySelector('img,picture,video,[style*=image]')).map(e=>[e,box(e)]).filter(x=>x[1][2]>120&&x[1][3]>60).slice(0,3).map(([e,b])=>[900,b,'card '+name(e).slice(0,60),e]));
window.__start=[...big.slice(0,1).map(x=>x[0]),...bt.slice(0,6).map(x=>x[3])];
return JSON.stringify({same:(()=>{try{return window!=parent&&!!parent.document}catch(_){return false}})(),size:[innerWidth,innerHeight],href:location.href.slice(0,200),run:v.some(([e])=>!e.paused&&e.currentTime>0),n:v.length,start:window.__start.length,what:[...big.slice(0,1).map(()=>'the film'),...bt.slice(0,6).map(x=>x[2])],
frames:a.filter(e=>e.tagName=='IFRAME').map(e=>[box(e),[e.clientWidth,e.clientHeight],e.src.slice(0,200),e.clientLeft,e.clientTop])})})()"""
PLACE = "(()=>{const e=(window.__start||[])[%d];if(!e||!e.isConnected)return 'null';if(e.closest('a'))e.closest('a').removeAttribute('target');e.scrollIntoView({block:'center'});const r=e.getBoundingClientRect();let x=r.x+r.width/2,y=r.y+r.height/2,w=e.ownerDocument.defaultView;while(w&&w!=window&&w.frameElement){const f=w.frameElement.getBoundingClientRect();x+=f.x;y+=f.y;w=w.parent}return JSON.stringify([x,y])})()"
SHOW = "(()=>{" + ALL + "const e=all().filter(e=>e.tagName=='IFRAME')[%d];if(e){const r=e.getBoundingClientRect();if(r.top<0||r.bottom>innerHeight)e.scrollIntoView({block:'center'})}return '1'})()"
FILMS = "(()=>{" + ALL + """window.__v=(window.__v||[]).filter(e=>e.isConnected);all().forEach(e=>{if(e.tagName=='VIDEO'&&!window.__v.includes(e)){window.__v.push(e)}});
return JSON.stringify(window.__v.map(e=>{const q=e.getVideoPlaybackQuality(),r=e.getBoundingClientRect();return {t:e.currentTime,d:isFinite(e.duration)?e.duration:null,p:e.paused,end:e.ended,rs:e.readyState,ns:e.networkState,w:e.videoWidth,h:e.videoHeight,box:[r.x,r.y,r.width,r.height].map(Math.round),shown:q.totalVideoFrames,lost:q.droppedVideoFrames,sound:e.webkitAudioDecodedByteCount,tracks:e.textTracks.length,loop:e.loop,err:e.error&&(e.error.code+' '+e.error.message).slice(0,160),src:(e.currentSrc||'').slice(0,120),buf:e.buffered.length?+(e.buffered.end(e.buffered.length-1)).toFixed(1):0}}))})()"""
QUIET = "(()=>{const e=(window.__v||[])[%d];if(!e||!e.paused||e.ended||!e.readyState)return 'true';e.muted=true;e.play().catch(()=>{});return 'false'})()"
SOUND = "(()=>{const e=(window.__v||[])[%d];if(!e||!navigator.userActivation.hasBeenActive)return 'false';e.muted=false;e.volume=.5;return JSON.stringify(!e.paused)})()"
JUMP = "(()=>{const e=(window.__v||[])[%d];if(!e)return 'null';window.__s=0;e.addEventListener('seeked',()=>window.__s++,{once:true});const d=e.duration<1e6?e.duration:e.seekable.length?e.seekable.end(e.seekable.length-1):0;const to=e.duration<1e6?(e.currentTime<d/2?d*.6:d*.2):Math.max(e.currentTime-8,e.seekable.length?e.seekable.start(0):0);e.currentTime=to;if(e.paused)e.play().catch(()=>{});return JSON.stringify(to)})()"
FULL = "(()=>{" + ALL + """const e=(window.__v||[])[%d];if(!e)return 'null';const r=e.getBoundingClientRect(),f=all().filter(b=>(/^(BUTTON|A)$/.test(b.tagName)||b.getAttribute('role')=='button')&&/full.?screen|vollbild/i.test([b.getAttribute('aria-label'),b.title,typeof b.className=='string'?b.className:'',b.id].join(' '))).map(b=>b.getBoundingClientRect()).filter(b=>b.width>8&&b.x>=r.x-9&&b.x<=r.right+9&&b.y>=r.y-9&&b.y<=r.bottom+90)[0];
return JSON.stringify({on:!!document.fullscreenElement,size:[r.width,r.height].map(Math.round),mid:[r.x+r.width/2,r.y+r.height/2],at:f?[f.x+f.width/2,f.y+f.height/2]:null})})()"""
SCROLL = "(()=>{scrollBy(0,innerHeight*2);return JSON.stringify(scrollY)})()"

k32 = C.WinDLL("kernel32"); k32.OpenProcess.restype = W.HANDLE; k32.OpenProcess.argtypes = [W.DWORD, W.BOOL, W.DWORD]
k32.CloseHandle.argtypes = [W.HANDLE]; k32.QueryProcessCycleTime.argtypes = [W.HANDLE, C.c_void_p]


def cycles(pid):
    h = k32.OpenProcess(0x1000, False, pid)
    if not h: return 0
    v = C.c_uint64(); k32.QueryProcessCycleTime(h, C.byref(v)); k32.CloseHandle(h); return v.value


def core():
    me, best = os.getpid(), 0
    for _ in range(3):
        c, t = cycles(me), time.perf_counter()
        while time.perf_counter() - t < .2: pass
        best = max(best, (cycles(me) - c) / (time.perf_counter() - t))
    return best


CORE = core()


class Meter:
    """Cycles and memory of a process tree; processes that end keep what they used."""
    def __init__(s, pid):
        s.root, s.used, s.peak, s.on = psutil.Process(pid), {}, 0, True
        threading.Thread(target=s.run, daemon=True).start()
    def procs(s):
        try: return [s.root, *s.root.children(recursive=True)]
        except psutil.Error: return []
    def look(s):
        mem = 0
        for p in s.procs():
            s.used[p.pid] = max(s.used.get(p.pid, 0), cycles(p.pid))
            try: mem += p.memory_info().private
            except psutil.Error: pass
        s.peak = max(s.peak, mem); return sum(s.used.values()) / CORE, mem / 2**20
    def run(s):
        while s.on: s.look(); time.sleep(.5)


class Browser:
    lines = ()
    def end(s):
        s.meter.on = False
        for p in s.meter.procs()[::-1]:
            try: p.kill()
            except psutil.Error: pass
    async def close(s): s.end()


class Lumen(Browser):
    def __init__(s, exe, prof):
        s.exe, s.prof = exe, prof
    async def open(s, url):
        env = dict(os.environ, APPDATA=str(s.prof), LOCALAPPDATA=str(s.prof), LUMEN_AUTOMATION="1", LUMEN_LOG_REQUESTS="1")
        s.p = await asyncio.create_subprocess_exec(str(s.exe), "--headless", "--position=1940,20", f"--size={SIZE[0]}x{SIZE[1]}", url, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=env, limit=2**24)
        s.meter, s.lines, s.q = Meter(s.p.pid), [], asyncio.Queue()
        async def rd():
            while l := await s.p.stderr.readline():
                l = l.decode("utf8", "replace").rstrip(); s.lines.append(l)
                if re.match("lumen-(eval|capture|wait-load):", l): s.q.put_nowait(l)
            s.q.put_nowait(None)
        s.reader = asyncio.create_task(rd())
        await s.cmd("wait-load", "lumen-wait-load:", 35)
    async def cmd(s, c, pre=None, t=25):
        s.p.stdin.write((c + "\n").encode()); await s.p.stdin.drain(); end = time.time() + t
        while pre and time.time() < end:
            try: l = await asyncio.wait_for(s.q.get(), max(.1, end - time.time()))
            except asyncio.TimeoutError: break
            if l is None: raise RuntimeError(f"DEAD exit {await s.p.wait() & 0xffffffff:#x}")
            if l.startswith(pre): return l[len(pre):].strip()
        if pre and pre != "lumen-wait-load:": raise TimeoutError(f"no answer to {c[:20]}")
    async def ev(s, js, frame=(), t=25):
        # (The number tells a late answer of a slow frame from this one.)
        s.asked = getattr(s, "asked", 0) + 1; end = time.time() + t; r = ""
        await s.cmd("eval " + "".join(f"@frame {n} " for n in frame) + f"'{s.asked}|'+(" + js.replace("\n", " ") + ")")
        while not r.startswith(f'"{s.asked}|'):
            l = await asyncio.wait_for(s.q.get(), max(.1, end - time.time()))
            if l is None: raise RuntimeError(f"DEAD exit {await s.p.wait() & 0xffffffff:#x}")
            r = l[len("lumen-eval:"):].strip() if l.startswith("lumen-eval:") else ""
            if r.startswith("error:"): raise RuntimeError(r[:200])
        return json.loads(json.loads(r).split("|", 1)[1])
    async def frames(s, frame=()):
        o = []
        while len(o) < 24:
            try: await s.ev("'1'", (*frame, len(o)), 6)
            except asyncio.TimeoutError: pass
            except RuntimeError: break
            o.append((*frame, len(o)))
        return o
    async def key(s, k): await s.cmd(f"key {k}")
    async def move(s, p): await s.cmd(f"move {p[0]} {p[1]}")
    async def click(s, p): await s.cmd(f"click {p[0]} {p[1]}")
    async def shot(s, f): await s.cmd(f"capture {f}", "lumen-capture:")
    async def close(s):
        try: await s.cmd("quit"); await asyncio.wait_for(s.p.wait(), 5)
        except Exception: pass
        s.end()


def port():
    with socket.socket() as k: k.bind(("127.0.0.1", 0)); return k.getsockname()[1]


class Remote(Browser):
    """A browser behind a WebSocket with numbered calls."""
    async def connect(s, ws):
        s.ws, s.n, s.wait, s.events, s.lines, s.realms, s.later, s.top = ws, 0, {}, {}, [], {}, [], None
        async def rd():
            async for m in ws:
                d = json.loads(m.data)
                if (f := s.wait.pop(d.get("id"), None)) and not f.done(): f.set_result(d)
                elif d.get("method"): s.event(d["method"], d.get("params", {}), d.get("sessionId"))
        s.reader = asyncio.create_task(rd())
    def event(s, name, a, session=None):
        if name in s.events and not session: s.events[name].set()
        if name == "Runtime.executionContextCreated" and (a["context"].get("auxData") or {}).get("frameId") and a["context"]["auxData"].get("isDefault"): s.realms[a["context"]["auxData"]["frameId"]] = (session, a["context"]["uniqueId"])
        if name == "Target.attachedToTarget": s.later = [t for t in s.later if not t.done()] + [asyncio.create_task(s.child(a["sessionId"]))]
        if name == "Runtime.exceptionThrown":
            e = a["exceptionDetails"]; s.lines.append("Uncaught " + (e.get("exception", {}).get("description") or e.get("text", ""))[:260])
    async def call(s, method, t=30, session=None, **a):
        s.n += 1; f = s.wait[s.n] = asyncio.get_running_loop().create_future()
        await s.ws.send_json({"id": s.n, "method": method, "params": a, **({"sessionId": session} if session else {})})
        d = await asyncio.wait_for(f, t)
        if "error" in d: raise RuntimeError(f"{method}: {d['error']} {d.get('message', '')}"[:200])
        return d["result"]


class Chrome(Remote):
    def __init__(s, _, prof): s.prof = prof
    async def open(s, url):
        s.http = aiohttp.ClientSession(); n = port()
        p = subprocess.Popen([str(CHROME), "--headless=new", f"--remote-debugging-port={n}", f"--user-data-dir={s.prof}", "--mute-audio", "--no-first-run", "--no-default-browser-check", f"--window-size={VIEWPORT[0] + 16},{VIEWPORT[1] + 151}", "about:blank"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        s.meter = Meter(p.pid)
        for _ in range(100):
            try:
                async with s.http.get(f"http://127.0.0.1:{n}/json") as r: pages = [t for t in await r.json() if t["type"] == "page"]
                if pages: break
            except aiohttp.ClientError: pass
            await asyncio.sleep(.2)
        await s.connect(await s.http.ws_connect(pages[0]["webSocketDebuggerUrl"], max_msg_size=0))
        ua = (await s.call("Browser.getVersion"))["userAgent"].replace("HeadlessChrome", "Chrome")
        await s.call("Emulation.setUserAgentOverride", userAgent=ua); await s.child(None)
        e = s.events["Page.loadEventFired"] = asyncio.Event()
        try: await s.call("Page.navigate", url=url); await asyncio.wait_for(e.wait(), 35)
        except asyncio.TimeoutError: pass
    async def child(s, session):
        try:
            for m in ("Runtime.enable", "Page.enable"): await s.call(m, session=session)
            await s.call("Target.setAutoAttach", session=session, autoAttach=True, waitForDebuggerOnStart=False, flatten=True)
        except (RuntimeError, asyncio.TimeoutError): pass
    async def frames(s, frame=()):
        """The frames of a frame; one is named by the frame's id."""
        o = []
        for n in {None, *(x[0] for x in s.realms.values())}:
            try: t = (await s.call("Page.getFrameTree", 10, session=n))["frameTree"]
            except (RuntimeError, asyncio.TimeoutError): continue
            def walk(t, up):
                me = t["frame"]["id"]; up = t["frame"].get("parentId", up); o.append((me, up)); [walk(c, me) for c in t.get("childFrames", [])]
            walk(t, None); s.top = t["frame"]["id"] if n is None else s.top
        return [(*frame, m) for m, up in dict(o).items() if up == (frame[-1] if frame else s.top) and m in s.realms]
    async def ev(s, js, frame=()):
        at = s.realms[frame[-1]] if frame else (None, None)
        r = (await s.call("Runtime.evaluate", session=at[0], expression=js, returnByValue=True, **({"uniqueContextId": at[1]} if at[1] else {})))
        if "exceptionDetails" in r: raise RuntimeError(str(r["exceptionDetails"])[:200])
        return json.loads(r["result"]["value"])
    async def click(s, p):
        for k in ("mouseMoved", "mousePressed", "mouseReleased"): await s.call("Input.dispatchMouseEvent", type=k, x=p[0], y=p[1], **({} if k == "mouseMoved" else {"button": "left", "clickCount": 1}))
    async def key(s, k):
        for t in ("rawKeyDown", "keyUp"): await s.call("Input.dispatchKeyEvent", type=t, key=k, code=k, windowsVirtualKeyCode={"Escape": 27}[k])
    async def move(s, p): await s.call("Input.dispatchMouseEvent", type="mouseMoved", x=p[0], y=p[1])
    async def shot(s, f): Path(f).write_bytes(base64.b64decode((await s.call("Page.captureScreenshot"))["data"]))
    async def close(s):
        s.end(); await s.http.close()


class Firefox(Remote):
    def __init__(s, _, prof): s.prof = prof
    async def open(s, url):
        s.http = aiohttp.ClientSession(); n = port()
        (s.prof / "user.js").write_text("".join(f'user_pref("{k}", {json.dumps(v)});\n' for k, v in {"media.volume_scale": "0.0", "browser.shell.checkDefaultBrowser": False, "browser.aboutwelcome.enabled": False, "datareporting.policy.dataSubmissionEnabled": False, "toolkit.telemetry.reportingpolicy.firstRun": False, "app.update.enabled": False, "remote.prefs.recommended": False}.items()))
        p = subprocess.Popen([str(FIREFOX), "--headless", "--no-remote", "--profile", str(s.prof), f"--remote-debugging-port={n}", f"--width={SIZE[0]}", f"--height={SIZE[1]}", "about:blank"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        s.meter = Meter(p.pid)
        for _ in range(150):
            try: ws = await s.http.ws_connect(f"ws://127.0.0.1:{n}/session", max_msg_size=0); break
            except aiohttp.ClientError: await asyncio.sleep(.2)
        await s.connect(ws); await s.call("session.new", capabilities={})
        s.tab = (await s.call("browsingContext.getTree"))["contexts"][0]["context"]
        await s.call("browsingContext.setViewport", context=s.tab, viewport={"width": VIEWPORT[0], "height": VIEWPORT[1]})
        try: await s.call("browsingContext.navigate", 35, context=s.tab, url=url, wait="complete")
        except asyncio.TimeoutError: pass
    async def child(s, session): pass
    async def frames(s, frame=()):
        t = (await s.call("browsingContext.getTree", root=frame[-1] if frame else s.tab))["contexts"][0]; return [(*frame, c["context"]) for c in t["children"]]
    async def ev(s, js, frame=()):
        r = await s.call("script.evaluate", expression=js, target={"context": frame[-1] if frame else s.tab}, awaitPromise=False)
        if r["type"] == "exception": raise RuntimeError(r["exceptionDetails"]["text"][:200])
        return json.loads(r["result"]["value"])
    async def click(s, p):
        await s.call("input.performActions", context=s.tab, actions=[{"type": "pointer", "id": "m", "actions": [{"type": "pointerMove", "x": round(p[0]), "y": round(p[1])}, {"type": "pointerDown", "button": 0}, {"type": "pointerUp", "button": 0}]}])
    async def key(s, k):
        v = {"Escape": "\ue00c"}[k]; await s.call("input.performActions", context=s.tab, actions=[{"type": "key", "id": "k", "actions": [{"type": "keyDown", "value": v}, {"type": "keyUp", "value": v}]}])
    async def move(s, p): await s.call("input.performActions", context=s.tab, actions=[{"type": "pointer", "id": "m", "actions": [{"type": "pointerMove", "x": round(p[0]), "y": round(p[1])}]}])
    async def shot(s, f): Path(f).write_bytes(base64.b64decode((await s.call("browsingContext.captureScreenshot", context=s.tab))["data"]))
    async def close(s):
        s.end(); await s.http.close()


async def look(b, js, frame=(), depth=0):
    """[(frame, what `js` says there)] for the page and its frames of other origins."""
    try: o = [(frame, await b.ev(js, frame))]
    except Exception:
        if not frame: raise
        return []
    if depth < 3:
        for f in await b.frames(frame):
            try: same = await b.ev("(()=>{try{return JSON.stringify(window!=parent&&!!parent.document)}catch(_){return 'false'}})()", f)
            except Exception: continue
            if not same: o += await look(b, js, f, depth + 1)
    return o


async def place(b, frame, p, show=False):
    """A point of a frame in the window: the frame's element is the one of its size and address."""
    while frame:
        me = await b.ev(START, frame); up = await b.ev(START, frame[:-1])
        def fit(i):
            f = up["frames"][i]; return (abs(f[1][0] - me["size"][0]) + abs(f[1][1] - me["size"][1]) > 4, f[2].split("?")[0].split("#")[0] != me["href"].split("?")[0].split("#")[0], f[2].split("/")[:3] != me["href"].split("/")[:3])
        if not up["frames"]: return None
        i = min(range(len(up["frames"])), key=fit)
        if show: await b.ev(SHOW % i, frame[:-1]); up = await b.ev(START, frame[:-1])
        f = up["frames"][min(i, len(up["frames"]) - 1)]; p = [p[0] + f[0][0] + f[3], p[1] + f[0][1] + f[4]]; frame = frame[:-1]
    return p


async def agree(b):
    """Presses the button of a cookie window, also in a frame of another origin."""
    for f, p in await look(b, CONSENT):
        if p and (p := await place(b, f, p)): await b.click(p); return True


async def start(b, r):
    """Presses what starts a film until one runs; what was pressed is in `r["pressed"]`."""
    tried = r.setdefault("pressed", []); idle = 0
    for _ in range(8):
        seen = await look(b, START)
        if any(x["run"] for _, x in seen): return True
        todo = [(i, f, n, w) for f, x in seen for n, w in enumerate(x["what"]) for i in [(tried.count(w), w != "the film", n)] if tried.count(w) < 2]
        if not todo:
            if tried or idle > 1: return False
            idle += 1; await asyncio.sleep(5); continue  # (still loading?)
        _, f, n, w = min(todo, key=lambda x: x[0]); tried.append(w)
        if not (p := await b.ev(PLACE % n, f)) or not (p := await place(b, f, p, True)): continue
        await asyncio.sleep(.4); q = await b.ev(PLACE % n, f)
        if q: p = await place(b, f, q) or p
        await b.move(p); await b.click(p); await asyncio.sleep(5)
        if await agree(b): await asyncio.sleep(3)
    return any(x["run"] for _, x in await look(b, START))


async def play(b, seconds, file):
    """How the film that runs goes on: the one that got furthest counts."""
    async def films(): return {(f, i): v for f, l in await look(b, FILMS) for i, v in enumerate(l)}
    first = last = await films(); loud = False
    if on := [k for k, v in first.items() if not v["p"] and v["t"] > 0]: loud = await b.ev(SOUND % on[0][1], on[0][0])  # (with sound, once a real click allows it)
    if loud: await asyncio.sleep(1.5); loud = await b.ev(QUIET % on[0][1], on[0][0])  # (some players stop when a script does that)
    went, stops, steps = {}, {}, []; c0 = b.meter.look()[0]; t0 = t = time.time()
    while time.time() - t0 < seconds:
        await asyncio.sleep(2); now = await films(); dt = time.time() - t; t = time.time()
        for k, v in now.items():
            o = last.get(k); d = 0 if not o else v["t"] - o["t"]
            if o and d < -.5 and (v["loop"] or v["t"] < 4): d = min(dt, v["t"])
            d = max(0, min(d, dt * 1.6)); went[k] = went.get(k, 0) + d
            if d < dt * .5 and not v["p"]: stops[k] = stops.get(k, 0) + 1
        last = now
    wall = time.time() - t0; cpu = (b.meter.look()[0] - c0) / wall * 100
    if not last: return {"went": 0, "wall": round(wall, 1), "cpu_pct": round(cpu, 1)}
    k = max(last, key=lambda k: went.get(k, 0)); v, o = last[k], first.get(k, {})
    r = {"went": round(went.get(k, 0), 1), "wall": round(wall, 1), "stops": stops.get(k, 0), "cpu_pct": round(cpu, 1), "mb": round(b.meter.look()[1]), "loud": loud, "others": sum(went.get(x, 0) > wall / 2 for x in last if x != k), "in_frame": bool(k[0]),
         "sound": max(0, (v.get("sound") or 0) - (o.get("sound") or 0)), "shown": max(0, v["shown"] - o.get("shown", 0)), "lost": max(0, v["lost"] - o.get("lost", 0)), **{x: v[x] for x in ("t", "d", "w", "h", "box", "rs", "p", "end", "loop", "tracks", "err", "src", "buf")}}
    await b.shot(file)
    if not r["went"]: return r
    to = await b.ev(JUMP % k[1], k[0]); a1 = a2 = None
    for _ in range(20):
        await asyncio.sleep(.5); a1 = (await films()).get(k)
        if a1 and a1["rs"] > 2 and (await b.ev("String(window.__s||0)", k[0])): break
    await asyncio.sleep(3); a2 = (await films()).get(k)
    r["jump"] = [round(to or 0, 1), a1 and round(a1["t"], 1), a2 and round(a2["t"], 1)]
    f = await b.ev(FULL % k[1], k[0])
    if f and (m := await place(b, k[0], f["mid"])):
        for d in (0, 5): await b.move([m[0] + d, m[1] + d]); await asyncio.sleep(.3)
        f = await b.ev(FULL % k[1], k[0])
        if f["at"] and (q := await place(b, k[0], f["at"])):
            await b.move(q); await b.click(q); await asyncio.sleep(2); g = await b.ev(FULL % k[1], k[0]); r["full"] = [g["on"], f["size"], g["size"]]
            await b.shot(file.replace("-play", "-full")); await b.key("Escape")
    return r


async def visit(kind, name, url, a):
    out = Path(a.out); prof = ROOT / "target/tmpprofile-main/survey" / f"{kind}-{name}-{os.getpid()}"
    shutil.rmtree(prof, ignore_errors=True); (shutil.copytree(a.profile, prof) if a.profile and kind == "lumen" else prof.mkdir(parents=True)); (out / kind).mkdir(parents=True, exist_ok=True)
    b = {"lumen": Lumen, "chrome": Chrome, "firefox": Firefox}[kind](a.lumen, prof); r = {"site": name, "browser": kind, "asked": url}; t = time.time()
    try:
        await b.open(url); r["load_s"] = round(time.time() - t, 1); await asyncio.sleep(5)
        r["load_cpu"] = round(b.meter.look()[0], 1)
        for _ in range(2):
            if await agree(b): r["consent"] = r.get("consent", 0) + 1; await asyncio.sleep(3)
        r["top"] = await b.ev(PROBE); await b.shot(str(out / kind / f"{name}.png"))
        await b.ev(SCROLL); await asyncio.sleep(3)
        if p := await b.ev(VIDEO): await asyncio.sleep(.5); p = await b.ev(VIDEO) or p; await b.click(p); r["clicked_video"] = True; await asyncio.sleep(4)
        if a.play: r["started"] = await start(b, r)
        r["low"] = v0 = await b.ev(PROBE); await b.shot(str(out / kind / f"{name}-2.png"))
        c0, _ = b.meter.look(); t0 = time.time(); await asyncio.sleep(10); c1, mem = b.meter.look()
        r["idle_pct"] = round((c1 - c0) / (time.time() - t0) * 100, 1); r["mb"] = round(mem); r["peak_mb"] = round(b.meter.peak / 2**20)
        v1 = await b.ev(PROBE); r["after"] = [v["t"] for v in v1["videos"]]
        r["playing"] = sum(y["t"] != x["t"] and not y["err"] for x, y in zip(v0["videos"], v1["videos"])); r["total_cpu"] = round(c1, 1)
        if a.play: r["play"] = await play(b, a.play, str(out / kind / f"{name}-play.png"))
    except Exception as e: r["fault"] = f"{type(e).__name__} {e}"[:200]
    finally:
        try: await b.close()
        except Exception as e: r.setdefault("fault", repr(e)[:150])
        r["errors"] = [x[:260] for x in b.lines if re.search(r"ncaught|panicked|stopped working", x)][:8]
        if kind == "lumen": r["requests"] = sum(bool(re.match(r"net (h[23] )?[A-Z]+ https?:", x)) for x in b.lines)
    await asyncio.sleep(.5); shutil.rmtree(prof, ignore_errors=True); return r


def sites(files):
    o = {}
    for f in files:
        for l in Path(f).read_text(encoding="utf8").splitlines():
            if l.strip() and not l.startswith("#"): n, u = l.split()[:2]; o.setdefault(n, u)
    return o


async def main():
    q = argparse.ArgumentParser(); q.add_argument("--lumen", required=True); q.add_argument("--out", required=True); q.add_argument("--sites", nargs="+", default=[str(Path(__file__).with_name("survey-sites.txt"))])
    q.add_argument("--only", default=""); q.add_argument("--browsers", default="lumen,chrome"); q.add_argument("--jobs", type=int, default=2); q.add_argument("--floor-gb", type=float, default=3); q.add_argument("--play", type=float, default=0, help="seconds a film must go on")
    q.add_argument("--profile", default="", help="a folder every profile of Lumen starts as: with Lumen/Blocker the lists are there")
    a = q.parse_args(); os.makedirs(a.out, exist_ok=True); S = sites(a.sites); only = [x for x in a.only.split(",") if x]
    todo = asyncio.Queue(); [todo.put_nowait(x) for x in S.items() if not only or x[0] in only]; log = open(Path(a.out) / "results.jsonl", "a", encoding="utf8")
    async def work():
        while not todo.empty():
            n, u = todo.get_nowait()
            for kind in a.browsers.split(","):
                while psutil.virtual_memory().available < a.floor_gb * 2**30: await asyncio.sleep(5)
                r = await visit(kind, n, u, a); log.write(json.dumps(r, ensure_ascii=False) + "\n"); log.flush()
                t = r.get("low", {}); print(f"{n:16} {kind:8} load {r.get('load_s')} s cpu {r.get('load_cpu')} idle {r.get('idle_pct')}% {r.get('mb')} MB text {t.get('text')} img {t.get('images')} video {r.get('playing')}/{len(t.get('videos', []))} err {len(r['errors'])} {r.get('fault', '')}" + (f"\n    started {r.get('started')} {r.get('pressed')} {({k: v for k, v in (r.get('play') or {}).items() if k not in ('box', 'src', 'loop')})}" if a.play else ""), flush=True)
    await asyncio.gather(*[work() for _ in range(a.jobs)])


if __name__ == "__main__":
    asyncio.run(main())
