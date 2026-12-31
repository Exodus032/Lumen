"""Run the WebGL conformance suite of Khronos in Lumen, once with the software
and once with the graphics card, and compare.

    git clone --depth 1 --filter=blob:none --sparse https://github.com/KhronosGroup/WebGL.git WEBGL
    cd WEBGL && git sparse-checkout set sdk/tests/conformance sdk/tests/conformance2 sdk/tests/js sdk/tests/resources
    python tests/webgl/run.py run --suite WEBGL --exe lumen.exe --out OUT --to soft
    python tests/webgl/run.py run --suite WEBGL --exe lumen.exe --out OUT --to card --card
    python tests/webgl/run.py compare --out OUT              what the software passes and the card does not
    ... run --only conformance/glsl conformance2/textures    these only; --again: also what is done already

OUT/<to>.jsonl has a line per page: checks passed and failed, the first
failures, seconds. A run goes on where the last one stopped."""
import argparse
import http.server
import importlib.util
import json
import os
import pathlib
import threading
import time

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("wpt_run", HERE.parent / "wpt/run.py")
wpt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wpt)

PORT = 8730
# (Some pages look at 200 MB of pixels one by one.)
wpt.PATIENCE = 240
BASE = f"http://webgl.localhost:{PORT}/sdk/tests/"
# The pages tell the page around them how it went: here, themselves.
HARNESS = b"""<script>window.webglTestHarness={ok:0,bad:0,why:[],done:0,
reportResults(u,ok,m,skipped){if(skipped||ok)this.ok++;else{this.bad++;if(this.why.length<6)this.why.push(String(m).slice(0,300))}},
notifyFinished(){this.done=1}};addEventListener('error',e=>{webglTestHarness.why.push('error: '+e.message)});</script>"""


def tests(suite):
    root = suite / "sdk/tests"

    def walk(listing, version):
        for line in listing.read_text(encoding="utf-8").splitlines():
            words = line.split("//")[0].split("#")[0].split()
            mine = version
            while words and words[0].startswith("--"):
                flag = words.pop(0)
                if flag == "--min-version":
                    mine = max(mine, int(words.pop(0)[0]))
                elif flag == "--max-version":
                    words.pop(0)
            if not words:
                continue
            path = listing.parent / words[0]
            if words[0].endswith(".txt"):
                if path.exists():
                    yield from walk(path, mine)
            else:
                yield path.relative_to(root).as_posix() + (f"?webglVersion={mine}" if mine > 1 else "")

    return list(dict.fromkeys([*walk(root / "conformance/00_test_list.txt", 1), *walk(root / "conformance2/00_test_list.txt", 2)]))


def serve(suite):
    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a):
            super().__init__(*a, directory=str(suite))

        def log_message(self, *a):
            pass

        def do_GET(self):
            path = pathlib.Path(self.translate_path(self.path))
            if path.suffix != ".html" or not path.is_file():
                return super().do_GET()
            body = path.read_bytes()
            at = body.lower().find(b"<html")
            body = body[:max(at, 0)] + HARNESS + body[max(at, 0):]
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()


def one(browser, url, patience):
    browser.open(BASE + url)
    start = time.monotonic()
    here = "/sdk/tests/" + url.split("?")[0]
    js = f"window.__left||location.pathname!=={json.dumps(here)}||!window.webglTestHarness?0:JSON.stringify(webglTestHarness)"
    last, since = None, start
    while time.monotonic() - since < patience and time.monotonic() - start < 6 * patience:
        got = browser.poll(js)
        got = json.loads(got) if isinstance(got, str) else got
        if got and got["done"]:
            return {"ok": got["ok"], "bad": got["bad"], "why": got["why"], "s": round(time.monotonic() - start, 1)}
        if got != last:
            last, since = got, time.monotonic()
        time.sleep(0.05)
    last = last or {"ok": 0, "bad": 0, "why": []}
    return {"ok": last["ok"], "bad": last["bad"], "why": [*last["why"], "never ends"], "s": round(time.monotonic() - start, 1), "hangs": 1}


def run(a):
    os.environ["LUMEN_WEBGL_HARDWARE"] = "1" if a.card else "0"
    serve(a.suite)
    wpt.BASE = f"http://webgl.localhost:{PORT}"
    blank = a.suite / "common/blank.html"
    blank.parent.mkdir(exist_ok=True)
    blank.write_text("<!doctype html>", encoding="utf-8")
    to = a.out / f"{a.to}.jsonl"
    done = wpt.load(to)
    todo = [t for t in tests(a.suite) if wpt.within("/" + t, a.only) and (a.again or t not in done)]
    if a.passed_by:
        other = wpt.load(a.out / f"{a.passed_by}.jsonl")
        todo = [t for t in todo if passes(other.get(t))]
    browser, used, start = None, 0, time.monotonic()
    folder = a.out / f"work-{a.to}"
    folder.mkdir(parents=True, exist_ok=True)
    with open(to, "a", encoding="utf-8", newline="\n") as out:
        for i, url in enumerate(todo):
            if a.minutes and time.monotonic() - start > 60 * a.minutes:
                break
            try:
                if browser is None or used >= 40 or not browser.alive():
                    if browser:
                        browser.quit()
                    browser, used = wpt.Lumen(a.exe, folder), 0
                used += 1
                r = one(browser, url, a.patience)
                if r.get("hangs"):
                    used = 40
            except Exception as e:  # noqa: BLE001 (a socket or a process in any state)
                r = {"ok": 0, "bad": 0, "why": [f"{type(e).__name__} {e} {getattr(browser, 'panic', '')}"[:300]], "hangs": 1}
                if browser:
                    browser.quit()
                browser = None
            out.write(json.dumps({"url": url, **r}) + "\n")
            out.flush()
            if i % 50 == 49:
                print(f"{i + 1}/{len(todo)} {time.monotonic() - start:.0f} s", flush=True)
    if browser:
        browser.quit()
    last = wpt.load(to)
    to.write_text("".join(json.dumps(r) + "\n" for r in last.values()), encoding="utf-8", newline="\n")
    print(sum(passes(r) for r in last.values()), "of", len(last), "pages pass")


def passes(r):
    return bool(r) and r["ok"] > 0 and not r["bad"] and not r.get("hangs")


def compare(a):
    soft, card = wpt.load(a.out / "soft.jsonl"), wpt.load(a.out / "card.jsonl")
    both = [u for u in soft if u in card]
    lost = [u for u in both if passes(soft[u]) and not passes(card[u])]
    won = [u for u in both if not passes(soft[u]) and passes(card[u])]
    for name, r in (("software", soft), ("card", card)):
        print(f"{name}: {sum(passes(r[u]) for u in both)} of {len(both)} pages, {sum(r[u]['ok'] for u in both)} checks, {sum(r[u].get('s', 0) for u in both):.0f} s")
    print(f"only the card: {len(won)}; only the software: {len(lost)}")
    for u in lost:
        print(u, card[u]["ok"], card[u]["bad"], *card[u]["why"][:a.why], sep="\n    ")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["run", "compare"])
    p.add_argument("--suite", type=pathlib.Path)
    p.add_argument("--exe")
    p.add_argument("--out", type=pathlib.Path, required=True)
    p.add_argument("--to", default="soft")
    p.add_argument("--card", action="store_true")
    p.add_argument("--only", nargs="*", default=[])
    p.add_argument("--again", action="store_true")
    p.add_argument("--passed-by", help="only pages that passed there")
    p.add_argument("--patience", type=float, default=20)
    p.add_argument("--minutes", type=float, default=0)
    p.add_argument("--why", type=int, default=2)
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    {"run": run, "compare": compare}[a.what](a)


if __name__ == "__main__":
    main()
