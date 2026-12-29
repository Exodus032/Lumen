"""Run web-platform-tests in Lumen and in a Chromium and compare.

    git clone --depth 1 --filter=blob:none --sparse https://github.com/web-platform-tests/wpt.git WPT
    cd WPT && git sparse-checkout set --no-cone ...            (the folders are in folders.txt)
    python tests/wpt/run.py manifest --wpt WPT --out OUT       which tests there are
    python tests/wpt/server.py WPT                             leave it running
    python tests/wpt/run.py run --browser chromium --exe chrome-headless-shell.exe --out OUT
    python tests/wpt/run.py run --browser lumen --exe lumen.exe --out OUT [--jobs 6] [--only css/css-flexbox ...]
    python tests/wpt/run.py table --out OUT [--before OLD]     folder by folder
    python tests/wpt/run.py failures --out OUT [--only ...]    what Chromium passes and Lumen does not
    python tests/wpt/run.py check --exe lumen.exe --out OUT    the tests of chosen.txt still pass

Only what Chromium passes counts. testharness tests hand over their results
(`report.js`), reftests are pictures of the test and of its reference in the
same browser. OUT/<browser>.jsonl has a line per test; a run goes on where the
last one stopped, `--again` repeats the tests it names. Tests that need other
hosts, HTTPS or HTTP/2 servers are left out."""
import argparse
import collections
import io
import json
import os
import pathlib
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from urllib.parse import unquote

import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "popups"))
import run as popups  # noqa: E402

BASE = "http://web-platform.localhost:8710"
VIEW = (800, 600)
LEFT_OUT = re.compile(r"\.h2\.|shadowrealm|audioworklet|test262|serviceworker|service-worker|webtransport|websocket-h3|-manual\.")
# Seconds a page may keep Lumen from answering.
PATIENCE = 60
IDLE = getattr(subprocess, "IDLE_PRIORITY_CLASS", 0)

# What to wait for before the picture of a reftest is taken.
READY = """(()=>{if(location.href==='about:blank'||window.__left)return 0;if(window.__ready!==undefined)return window.__ready;
if(document.readyState!=='complete')return 0;window.__ready=0;const root=document.documentElement;
const frames=(n,f)=>n?requestAnimationFrame(()=>frames(n-1,f)):f();
const go=()=>frames(2,()=>{if(root&&root.classList&&root.classList.contains('reftest-wait')){const o=new MutationObserver(()=>{if(!root.classList.contains('reftest-wait')){o.disconnect();frames(2,()=>window.__ready=1)}});o.observe(root,{attributes:true,attributeFilter:['class']});root.dispatchEvent(new Event('TestRendered',{bubbles:true}))}else window.__ready=1});
document.fonts?document.fonts.ready.then(go,go):go();return 0})()"""


class Gone(Exception):
    """The browser ended or does not answer."""


class Chromium(popups.Chromium):
    def __init__(self, exe, work):
        profile = work / "profile"
        shutil.rmtree(profile, ignore_errors=True)
        self.p = subprocess.Popen(
            [exe, "--headless", "--disable-gpu", "--no-first-run", "--mute-audio", "--hide-scrollbars", "--disable-popup-blocking", "--force-color-profile=srgb",
             "--autoplay-policy=no-user-gesture-required", f"--user-data-dir={profile}", "--remote-debugging-port=0", "about:blank"],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace", creationflags=IDLE)
        for line in self.p.stderr:
            if m := re.search(r"DevTools listening on ws://([\d.]+:\d+)", line):
                self.http = f"http://{m[1]}"
                break
        threading.Thread(target=lambda: [None for _ in self.p.stderr], daemon=True).start()
        self.id = 0
        self.target = None
        self.fresh()

    def fresh(self):
        """A tab of its own for each test: nothing of the last one is left."""
        req = popups.urllib.request.Request(f"{self.http}/json/new?about:blank", method="PUT")
        new = json.load(popups.urllib.request.urlopen(req))
        for t in json.load(popups.urllib.request.urlopen(f"{self.http}/json")):
            if t["id"] != new["id"]:
                popups.urllib.request.urlopen(f"{self.http}/json/close/{t['id']}").read()
        self.target = new
        self.ws = popups.Socket(new["webSocketDebuggerUrl"])
        self.ws.s.settimeout(20)
        self.buttons, self.at = 0, (0, 0)
        self.call("Page.enable")
        self.call("Emulation.setDeviceMetricsOverride", width=VIEW[0], height=VIEW[1], deviceScaleFactor=1, mobile=False)
        self.call("Emulation.setFocusEmulationEnabled", enabled=True)

    def open(self, url):
        self.fresh()
        self.call("Page.navigate", url=url)

    def poll(self, js):
        r = self.call("Runtime.evaluate", expression=js, returnByValue=True)
        return None if "exceptionDetails" in r else r["result"].get("value")

    def picture(self):
        data = popups.base64.b64decode(self.call("Page.captureScreenshot", format="png")["data"])
        return np.asarray(Image.open(io.BytesIO(data)).convert("RGB"))

    def alive(self):
        return self.p.poll() is None


class Lumen(popups.Lumen):
    def __init__(self, exe, work):
        super().__init__(exe, work)
        self.shot = work / "shot.png"
        popups.SIZE = VIEW
        try:
            super().open(BASE + "/common/blank.html")
        except BaseException:
            self.quit()
            raise
        self.top = None

    def ask(self, cmd, prefix):
        try:
            self.send(cmd)
            while True:
                line = self.lines.get(timeout=PATIENCE)
                if line is None:
                    raise Gone("ended")
                if "panicked at" in line:
                    self.panic = line.strip()
                if line.startswith(prefix):
                    return line[len(prefix):].strip()
        except (OSError, queue.Empty) as e:
            raise Gone(type(e).__name__) from e

    def open(self, url):
        self.panic = ""
        self.send("move 0 0")
        self.ask(f"eval (window.__left=1,location.href={json.dumps(url)},1)", "lumen-eval:")

    def poll(self, js):
        got = self.ask("eval " + js.replace("\n", " "), "lumen-eval:")
        try:
            return json.loads(got)
        except ValueError:
            return None

    def picture(self):
        self.ask(f"capture {self.shot}", "lumen-capture:")
        img = np.asarray(Image.open(self.shot).convert("RGB"))
        return img[img.shape[0] - VIEW[1]:, :VIEW[0]]

    def alive(self):
        return self.p.poll() is None


def act(browser, steps):
    """The steps of `driver.js` as real input."""
    held = []
    for step in steps:
        kind, *a = step
        if kind == "move":
            browser.move(*a)
        elif kind in ("down", "up"):
            x, y, button = a
            if button == 0:
                getattr(browser, kind)(x, y)
            elif button == 2:
                if kind == "up":
                    browser.rclick(x, y)
            else:
                return "no such button"
        elif kind == "keydown":
            if a[0] in ("Shift", "Ctrl", "Alt", "Meta"):
                held.append(a[0])
            else:
                browser.key("+".join([*held, a[0]]))
        elif kind == "keyup":
            if a[0] in held:
                held.remove(a[0])
        elif kind == "wheel":
            browser.wheel(a[0], a[1], a[3])
        elif kind == "pause":
            time.sleep(min(a[0], 3000) / 1000)
    return ""


def same_page(at, url):
    """Whether `at` is the test `url` (which may give itself a query)."""
    (path, _, query), (want, _, wanted) = at.partition("?"), url.split("#")[0].partition("?")
    return unquote(path) == unquote(want) and (not wanted or unquote(query) == unquote(wanted))


def harness(browser, test):
    browser.open(BASE + test["url"])
    end = time.monotonic() + (60 if test.get("long") else 10) + 6
    pause = 0.01
    while time.monotonic() < end:
        got = browser.poll("window.__left?0:window.__wpt||(window.__td&&__td.list.length?__td.take():0)")
        if isinstance(got, str) and got.startswith("{"):
            r = json.loads(got)
            if not same_page(r["u"], test["url"]):  # still the one before
                time.sleep(pause)
                continue
            return {"s": r["s"], "m": r["m"], "t": r["t"]}
        if isinstance(got, str) and got.startswith("["):
            for number, steps in json.loads(got):
                error = act(browser, steps)
                browser.poll(f"window.__td?(setTimeout(()=>__td.done({number},{json.dumps(error)}),30),1):0")
            continue
        time.sleep(pause)
        pause = min(pause * 1.3, 0.06)
    return {"s": 2, "m": "no result", "t": []}


def picture(browser, url, seen):
    if url in seen:
        return seen[url]
    browser.open(BASE + url if url.startswith("/") else url)
    end = time.monotonic() + 12
    here = f"location.pathname===new URL({json.dumps(url)},location).pathname?{READY}:0" if url.startswith("/") else READY
    while browser.poll(here) != 1:
        if time.monotonic() > end:
            return None
        time.sleep(0.01)
    got = browser.picture()
    if len(seen) > 60:
        seen.pop(next(iter(seen)))
    return got


def reftest(browser, test, seen):
    mine = picture(browser, test["url"], {})
    if mine is None:
        return {"s": 2, "m": "never ready", "t": []}
    same, worst = [], (0, 0)
    for ref, relation in test["refs"]:
        other = seen[ref] = picture(browser, ref, seen)
        if other is None:
            return {"s": 2, "m": "reference never ready", "t": []}
        if other.shape != mine.shape:
            return {"s": 1, "m": f"sizes {mine.shape} {other.shape}", "t": []}
        off = np.abs(mine.astype(np.int16) - other).max(2)
        worst = (int(off.max()), int(np.count_nonzero(off)))
        (low, most), (few, many) = next((f[1] for f in test.get("fuzzy", []) if f[0] is None or f[0][1] in (ref, None)), ((0, 0), (0, 0)))
        equal = worst == (0, 0) if low == few == most == many == 0 else worst[0] <= most and worst[1] <= many
        same.append((relation, equal))
    match = [e for r, e in same if r == "=="]
    ok = (not match or any(match)) and all(not e for r, e in same if r == "!=")
    return {"s": 0, "m": "" if ok else f"off by {worst[0]} at {worst[1]} px", "t": [["", 0 if ok else 1, ""]]}


def within(path, folders):
    return not folders or any(path.startswith(("/" + f.strip("/") + "/", "/" + f.strip("/"))) for f in folders)


def manifest(a):
    subprocess.run([sys.executable, "-c", (
        "import sys,os;W=os.path.abspath(sys.argv[1]);sys.path.insert(0,W+'/tools');import localpaths;from manifest import manifest;"
        "manifest.load_and_update(W,sys.argv[2],'/',update=True,rebuild=True,parallel=True)"), a.wpt, str(a.out / "MANIFEST.json")], check=True)
    items = json.loads((a.out / "MANIFEST.json").read_text(encoding="utf-8"))["items"]
    folders = [l.split("#")[0].strip() for l in (HERE / "folders.txt").read_text(encoding="utf-8").splitlines()]
    folders = [f for f in folders if f]

    def leaves(tree, path=""):
        for name, v in tree.items():
            if isinstance(v, dict):
                yield from leaves(v, f"{path}/{name}")
            else:
                yield f"{path}/{name}", v[1:]

    count = 0
    with open(a.out / "tests.jsonl", "w", encoding="utf-8", newline="\n") as out:
        for kind in ("testharness", "reftest"):
            for path, entries in leaves(items[kind]):
                if not within(path, folders) or LEFT_OUT.search(path):
                    continue
                for e in entries:
                    url, extra = "/" + e[0].lstrip("/") if e[0] else path, e[-1]
                    if LEFT_OUT.search(url) or extra.get("viewport_size") or extra.get("dpi") or extra.get("jsshell"):
                        continue
                    t = {"url": url, "kind": kind}
                    if extra.get("timeout") == "long":
                        t["long"] = 1
                    if kind == "reftest":
                        t["refs"] = e[1]
                        if extra.get("fuzzy"):
                            t["fuzzy"] = extra["fuzzy"]
                    out.write(json.dumps(t) + "\n")
                    count += 1
    print(count, "tests")


def load(path):
    out = {}
    if path.exists():
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                r = json.loads(line)
                out[r["url"]] = r
            except ValueError:
                pass  # (the last line of a run that was stopped)
    return out


def tests_of(a):
    every = load(a.out / "tests.jsonl").values()
    return [t for t in every if within(t["url"], a.only)]


def run(a, tests=None, to=None):
    to = to or a.out / f"{a.browser}.jsonl"
    done = load(to)
    if tests is None:
        tests = tests_of(a)
        if a.failed:
            other = load(a.out / "chromium.jsonl")
            tests = [t for t in tests if lost(other.get(t["url"]), done.get(t["url"]))]
        elif not a.again:
            tests = [t for t in tests if t["url"] not in done]
        if a.browser == "lumen":  # nothing to learn from the others
            other = load(a.out / "chromium.jsonl")
            tests = [t for t in tests if passed(other.get(t["url"]))]
    waiting = queue.Queue()
    # Neighbours share references: whole runs of them go to one browser.
    for i in range(0, len(tests), 12):
        waiting.put(tests[i:i + 12])
    lock, start, count = threading.Lock(), time.monotonic(), [0]
    out = open(to, "a", encoding="utf-8", newline="\n")

    def work(k):
        folder = a.out / f"work-{a.browser}-{k}"
        folder.mkdir(parents=True, exist_ok=True)
        browser, seen, used = None, {}, 0
        while True:
            try:
                part = waiting.get_nowait()
            except queue.Empty:
                break
            for test in part:
                result = None
                for attempt in range(2):
                    try:
                        if browser is None or used >= a.each or not browser.alive():
                            if browser:
                                browser.quit()
                            browser, used = (Chromium if a.browser == "chromium" else Lumen)(a.exe, folder), 0
                            seen.clear()
                        used += 1
                        result = harness(browser, test) if test["kind"] == "testharness" else reftest(browser, test, seen)
                        if result["s"] == 2 and not result["t"]:
                            used = a.each  # (whatever it still does)
                        break
                    except Exception as e:  # noqa: BLE001 (a socket or a process in any state)
                        result = {"s": 3, "m": f"{type(e).__name__} {e} {getattr(browser, 'panic', '')}"[:300], "t": []}
                        if browser:
                            browser.quit()
                        browser = None
                with lock:
                    out.write(json.dumps({"url": test["url"], **result}, ensure_ascii=True) + "\n")
                    out.flush()
                    count[0] += 1
                    if count[0] % 250 == 0:
                        print(f"{count[0]}/{len(tests)} {time.monotonic() - start:.0f} s", flush=True)
        if browser:
            browser.quit()

    threads = [threading.Thread(target=work, args=(k,)) for k in range(a.jobs)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    out.close()
    # One line per test.
    last = load(to)
    to.write_text("".join(json.dumps(r) + "\n" for r in last.values()), encoding="utf-8", newline="\n")
    print(f"{len(tests)} tests in {time.monotonic() - start:.0f} s")


def passed(result):
    """The names of the subtests that pass ("" for a reftest)."""
    return {t[0] for t in result["t"] if t[1] == 0} if result else set()


def lost(want, got):
    return passed(want) - passed(got)


def folder_of(url):
    parts = url.strip("/").split("/")
    deep = parts[0] in ("css", "html", "fetch", "mathml", "svg") or parts[0] == "dom"
    return "/".join(parts[:2] if deep and len(parts) > 2 else parts[:1])


def table(a):
    want, got = load(a.out / "chromium.jsonl"), load(a.out / "lumen.jsonl")
    old = load(a.before) if a.before else {}
    rows = collections.defaultdict(lambda: [0] * 6)
    for url, w in want.items():
        p = passed(w)
        if not p or not within(url, a.only):
            continue
        r = rows[folder_of(url)]
        g, o = passed(got.get(url)), passed(old.get(url))
        for i, n in enumerate((1, p <= g, len(p), len(p & g), p <= o, len(p & o))):
            r[i] += n
    total = [sum(r[i] for r in rows.values()) for i in range(6)]
    print(f"{'folder':34}{'tests':>7}{'whole':>7}{'subtests':>10}{'Lumen':>8}{'':>7}" + (f"{'before':>8}" if old else ""))
    for name, r in [*sorted(rows.items()), ("total", total)]:
        print(f"{name:34}{r[0]:7}{r[1]:7}{r[2]:10}{r[3]:8}{r[3] / max(1, r[2]):7.1%}" + (f"{r[5]:8}{r[5] / max(1, r[2]):7.1%}" if old else ""))


def failures(a):
    want, got = load(a.out / "chromium.jsonl"), load(a.out / "lumen.jsonl")
    rows = []
    for url, w in want.items():
        if within(url, a.only) and (names := lost(w, got.get(url))):
            rows.append((len(names), url, got.get(url), names))
    rows.sort(key=lambda r: (-r[0], r[1]))
    for n, url, g, names in rows[:a.top]:
        why = [t for t in (g or {}).get("t", []) if t[0] in names]
        text = why[0][2] if why else (g or {}).get("m", "not run")
        print(f"{n:5} {url}  [{(g or {}).get('s')}] {text[:150]!r}")
        for t in why[1:a.more + 1] if a.more else []:
            print(f"        {t[0][:90]!r}: {t[2][:150]!r}")


def causes(a):
    """Failing subtests by what the message says, names and numbers left out."""
    want, got = load(a.out / "chromium.jsonl"), load(a.out / "lumen.jsonl")
    groups = collections.defaultdict(lambda: [0, collections.Counter()])
    for url, w in want.items():
        if not within(url, a.only):
            continue
        names, g = lost(w, got.get(url)), got.get(url)
        if not names:
            continue
        found = {t[0]: t[2] for t in (g or {}).get("t", [])}
        for n in names:
            text = found.get(n, f"[{(g or {}).get('s')}] {(g or {}).get('m', 'not run')}")
            key = re.sub(r"\d+(\.\d+)?", "#", re.sub(r'"[^"]*"', '"…"', text))[:140]
            groups[key][0] += 1
            groups[key][1][url] += 1
    for key, (n, urls) in sorted(groups.items(), key=lambda g: -g[1][0])[:a.top]:
        print(f"{n:6} {len(urls):5} {key!r}  {', '.join(u for u, _ in urls.most_common(3))}")


def choose(a):
    """chosen.txt: tests Lumen passes whole, an even sample of each folder."""
    want, got = load(a.out / "chromium.jsonl"), load(a.out / "lumen.jsonl")
    folders = collections.defaultdict(list)
    for url, w in want.items():
        if (p := passed(w)) and p <= passed(got.get(url)):
            folders[url.rsplit("/", 1)[0]].append(url)
    out = []
    for urls in folders.values():
        out += urls[::max(1, len(urls) // 4)][:4]
    (HERE / "chosen.txt").write_text("\n".join(sorted(out)) + "\n", encoding="utf-8", newline="\n")
    print(len(out), "tests chosen")


def check(a):
    a.browser, to = "lumen", a.out / "check.jsonl"
    to.unlink(missing_ok=True)
    chosen = set((HERE / "chosen.txt").read_text(encoding="utf-8").split())
    run(a, [t for t in tests_of(a) if t["url"] in chosen], to)
    want, got = load(a.out / "chromium.jsonl"), load(to)
    bad = [u for u in sorted(got) if lost(want.get(u), got[u])]
    print(*bad, f"{len(got) - len(bad)}/{len(got)} pass", sep="\n")
    return bool(bad)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=[f.__name__ for f in (manifest, run, table, failures, causes, choose, check)])
    p.add_argument("--wpt")
    p.add_argument("--out", type=pathlib.Path, required=True)
    p.add_argument("--browser", choices=["lumen", "chromium"], default="lumen")
    p.add_argument("--exe")
    p.add_argument("--jobs", type=int, default=6)
    p.add_argument("--each", type=int, default=150, help="tests per browser process")
    p.add_argument("--only", nargs="*", default=[])
    p.add_argument("--again", action="store_true")
    p.add_argument("--failed", action="store_true", help="repeat what Lumen fails")
    p.add_argument("--before", type=pathlib.Path)
    p.add_argument("--top", type=int, default=60)
    p.add_argument("--more", type=int, default=0)
    a = p.parse_args()
    a.out = a.out.resolve()
    a.out.mkdir(parents=True, exist_ok=True)
    return globals()[a.what](a)


if __name__ == "__main__":
    sys.exit(main())
