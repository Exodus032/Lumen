"""Local server of the CSP comparison (see diff.py).

`/case/<name>` is a page of cases.py with its headers. The other paths are
what those pages load; both listeners serve all of them, so `{A}` and `{B}`
are two origins. `/requests` lists what was asked for since `/reset`.
"""

import json
import pathlib
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import cases

HERE = pathlib.Path(__file__).parent
PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c63606462fe0f0001140106d6b9a6450000000049454e44ae426082"
)
log = []
lock = threading.Lock()
ports = {}


def fill(text):
    return text.replace("{A}", ports["A"]).replace("{B}", ports["B"]).replace("{WSB}", ports["B"].replace("http", "ws"))


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.answer(b"")

    def do_POST(self):
        n = int(self.headers.get("Content-Length") or 0)
        self.answer(self.rfile.read(n))

    do_OPTIONS = do_GET

    def answer(self, body):
        url = urllib.parse.urlsplit(self.path)
        q = dict(urllib.parse.parse_qsl(url.query))
        path = url.path
        origin = "A" if self.server.server_port == int(ports["A"].rsplit(":", 1)[1]) else "B"
        if path == "/reset":
            with lock:
                log.clear()
            return self.send(b"")
        if path == "/requests":
            with lock:
                return self.send(json.dumps(log).encode(), "application/json")
        if path not in ("/favicon.ico", "/h.js") and not path.startswith("/case/"):
            entry = f"{self.command} {origin}{self.path}"
            if body:
                entry += f" [{self.headers.get('Content-Type')}] {body.decode('utf-8', 'replace')}"
            with lock:
                log.append(entry)
        if path.startswith("/case/"):
            case = cases.CASES.get(path[6:])
            if not case:
                return self.send(b"", status=404)
            headers = [(k, fill(v)) for k, v in case["headers"]]
            return self.send(fill(case["html"]).encode(), "text/html; charset=utf-8", headers)
        if path == "/page":
            # A document of its own: `csp`, `html`.
            headers = [("Content-Security-Policy", q["csp"])] if "csp" in q else []
            return self.send(fill(q.get("html", "")).encode(), "text/html; charset=utf-8", headers)
        if path == "/landed":
            # Says where a targeted navigation ended up.
            script = "let n = 0; for (let w = window; w !== w.parent; w = w.parent) n++; top.postMessage(`landed in '${name}' at depth ${n}`, '*')"
            return self.send(f"<script>{script}</script>".encode(), "text/html")
        if path == "/redir":
            return self.send(b"", "text/plain", [("Location", q["to"])], int(q.get("status", 302)))
        if path == "/h.js":
            return self.send((HERE / "h.js").read_bytes(), "text/javascript")
        kinds = {
            "/js": ("text/javascript", f"log('ran {q.get('n', '')}');"),
            "/raw.js": ("text/javascript", q.get("s", "")),
            "/mod.js": ("text/javascript", f"log('module {q.get('n', '')}'); export default 1;"),
            "/css": ("text/css", f"#{q.get('n', 'x')} {{ color: rgb(1, 2, 3) }}"),
            "/raw.css": ("text/css", q.get("s", "")),
            "/text": ("text/plain", "text"),
            "/sse": ("text/event-stream", "data: x\n\n"),
            "/worker.js": ("text/javascript", q.get("s", "postMessage('up')")),
            "/font": ("font/woff2", "x"),
            "/vtt": ("text/vtt", "WEBVTT"),
            "/report": ("text/plain", ""),
            "/manifest": ("application/manifest+json", "{}"),
        }
        if path == "/img":
            return self.send(PNG, "image/png")
        if path == "/any":
            # Whatever the query says: `h` may name several headers.
            pairs = urllib.parse.parse_qsl(url.query)
            headers = [tuple(fill(v).split(": ", 1)) for k, v in pairs if k == "h"]
            body = fill(q.get("body", "")).encode()
            return self.send(body, q.get("type", "text/plain"), headers, int(q.get("status", 200)), "nocors" not in q)
        if path in kinds:
            kind, text = kinds[path]
            headers = [("Content-Security-Policy", q["csp"])] if "csp" in q else []
            return self.send(fill(text).encode(), kind, headers)
        self.send(b"", "text/plain", status=404)

    def send(self, body, kind="text/plain", headers=(), status=200, cors=True):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        if cors:
            self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Headers", "*")
        self.send_header("Cache-Control", "no-store")
        for k, v in headers:
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class Server(ThreadingHTTPServer):
    def handle_error(self, *_):
        """A browser that went away."""


def start(a=0, b=0):
    servers = [Server(("127.0.0.1", p), Handler) for p in (a, b)]
    ports["A"], ports["B"] = (f"http://127.0.0.1:{s.server_port}" for s in servers)
    for s in servers:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    return ports


if __name__ == "__main__":
    print(json.dumps(start(8181, 8182)), flush=True)
    while True:
        time.sleep(60)
