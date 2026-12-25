"""Compare Lumen's web interfaces with headless Chromium's.

    python tests/interfaces/diff.py --lumen <lumen.exe> --chromium <chrome-headless-shell.exe> \
        --work <scratch dir> [names|members|xpath|xml|urlpattern|trusted|trusted-open|violations|interfaces ...]

Every `<case>.js` next to this file defines `run()`, returning an array of
`[label, value]` pairs (or a promise of one). It runs in a page of a local
server in both browsers (own throwaway profiles) and the values are compared.
`names` instead lists the interfaces only one of the two exposes, `members`
their prototype and static members (and the window's own).
"""

import argparse
import json
import os
import pathlib
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = pathlib.Path(__file__).parent
CASES = ["reflect", "elements", "internals", "rules", "typed", "matrix", "observable", "reporting", "navigation", "vitals", "shadow", "scroll", "records", "events", "timelines", "smil", "xpath", "xml", "urlpattern", "trusted", "trusted-open", "violations", "interfaces"]
# Tables that list what each browser has, compared as sets.
LISTS = ["names", "members"]
POLICY = {"Content-Security-Policy": "require-trusted-types-for 'script'; trusted-types a b default 'allow-duplicates'"}
HEADERS = {"trusted": POLICY, "violations": POLICY, "reporting": {"Content-Security-Policy": "img-src 'none'"}, "timed": {"Server-Timing": 'db;dur=5.5;desc="a \\"b\\", c", cache;desc=hit;dur=x, , miss'}}
FIXTURE = """<!doctype html><html><head><title>case</title></head><body>
<div id="main" class="box wide"><p class="lead">Hello <b>big</b> world</p><p>second</p><!--note-->
<ul id="list"><li>one</li><li class="on">two</li><li>three</li><li>4</li></ul>
<svg id="pic" width="10" height="10"><circle r="3"></circle></svg>
<a href="/x" title="go">link</a><input id="field" value="7"><table><tr><td>10</td><td>20</td><td>-5.5</td></tr></table></div>
<div id="work"></div></body></html>"""


# What the page posted once its table was done.
done = threading.Event()
posted = []
# Lumen's lazy globals only answer lookups by name: the names Chromium listed.
known = []


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        name = self.path.split("?")[0].strip("/")
        if name == "known.js":
            body, kind = f"const KNOWN = {json.dumps(known)};".encode(), "text/javascript"
        elif name.endswith(".js") and (HERE / name).exists():
            body, kind = (HERE / name).read_bytes(), "text/javascript"
        elif name in CASES or name in LISTS:
            script = f'<script src="/known.js"></script><script src="/harness.js"></script><script src="/{name.removesuffix("-open")}.js"></script><script src="/start.js"></script>'
            body, kind = FIXTURE.replace("</body>", script + "</body>").encode(), "text/html; charset=utf-8"
        elif name == "timed":
            body, kind = b"timed response", "text/plain; charset=utf-8"
        else:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        if kind.startswith("text/html") or name == "timed":
            for k, v in HEADERS.get(name, {}).items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        posted.append(self.rfile.read(int(self.headers.get("Content-Length", 0))).decode())
        self.send_response(204)
        self.end_headers()
        done.set()

    def handle(self):
        try:
            super().handle()
        except ConnectionError:
            pass  # (A browser killed with connections open.)

    def log_message(self, *_):
        pass


def chromium(exe, url, work):
    done.clear()
    posted.clear()
    p = subprocess.Popen(
        [exe, "--headless", "--disable-gpu", "--no-first-run", f"--user-data-dir={work / 'chromium-profile'}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        if not done.wait(60):
            raise SystemExit(f"chromium gave no result for {url}")
        return json.loads(bytes.fromhex(posted[-1]).decode("utf-8"))
    finally:
        p.kill()
        p.wait()


def lumen(exe, url, work):
    profile = str(work / "lumen-profile")
    os.makedirs(profile, exist_ok=True)
    env = dict(os.environ, APPDATA=profile, LOCALAPPDATA=profile, LUMEN_AUTOMATION="1")
    p = subprocess.Popen([exe, "--headless", "--position=1940,20", url], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                         stderr=subprocess.PIPE, env=env, text=True, encoding="utf-8", errors="replace")
    kill = threading.Timer(90, p.kill)
    kill.start()
    try:
        def ask(cmd, prefix):
            p.stdin.write(cmd + "\n")
            p.stdin.flush()
            for line in p.stderr:
                if line.startswith(prefix):
                    return line[len(prefix):].strip()
            raise SystemExit("lumen exited")

        ask("wait-load", "lumen-wait-load:")
        for _ in range(60):
            got = json.loads(ask("eval document.documentElement.getAttribute('data-result')", "lumen-eval:"))
            if got:
                return json.loads(bytes.fromhex(got).decode("utf-8"))
            time.sleep(0.25)
        raise SystemExit(f"lumen gave no result for {url}")
    finally:
        kill.cancel()
        try:
            p.stdin.write("quit\n")
            p.stdin.flush()
            p.wait(5)
        except (OSError, subprocess.TimeoutExpired):
            p.kill()


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    a = argparse.ArgumentParser()
    a.add_argument("--lumen", required=True)
    a.add_argument("--chromium", required=True)
    a.add_argument("--work", required=True, type=pathlib.Path)
    a.add_argument("case", nargs="*", default=["names", *CASES])
    a.add_argument("--record", action="store_true", help="write the rows both agree on to expected/<case>.json (crates/shell/tests/web_interfaces.rs)")
    a = a.parse_args()
    a.work = a.work.resolve()
    a.work.mkdir(parents=True, exist_ok=True)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    bad = 0
    for case in a.case:
        url = f"http://127.0.0.1:{server.server_port}/{case}"
        want = chromium(a.chromium, url, a.work)
        known[:] = [n for n, _ in want] if case in LISTS else []
        got = lumen(a.lumen, url, a.work)
        if a.record:
            agreed = [w for w, g in zip(want, got) if w == g]
            (HERE / "expected").mkdir(exist_ok=True)
            (HERE / "expected" / f"{case}.json").write_text(json.dumps(agreed, indent=0), encoding="utf-8", newline="\n")
        (a.work / f"{case}.json").write_text(json.dumps({"chromium": want, "lumen": got}, indent=1), encoding="utf-8")
        if case in LISTS:
            w, g = {n for n, _ in want}, {n for n, _ in got}
            print(f"{case}: Chromium {len(w)}, Lumen {len(g)}, shared {len(w & g)}, missing {len(w - g)}, only in Lumen {len(g - w)}")
            print("  missing:", " ".join(sorted(w - g)))
            print("  only in Lumen:", " ".join(sorted(g - w)))
            continue
        w, g = dict(want), dict(got)
        diff = [k for k in w if w[k] != g.get(k)]
        bad += len(diff)
        print(f"{case}: {len(w) - len(diff)}/{len(w)} equal")
        for k in diff:
            print(f"  {k}\n    chromium {json.dumps(w[k], ensure_ascii=False)}\n    lumen    {json.dumps(g.get(k), ensure_ascii=False)}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
