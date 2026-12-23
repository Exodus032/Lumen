"""Drive pages in Lumen and in headless Chromium and compare their event logs.

    python tests/popups/run.py --lumen <lumen.exe> --chromium <chrome-headless-shell.exe> \
        --work <scratch dir> [scenario ...]

Every `pages/<scenario>.html` that defines `window.__steps` is a scenario. The
page records events with `log.js`; each step is real input (Lumen's automation
commands, Chromium's `Input` domain), and the logs of both browsers are diffed
step by step. Steps:

    {click|rclick|dblclick|down|up|move: "<selector>", fx, fy}   in its box, `>>>` enters shadow roots
    {clickXY|moveXY|downXY|upXY: [x, y]}  {wheel: ["<selector>", dy]}
    {key: "Shift+Tab"}  {text: "abc"}  {wait: ms}  {eval: "<js>"}
    {files: ["<selector>", "name", ...]}   an OS file drop (Chromium: Input.dispatchDragEvent)

Both browsers run headless with throwaway profiles below `--work`.
"""

import argparse
import base64
import difflib
import json
import os
import pathlib
import queue
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

HERE = pathlib.Path(__file__).resolve().parent
PAGES = HERE / "pages"
SIZE = (1200, 800)
# Two presses at one point within the double-click time are a double click.
DOUBLE_CLICK = 0.6
# Resolves once events, frames and short timers of the last step are done.
SETTLE = "new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>setTimeout(r,60))))"
KEYS = {  # name: (key, code, windows key code, text)
    "Tab": ("Tab", "Tab", 9, ""), "Enter": ("Enter", "Enter", 13, "\r"), "Escape": ("Escape", "Escape", 27, ""),
    "Space": (" ", "Space", 32, " "), "Backspace": ("Backspace", "Backspace", 8, ""), "Delete": ("Delete", "Delete", 46, ""),
    "ArrowLeft": ("ArrowLeft", "ArrowLeft", 37, ""), "ArrowUp": ("ArrowUp", "ArrowUp", 38, ""),
    "ArrowRight": ("ArrowRight", "ArrowRight", 39, ""), "ArrowDown": ("ArrowDown", "ArrowDown", 40, ""),
    "Home": ("Home", "Home", 36, ""), "End": ("End", "End", 35, ""),
    "PageUp": ("PageUp", "PageUp", 33, ""), "PageDown": ("PageDown", "PageDown", 34, ""), "F4": ("F4", "F4", 115, ""),
}


class Quiet(SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


class Socket:
    """A WebSocket client: text messages only, which is all CDP sends."""

    def __init__(self, url):
        host, port, path = re.match(r"ws://([^:/]+):(\d+)(/.*)", url).groups()
        self.s = socket.create_connection((host, int(port)), 30)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                       f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
        self.f = self.s.makefile("rb")
        while self.f.readline().strip():
            pass

    def send(self, text):
        data, mask = text.encode(), os.urandom(4)
        n = len(data)
        head = b"\x81" + (bytes([0x80 | n]) if n < 126 else b"\xfe" + struct.pack(">H", n) if n < 65536 else b"\xff" + struct.pack(">Q", n))
        self.s.sendall(head + mask + bytes(b ^ mask[i & 3] for i, b in enumerate(data)))

    def recv(self):
        out = b""
        while True:
            b0, b1 = self.f.read(2)
            n = b1 & 127
            if n > 125:
                n = struct.unpack(">H", self.f.read(2))[0] if n == 126 else struct.unpack(">Q", self.f.read(8))[0]
            body = self.f.read(n)
            if b0 & 15 in (0, 1):
                out += body
                if b0 & 0x80:
                    return out.decode()


def chord(spec):
    *mods, key = spec.split("+") if spec != "+" else ["+"]
    return {"Alt": 1, "Ctrl": 2, "Meta": 4, "Shift": 8}, mods, key


class Chromium:
    def __init__(self, exe, work):
        profile = work / "chromium-profile"
        shutil.rmtree(profile, ignore_errors=True)
        self.p = subprocess.Popen(
            [exe, "--headless", "--disable-gpu", "--no-first-run", "--mute-audio", "--hide-scrollbars", "--autoplay-policy=no-user-gesture-required", f"--user-data-dir={profile}",
             "--remote-debugging-port=0", "about:blank"], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace")
        for line in self.p.stderr:
            if m := re.search(r"DevTools listening on ws://([\d.]+:\d+)", line):
                self.http = f"http://{m[1]}"
                break
        else:
            raise SystemExit("chromium did not start")
        threading.Thread(target=lambda: [None for _ in self.p.stderr], daemon=True).start()
        self.id = 0

    def open(self, url):
        req = urllib.request.Request(f"{self.http}/json/new?about:blank", method="PUT")
        self.target = json.load(urllib.request.urlopen(req))
        self.ws = Socket(self.target["webSocketDebuggerUrl"])
        self.buttons, self.at = 0, (0, 0)
        self.call("Page.enable")
        self.call("Emulation.setDeviceMetricsOverride", width=SIZE[0], height=SIZE[1], deviceScaleFactor=1, mobile=False)
        self.call("Emulation.setFocusEmulationEnabled", enabled=True)
        self.call("Page.navigate", url=url)
        self.until("Page.loadEventFired")

    def close(self):
        urllib.request.urlopen(f"{self.http}/json/close/{self.target['id']}").read()

    def quit(self):
        self.p.kill()

    def until(self, event):
        while json.loads(self.ws.recv()).get("method") != event:
            pass

    def call(self, method, **params):
        self.id += 1
        self.ws.send(json.dumps({"id": self.id, "method": method, "params": params}))
        while True:
            m = json.loads(self.ws.recv())
            if m.get("id") == self.id:
                if "error" in m:
                    raise RuntimeError(f"{method}: {m['error']}")
                return m["result"]

    def eval(self, js):
        r = self.call("Runtime.evaluate", expression=js, returnByValue=True)
        if "exceptionDetails" in r:
            return "THROWS " + r["exceptionDetails"].get("exception", {}).get("description", "?").split("\n")[0]
        return r["result"].get("value")

    def settle(self):
        self.call("Runtime.evaluate", expression=SETTLE, awaitPromise=True)

    def mouse(self, kind, x, y, button="none", count=0):
        self.call("Input.dispatchMouseEvent", type=kind, x=x, y=y, button=button, buttons=self.buttons, clickCount=count)
        self.at = (x, y)

    def move(self, x, y):
        self.mouse("mouseMoved", x, y, "left" if self.buttons else "none")

    def down(self, x, y, button="left", count=1):
        if self.at != (x, y):
            self.move(x, y)
        self.buttons = 2 if button == "right" else 1
        self.mouse("mousePressed", x, y, button, count)

    def up(self, x, y, button="left", count=1):
        if self.at != (x, y):
            self.move(x, y)
        self.buttons = 0
        self.mouse("mouseReleased", x, y, button, count)

    def click(self, x, y, count=1):
        for n in range(1, count + 1):
            self.down(x, y, count=n)
            self.up(x, y, count=n)

    def rclick(self, x, y):
        self.down(x, y, "right")
        self.up(x, y, "right")

    def wheel(self, x, y, dy):
        self.move(x, y)
        self.call("Input.dispatchMouseEvent", type="mouseWheel", x=x, y=y, deltaX=0, deltaY=dy)

    def key(self, spec):
        if spec == "Escape" and self.buttons:
            self.call("Input.cancelDragging")
        bits, mods, name = chord(spec)
        flags = sum(bits[m] for m in mods)
        key, code, vk, text = KEYS.get(name) or (name, f"Key{name.upper()}" if name.isalpha() else f"Digit{name}" if name.isdigit() else "", ord(name.upper()), name)
        if flags & 7:
            text = ""
        base = {"key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": flags}
        self.call("Input.dispatchKeyEvent", type="keyDown" if text else "rawKeyDown", **base, **({"text": text} if text else {}))
        self.call("Input.dispatchKeyEvent", type="keyUp", **base)

    def text(self, text):
        for c in text:
            self.key("Space" if c == " " else c)

    def files(self, x, y, paths):
        data = {"items": [], "files": paths, "dragOperationsMask": 1}
        for kind in ("dragEnter", "dragOver", "drop"):
            self.call("Input.dispatchDragEvent", type=kind, x=x, y=y, data=data)


class Lumen:
    def __init__(self, exe, work):
        self.exe, self.work = exe, work
        self.p = None

    def open(self, url):
        profile = self.work / "lumen-profile"
        shutil.rmtree(profile, ignore_errors=True)
        profile.mkdir(parents=True)
        env = dict(os.environ, APPDATA=str(profile), LOCALAPPDATA=str(profile), LUMEN_AUTOMATION="1")
        self.p = subprocess.Popen([self.exe, "--headless", "--position=1940,20", url], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.PIPE, env=env, text=True, encoding="utf-8", errors="replace")
        self.lines = queue.Queue()
        threading.Thread(target=self.pump, args=(self.p, self.lines), daemon=True).start()
        self.ask("wait-load", "lumen-wait-load:")
        w, h = SIZE
        for _ in range(3):  # the window includes the browser's own bars
            self.send(f"resize {w} {h}")
            time.sleep(0.3)
            got = self.eval("[innerWidth, innerHeight]")
            if tuple(got) == SIZE:
                break
            w, h = w + SIZE[0] - got[0], h + SIZE[1] - got[1]

    @staticmethod
    def pump(p, lines):
        for line in p.stderr:
            lines.put(line)
        lines.put(None)

    def close(self):
        try:
            self.send("quit")
            self.p.wait(8)
        except (OSError, subprocess.TimeoutExpired):
            self.p.kill()

    def quit(self):
        if self.p and self.p.poll() is None:
            self.p.kill()

    def send(self, cmd):
        self.p.stdin.write(cmd + "\n")
        self.p.stdin.flush()

    def ask(self, cmd, prefix):
        self.send(cmd)
        while True:
            line = self.lines.get(timeout=60)
            if line is None:
                raise RuntimeError("lumen exited")
            if line.startswith(prefix):
                return line[len(prefix):].strip()

    def eval(self, js):
        # The wrapper keeps the answer on one line and names exceptions.
        got = json.loads(self.ask(f"eval (()=>{{try{{return JSON.stringify([(0,eval)({json.dumps(js)})])}}catch(e){{return JSON.stringify(['THROWS '+e])}}}})()", "lumen-eval:"))
        return json.loads(got)[0]

    def settle(self):
        self.eval(f"window.__settled=0;{SETTLE}.then(()=>__settled=1);0")
        for _ in range(200):
            if self.eval("__settled"):
                return
            time.sleep(0.02)
        raise RuntimeError("no frames")

    def click(self, x, y, count=1):
        for _ in range(count):
            self.send(f"click {x} {y}")

    def wheel(self, x, y, dy):
        self.send(f"move {x} {y}")
        self.send(f"wheel {dy}")

    def key(self, spec):
        self.send(f"key {spec}")

    def text(self, text):
        for c in text:
            self.key("Space" if c == " " else c)

    def files(self, x, y, paths):
        self.send(f"drop-files {x} {y} {'|'.join(paths)}")


def ordered(log):
    """`log` with neighbouring `close`, `toggle`, `volumechange` and `keyup`
    lines sorted: tasks of different sources, which run in either order."""
    log = list(log)
    for i in range(1, len(log)):
        a, b = log[i - 1], log[i]
        if (b.startswith("close@") and a.startswith("toggle@")) or (b.startswith(("toggle@", "volumechange@")) and a.startswith("keyup")):
            log[i - 1 : i + 1] = log[i], log[i - 1]
    return log


for name in ("move", "down", "up", "rclick"):
    setattr(Lumen, name, lambda self, x, y, name=name: self.send(f"{name} {x} {y}"))


def run(browser, url, work):
    browser.open(url)
    try:
        browser.settle()
        steps = browser.eval("window.__steps")
        last = (None, 0.0)
        for i, step in enumerate(steps):
            kind, arg = next((k, v) for k, v in step.items() if k not in ("fx", "fy"))
            if kind != "wait":  # (it may have a popup of the page in front)
                browser.eval(f"L({json.dumps(f'> {i} {json.dumps(step)}')})")
            point = None
            if kind.endswith("XY"):
                kind, point = kind[:-2], arg
            elif kind in ("click", "rclick", "dblclick", "down", "up", "move", "wheel", "files"):
                sel = arg if isinstance(arg, str) else arg[0]
                point = browser.eval(f"__pt({json.dumps(sel)},{step.get('fx', 0.5)},{step.get('fy', 0.5)})")
                if point is None:
                    browser.eval(f"L('NO BOX {sel}')")
                    continue
            if kind in ("click", "dblclick", "down"):
                if last[0] == point:
                    time.sleep(max(0.0, last[1] + DOUBLE_CLICK - time.monotonic()))
                last = (point, time.monotonic())
            if kind == "dblclick":
                browser.click(*point, count=2)
            elif kind == "wheel":
                browser.wheel(*point, arg[1])
            elif kind == "files":
                paths = []
                for name in arg[1:]:
                    f = work / name
                    f.write_text(f"contents of {name}", encoding="utf-8")
                    paths.append(str(f))
                browser.files(*point, paths)
            elif point is not None:
                getattr(browser, kind)(*point)
            elif kind == "wait":
                time.sleep(arg / 1000)
            elif kind == "eval":
                browser.eval(f"L('= '+JSON.stringify((()=>{{try{{return eval({json.dumps(arg)})}}catch(e){{return 'THROWS '+e}}}})()))")
            else:
                getattr(browser, kind)(arg)
            browser.settle()
        return browser.eval("__log")
    finally:
        browser.close()


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    a = argparse.ArgumentParser()
    a.add_argument("--lumen", required=True)
    a.add_argument("--chromium", required=True)
    a.add_argument("--work", required=True, type=pathlib.Path)
    a.add_argument("scenario", nargs="*")
    a = a.parse_args()
    a.work = a.work.resolve()
    a.work.mkdir(parents=True, exist_ok=True)
    names = a.scenario or sorted(p.stem for p in PAGES.glob("*.html") if "__steps" in p.read_text(encoding="utf-8"))
    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(Quiet, directory=str(PAGES)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    browsers = [Chromium(a.chromium, a.work), Lumen(a.lumen, a.work)]
    bad = 0
    try:
        for name in names:
            url = f"http://127.0.0.1:{server.server_port}/{name}.html"
            want, got = (ordered(run(b, url, a.work)) for b in browsers)
            (a.work / f"{name}.json").write_text(json.dumps({"chromium": want, "lumen": got}, indent=1), encoding="utf-8")
            same = want == got
            bad += not same
            print(f"{name}: {'equal' if same else 'DIFFERENT'} ({len(want)} lines)", flush=True)
            if not same:
                step = ""
                for d in difflib.ndiff(want, got):
                    if d[2:].startswith("> "):
                        step = d[2:]
                    elif d[0] in "-+":
                        if step:
                            print(f"  {step}")
                            step = ""
                        print(f"    {'chromium' if d[0] == '-' else 'lumen   '} {d[2:]}")
    finally:
        for b in browsers:
            b.quit()
    print(f"{len(names) - bad}/{len(names)} equal")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
