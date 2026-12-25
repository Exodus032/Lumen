#!/usr/bin/env python3
"""Serve tests/media/ over HTTP with Range support.

`python -m http.server` does not answer `Range: bytes=...`, so a progressive
MP4 there is downloaded whole. Lumen's media player needs 206 responses to
exercise its ranged loader, so this serves single byte ranges (206 +
Content-Range + Accept-Ranges) and the usual media MIME types.

    python tests/media/serve.py [--port 8137] [--root tests/media]

Serves from the directory given by --root (default: this file's directory).
"""

import argparse
import os
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


MIME = {
    ".mp4": "video/mp4",
    ".m4s": "video/iso.segment",
    ".m4a": "audio/mp4",
    ".mov": "video/quicktime",
    ".webm": "video/webm",
    ".opus": "audio/ogg",
    ".mpd": "application/dash+xml",
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".png": "image/png",
    ".bin": "application/octet-stream",
}

RANGE_RE = re.compile(r"^bytes=(\d*)-(\d*)$")


def parse_range(value, size):
    """One byte range of `size` bytes, or None when absent/unsupported."""
    if not value:
        return None
    m = RANGE_RE.match(value.strip())
    if not m:
        return None
    first, last = m.group(1), m.group(2)
    if first == "":
        if last == "":
            return None
        # Suffix range: the last `last` bytes.
        length = int(last)
        if length <= 0:
            return None
        start = max(0, size - length)
        return start, size - 1
    start = int(first)
    end = size - 1 if last == "" else min(int(last), size - 1)
    if start > end or start >= size:
        return "unsatisfiable"
    return start, end


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    root = "."

    def log_message(self, fmt, *args):
        sys.stderr.write("%s %s\n" % (self.address_string(), fmt % args))

    def translate(self):
        path = self.path.split("?", 1)[0].split("#", 1)[0]
        if path == "/":
            path = "/index.html"
        # Reject traversal; resolve inside the root.
        parts = [p for p in path.split("/") if p not in ("", ".")]
        if any(p == ".." for p in parts):
            return None
        full = os.path.join(self.root, *parts)
        full = os.path.abspath(full)
        if not full.startswith(os.path.abspath(self.root) + os.sep):
            return None
        return full

    def send_file(self, with_body):
        full = self.translate()
        if full is None or not os.path.isfile(full):
            self.send_error(404)
            return
        size = os.path.getsize(full)
        ctype = MIME.get(os.path.splitext(full)[1].lower(), "application/octet-stream")
        rng = parse_range(self.headers.get("Range"), size)
        if rng == "unsatisfiable":
            self.send_response(416)
            self.send_header("Content-Range", "bytes */%d" % size)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if rng is None:
            start, end = 0, size - 1
            self.send_response(200)
            self.send_header("Content-Length", str(size))
        else:
            start, end = rng
            self.send_response(206)
            self.send_header("Content-Range", "bytes %d-%d/%d" % (start, end, size))
            self.send_header("Content-Length", str(end - start + 1))
        self.send_header("Content-Type", ctype)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        if not with_body:
            return
        with open(full, "rb") as f:
            f.seek(start)
            remaining = end - start + 1
            while remaining > 0:
                chunk = f.read(min(64 * 1024, remaining))
                if not chunk:
                    break
                self.wfile.write(chunk)
                remaining -= len(chunk)

    def do_GET(self):
        self.send_file(True)

    def do_HEAD(self):
        self.send_file(False)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", type=int, default=8137)
    ap.add_argument("--bind", default="127.0.0.1")
    ap.add_argument("--root", default=os.path.dirname(os.path.abspath(__file__)))
    args = ap.parse_args()
    Handler.root = os.path.abspath(args.root)
    server = ThreadingHTTPServer((args.bind, args.port), Handler)
    print("serving %s at http://%s:%d/" % (Handler.root, args.bind, args.port))
    sys.stdout.flush()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
