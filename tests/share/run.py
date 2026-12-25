"""Screen sharing in headless Lumen, with its made-up displays only.

    python tests/share/run.py --lumen <lumen.exe> --work <scratch dir> [--shots]

Goes through the picker (clicks too early, a choice, cancel), shares a tab, a
window and a screen, and ends shares in every way there is.

    python tests/share/run.py --lumen <lumen.exe> --work <dir> --measure 20

prints how much of one processor core a shared 1080p screen takes, shown in a
video, for so many seconds each: nothing shared, a still one, a moving one.

    python tests/share/run.py --serve 8873

only serves the pages, with the mailbox `call.html` uses: two browsers that
open `call.html?me=a&peer=b&offer` and `call.html?me=b&peer=a` call each other.
"""

import argparse
import json
import os
import pathlib
import queue
import shutil
import subprocess
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = pathlib.Path(__file__).resolve().parent
BOXES = {}


class Pages(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def box(self, name):
        return BOXES.setdefault(name, queue.Queue())

    def answer(self, body, kind="application/json"):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        to = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)["to"][0]
        self.box(to).put(self.rfile.read(int(self.headers["Content-Length"])))
        self.answer(b"null")

    def do_GET(self):
        url = urllib.parse.urlparse(self.path)
        if url.path == "/box":
            of = urllib.parse.parse_qs(url.query)["of"][0]
            try:
                self.answer(self.box(of).get(timeout=5))
            except queue.Empty:
                self.answer(b"null")
            return
        file = HERE / url.path.lstrip("/")
        if file.parent != HERE or file.suffix != ".html" or not file.exists():
            self.send_error(404)
            return
        self.answer(file.read_bytes(), "text/html")


def serve(port):
    server = ThreadingHTTPServer(("127.0.0.1", port), Pages)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class Lumen:
    def __init__(self, exe, work, *urls, size="1280x800"):
        profile = work / "profile"
        shutil.rmtree(profile, ignore_errors=True)
        profile.mkdir(parents=True)
        env = dict(os.environ, LUMEN_AUTOMATION="1", LUMEN_FAKE_MEDIA_DEVICES="1", APPDATA=str(profile), LOCALAPPDATA=str(profile))
        self.process = subprocess.Popen([str(exe), "--headless", f"--size={size}", *urls], env=env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, encoding="utf-8", errors="replace")
        self.lines = queue.Queue()
        self.seen = []
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stderr:
            self.lines.put(line.rstrip())

    def say(self, line):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def hear(self, start, timeout=30):
        """The next line that begins with `start`."""
        until = time.monotonic() + timeout
        while True:
            try:
                line = self.lines.get(timeout=max(0.01, until - time.monotonic()))
            except queue.Empty:
                raise AssertionError(f"never heard {start!r}; last: {self.seen[-8:]}") from None
            self.seen.append(line)
            if line.startswith(start):
                return line[len(start):].strip()

    def eval(self, js):
        self.say(f"eval JSON.stringify({js})")
        got = self.hear("lumen-eval:")
        assert not got.startswith("error"), got
        value = json.loads(got)
        return json.loads(value) if isinstance(value, str) else value

    def until(self, js, want=True, timeout=30):
        until = time.monotonic() + timeout
        while (got := self.eval(js)) != want:
            assert time.monotonic() < until, f"{js}: {got!r}, not {want!r}"
            time.sleep(0.1)

    def close(self):
        self.process.kill()
        self.process.wait()


def processor_time(root):
    """Seconds of processor time of `root` and everything below it."""
    ask = "Get-CimInstance Win32_Process | % { \"$($_.ProcessId) $($_.ParentProcessId) $($_.KernelModeTime + $_.UserModeTime)\" }"
    out = subprocess.run(["powershell", "-NoProfile", "-Command", ask], capture_output=True, text=True, check=True).stdout
    rows = [tuple(map(int, line.split())) for line in out.splitlines() if line.strip()]
    ours = {root}
    while more := {pid for pid, parent, _ in rows if parent in ours} - ours:
        ours |= more
    return sum(t for pid, _, t in rows if pid in ours) / 1e7


def measure(lumen, seconds):
    say, hear = lumen.say, lumen.hear
    lumen.until("state", "idle")
    for name in (None, "Fake Screen 2", "Fake Screen 1"):
        if name:
            lumen.eval("(options = { video: true }, 0)")
            say("click 100 30")
            hear("lumen-share: ask")
            time.sleep(1.5)
            say(f"share choose {name}")
            say("share ok")
            hear("lumen-share: on")
            lumen.until("v.videoWidth", 1920)
        time.sleep(3)
        start, before = time.monotonic(), processor_time(lumen.process.pid)
        time.sleep(seconds)
        used = processor_time(lumen.process.pid) - before
        print(f"{name or 'nothing shared'}: {100 * used / (time.monotonic() - start):.1f} % of a core")
        if name:
            lumen.eval("(v.srcObject = null, setTimeout(() => stream.getTracks().forEach(t => t.stop()), 100), 0)")
            hear("lumen-share: off")


def scenario(lumen, shot):
    say, hear = lumen.say, lumen.hear
    lumen.until("state", "idle")

    # Nothing can be shared in the first moment, nor without a choice.
    say("click 100 30")
    assert hear("lumen-share: ask") == "http://127.0.0.1:8873"
    say("share choose Fake Screen 2")
    assert hear("lumen-share:") == "Nothing", "too soon"
    time.sleep(1.5)
    say("share ok")
    assert hear("lumen-share:") == "Nothing", "no choice"
    shot("picker-tabs")
    say("share choose Fake Screen 2")
    assert hear("lumen-share:") == "Changed"
    time.sleep(0.5)
    shot("picker-screens")
    say("share cancel")
    hear("lumen-share: Cancel")
    lumen.until("state", "NotAllowedError: Permission denied by user")

    # A screen, with the sound of the system.
    before = lumen.eval("innerHeight")
    say("click 100 30")
    hear("lumen-share: ask")
    time.sleep(1.2)
    say("share choose Fake Screen 2")
    say("share audio")
    say("share ok")
    assert hear("lumen-share: on") == "monitor Fake Screen 2"
    lumen.until("state", "sharing")
    lumen.until("about().shown", "1920x1080")
    about = lumen.eval("about()")
    assert about["surface"] == "monitor" and about["audio"] == 1, about
    corner = lumen.eval("corner()")
    assert corner[1] > 180 and corner[0] < 60, corner
    assert lumen.eval("innerHeight") < before, "the bar is shown"
    shot("bar-screen")
    say("share stop")
    assert hear("lumen-share: off") == "monitor Fake Screen 2"
    lumen.until("state", "ended")
    lumen.until("innerHeight", before)

    # A window that closes by itself.
    say("click 100 30")
    hear("lumen-share: ask")
    time.sleep(1.2)
    say("share choose Fake Closing Window")
    say("share ok")
    hear("lumen-share: on window")
    hear("lumen-share: off window")
    lumen.until("state", "ended")

    # This tab itself; it ends with the page.
    lumen.eval("(options = { video: true, selfBrowserSurface: 'include' }, 0)")
    say("click 100 30")
    hear("lumen-share: ask")
    time.sleep(1.2)
    say("share choose Share")
    say("share ok")
    assert hear("lumen-share: on") == "browser Share"
    lumen.until("about().w > 1000 && v.videoWidth === about().w")
    lumen.until("(c => c[0] < 30 && Math.abs(c[1] - 170) < 12)((() => { const c = document.createElement('canvas'), x = c.getContext('2d'); c.width = v.videoWidth; c.height = v.videoHeight; x.drawImage(v, 0, 0); return x.getImageData(c.width - 20, 20, 1, 1).data; })())")
    shot("bar-tab")
    lumen.eval("(location.reload(), 0)")
    assert hear("lumen-share: off") == "browser Share"
    lumen.until("innerHeight", before)

    # Another tab, which stays in the back: it goes on for who sees it.
    lumen.until("state", "idle")
    lumen.eval("(k = new CaptureController(), k.setFocusBehavior('no-focus-change'), options = { video: true, controller: k, surfaceSwitching: 'include' }, 0)")
    say("click 100 30")
    hear("lumen-share: ask")
    time.sleep(1.5)
    say("share choose Red")
    assert hear("lumen-share:") == "Changed"
    time.sleep(0.5)
    shot("picker-tab-previews")
    say("share ok")
    assert hear("lumen-share: on") == "browser Red"
    seen = "(c => { const x = c.getContext('2d'); c.width = v.videoWidth; c.height = v.videoHeight; x.drawImage(v, 0, 0); return [...x.getImageData(c.width - 20, 20, 1, 1).data].slice(0, 3).map(n => Math.round(n / 64)); })(document.createElement('canvas'))"
    lumen.until("v.videoWidth > 1000")
    lumen.until(seen, [4, 0, 0])
    # In front of the third tab the user takes that one instead.
    say("key Ctrl+Tab")
    say("key Ctrl+Tab")
    lumen.until("document.title", "Blue")
    shot("bar-switch")
    say("share switch")
    say("key Ctrl+Tab")
    lumen.until("document.title", "Share")
    lumen.until(seen, [0, 0, 4])
    lumen.eval("(v.srcObject = null, setTimeout(() => stream.getTracks().forEach(t => t.stop()), 100), 0)")
    assert hear("lumen-share: off") == "browser Blue"
    print("share: all fine")


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--lumen", type=pathlib.Path)
    args.add_argument("--work", type=pathlib.Path)
    args.add_argument("--shots", action="store_true", help="write pictures of the window to the scratch folder")
    args.add_argument("--serve", type=int)
    args.add_argument("--measure", type=float)
    a = args.parse_args()
    if a.serve:
        serve(a.serve)
        threading.Event().wait()
    serve(8873)
    lumen = Lumen(a.lumen, a.work, "http://127.0.0.1:8873/share.html", "http://127.0.0.1:8873/share.html?title=Red&color=%23f00", "http://127.0.0.1:8873/share.html?title=Blue&color=%2300f")

    def shot(name):
        if a.shots:
            lumen.say(f"capture {a.work / (name + '.png')}")
            time.sleep(0.7)

    try:
        if a.measure:
            measure(lumen, a.measure)
        else:
            scenario(lumen, shot)
    finally:
        lumen.close()


if __name__ == "__main__":
    main()
