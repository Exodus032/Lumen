"""Signalling server for WebRTC checks between browsers.

    python tests/webrtc/signal.py [--port 8139]

Open `call.html?room=R&role=offer&test=data` in one browser and `role=answer`
in the other. Messages are kept per room and side; `GET /poll?room=R&to=answer`
waits for the next one, `POST /send?room=R&to=answer` queues one, and
`POST /result?room=R&role=offer` stores a page's report for `GET /results?room=R`.
"""

import argparse
import json
import pathlib
import queue
import threading
from collections import defaultdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

HERE = pathlib.Path(__file__).parent
queues = defaultdict(queue.Queue)
results = defaultdict(dict)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, body, kind="application/json", status=200):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def query(self):
        url = urlsplit(self.path)
        return url.path, {k: v[0] for k, v in parse_qs(url.query).items()}

    def do_GET(self):
        path, q = self.query()
        if path == "/poll":
            try:
                self.reply(queues[q["room"], q["to"]].get(timeout=10))
            except queue.Empty:
                self.reply(b"null")
        elif path == "/results":
            self.reply(json.dumps(results[q["room"]]).encode())
        elif path in ("/call.html", "/call.js"):
            kind = "text/html" if path.endswith("html") else "text/javascript"
            self.reply((HERE / path[1:]).read_bytes(), kind + "; charset=utf-8")
        else:
            self.reply(b"", status=404)

    def do_POST(self):
        path, q = self.query()
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if path == "/send":
            queues[q["room"], q["to"]].put(body)
        elif path == "/result":
            results[q["room"]][q["role"]] = json.loads(body)
        self.reply(b"null")


def serve(port):
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.daemon_threads = True
    return server


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=8139)
    serve(parser.parse_args().port).serve_forever()
