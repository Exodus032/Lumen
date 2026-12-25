"""Pages for the window scenarios: two origins (127.0.0.1 and localhost), any
response header by query (`?coop=…&csp=…`), and a log each scenario posts to.

    python tests/popups/windows/serve.py --port 8790
"""

import argparse
import json
import pathlib
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

HERE = pathlib.Path(__file__).resolve().parent
HEADERS = {"coop": "Cross-Origin-Opener-Policy", "coep": "Cross-Origin-Embedder-Policy", "csp": "Content-Security-Policy",
           "rp": "Referrer-Policy"}
LOGS = {}
NEED = []
READY = threading.Condition()


class Page(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def reply(self, body, kind="text/html; charset=utf-8", status=200, headers=()):
        body = body if isinstance(body, bytes) else body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        text = self.rfile.read(int(self.headers["Content-Length"])).decode()
        if self.path == "/need":
            NEED.append(int(text))
            return self.reply("ok", headers=[("Access-Control-Allow-Origin", "*")])
        with READY:
            LOGS[urlsplit(self.path).query] = json.loads(text)
            READY.notify_all()
        self.reply("ok", headers=[("Access-Control-Allow-Origin", "*")])

    def do_GET(self):
        url = urlsplit(self.path)
        query = {k: v[0] for k, v in parse_qs(url.query).items()}
        time.sleep(int(query.get("slow", 0)) / 1000)
        headers = [(name, query[key]) for key, name in HEADERS.items() if key in query]
        if url.path == "/needed":
            self.reply(json.dumps(NEED.pop(0) if NEED else None), "application/json")
        elif url.path == "/log":
            with READY:
                READY.wait_for(lambda: url.query in LOGS, 0.1)
                self.reply(json.dumps(LOGS.pop(url.query, None)), "application/json")
        elif url.path == "/headers":
            self.reply(json.dumps({k.lower(): v for k, v in self.headers.items()}), "application/json",
                       headers=[("Access-Control-Allow-Origin", "*")])
        elif url.path == "/redirect":
            self.reply("", status=302, headers=[("Location", query["to"])])
        elif (HERE / url.path[1:]).is_file():
            kind = "text/javascript" if url.path.endswith(".js") else "text/html; charset=utf-8"
            self.reply((HERE / url.path[1:]).read_bytes(), kind, headers=headers)
        else:
            self.reply("none", status=404)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", type=int, default=8790)
    ThreadingHTTPServer(("127.0.0.1", ap.parse_args().port), Page).serve_forever()


if __name__ == "__main__":
    main()
