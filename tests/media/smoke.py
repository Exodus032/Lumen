#!/usr/bin/env python3
"""Smoke list of media: what must play before a release, in a few minutes.

    python tests/media/smoke.py --lumen target/release/lumen.exe [--sites] [--only NAME …]

Everything local comes from tests/media/smoke/ (no network), in a headless,
silent Lumen with a profile of its own: MSE with H.264, VP9 and AV1, HLS by
hls.js, a large file, ranges and speed, ClearKey, a WebM recording, a large
WebAssembly module in a worker, Web Audio, both kinds of picture-in-picture
and full screen. The playing ones run again without the graphics card and
without helper processes. `--sites` adds a look at real sites; those depend on
the network and on what the sites do that day.

Take a release build: a debug one is too slow for the large file.

The exit code is the number of faults (at most 100).
"""

import argparse
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import serve  # noqa: E402

HERE = Path(__file__).resolve().parent / "smoke"
PLAYING = ["mse_h264", "mse_vp9", "mse_av1", "hls", "file", "clearkey"]
ALL = PLAYING + ["sound_and_ranges", "recording", "wasm_worker", "web_audio", "picture_in_picture", "full_screen"]
ROUNDS = [
    ("as shipped", {}, ALL),
    ("card on", {"LUMEN_VIDEO_HARDWARE": "1"}, PLAYING),
    ("card off", {"LUMEN_VIDEO_HARDWARE": "0"}, PLAYING),
    ("isolation off", {"LUMEN_ISOLATE": "0"}, PLAYING + ["recording", "web_audio"]),
]
LIMIT = 45

# Muted before anything plays; what plays is kept, also outside the document
# and in frames of the same origin.
HOOK = """(()=>{const P=HTMLMediaElement.prototype,play=P.play;window.__m=new Set;P.play=function(){this.muted=true;__m.add(this);return play.call(this)};})()"""
# (Not the second-long clips in data: addresses that players try whether films may start by themselves: CNN's.)
PLAYED = """Math.max(0,...[...(window.__m||[]),...document.querySelectorAll('video,audio')].filter(m=>!m.currentSrc.startsWith('data:')).map(m=>m.muted=true&&m.currentTime||0))"""
# name, address, what to click (the first that is there; words: a button's), seconds of play wanted
SITES = [
    ("vimeo", "https://player.vimeo.com/video/22439234", ["[aria-label='Play']", "[class*=PlayButton]"]),
    ("soundcloud", "https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/293&auto_play=false", [".playButton"]),
    ("cnn", "https://edition.cnn.com/video", ["text:Agree", "text:Accept All", "[class*=play-button]", "[aria-label*=Play]"]),
    ("twitch", "https://www.twitch.tv/directory/all", ["a[data-a-target=preview-card-image-link]", "[data-a-target*=overlay][data-a-target*=button]", "[data-a-target=player-play-pause-button][aria-label^=Play]"]),
]
FIND = """(s=>{const t=s.startsWith('text:')&&s.slice(5).toLowerCase();const e=(t?[...document.querySelectorAll('button,a')].filter(e=>e.textContent.trim().toLowerCase().startsWith(t)):[...document.querySelectorAll(s)]).find(e=>e.getBoundingClientRect().width>0);if(!e)return null;e.scrollIntoView({block:'center'});const r=e.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})"""


class Lumen:
    def __init__(self, exe, profile, extra, url):
        env = dict(os.environ, APPDATA=str(profile), LOCALAPPDATA=str(profile), LUMEN_AUTOMATION="1", **extra)
        self.p = subprocess.Popen([exe, "--headless", "--size=1000x790", url], env=env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                  stderr=subprocess.PIPE, encoding="utf-8", errors="replace")
        self.answers, self.log = queue.Queue(), []
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.p.stderr:
            if line.startswith("lumen-eval:"):
                self.answers.put(line[len("lumen-eval:"):].strip())
            else:
                self.log.append(line.rstrip())
        self.answers.put(None)

    def send(self, command):
        try:
            self.p.stdin.write(command + "\n")
            self.p.stdin.flush()
        except OSError as e:
            raise RuntimeError(f"Lumen is gone ({self.p.poll()})") from e

    def eval(self, js):
        # (A window the page has opened would answer else.)
        self.send("window 0")
        self.send("eval JSON.stringify(" + js + ")")
        try:
            answer = self.answers.get(timeout=30)
        except queue.Empty:
            raise RuntimeError("the page does not answer") from None
        if answer is None:
            raise RuntimeError(f"Lumen is gone ({self.p.wait(5)})")
        if answer.startswith("error:"):
            raise RuntimeError(answer)
        value = json.loads(answer)
        return json.loads(value) if isinstance(value, str) else None

    def until(self, js, what, limit=LIMIT):
        end = time.monotonic() + limit
        while time.monotonic() < end:
            if (got := self.eval(js)) is not None:
                return got
            time.sleep(0.05)
        raise RuntimeError(what)

    def click(self, x, y):
        self.send(f"move {x:.0f} {y:.0f}")
        self.send(f"click {x:.0f} {y:.0f}")

    def close(self):
        """Lumen ends by itself, without a fault."""
        try:
            self.send("quit")
            code = self.p.wait(15)
        except (RuntimeError, subprocess.TimeoutExpired):
            code = self.p.poll()
            self.p.kill()
        return code


class Server(serve.Handler):
    root = str(HERE)

    def log_message(self, *_):
        pass


class Local(ThreadingHTTPServer):
    def handle_error(self, *_):
        """(A closed Lumen leaves its connections behind.)"""


def report(faults, round_, name, began, ok, said):
    print(f"{'ok   ' if ok else 'FAULT'} {round_:14} {name:20} {time.monotonic() - began:5.1f} s  {said}", flush=True)
    if not ok:
        faults.append(f"{round_}: {name}")


def check(lumen, name):
    lumen.eval(f"(start({json.dumps(name)}),1)")
    end = time.monotonic() + LIMIT
    while time.monotonic() < end:
        done, wants = lumen.eval("[window.done||null,!!window.wantsClick]")
        if done:
            return done
        if wants:
            x, y = lumen.eval("(()=>{window.wantsClick=false;const r=go.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]})()")
            lumen.click(x, y)
        time.sleep(0.05)
    return [False, f"no answer in {LIMIT} s"]


def local(exe, base, only, faults):
    for round_, extra, names in ROUNDS:
        names = [n for n in names if not only or n in only]
        lumen = None
        for name in names:
            began = time.monotonic()
            try:
                if lumen is None:
                    profile = tempfile.TemporaryDirectory(prefix="lumen-smoke-", ignore_cleanup_errors=True)
                    lumen = Lumen(exe, profile.name, extra, base + "index.html")
                    lumen.until("document.readyState==='complete'&&window.start?1:null", "the page did not load")
                ok, said = check(lumen, name)
            except RuntimeError as e:
                ok, said = False, str(e)
                if lumen:
                    lumen.p.kill()
                    said += "".join("\n      " + line[:200] for line in lumen.log[-5:])
                lumen = None
            report(faults, round_, name, began, ok, said)
        if lumen:
            began, code = time.monotonic(), lumen.close()
            if code != 0:
                report(faults, round_, "end", began, False, f"exit code {code}")


def sites(exe, only, faults):
    for name, url, clicks in SITES:
        if only and name not in only:
            continue
        began = time.monotonic()
        with tempfile.TemporaryDirectory(prefix="lumen-smoke-", ignore_cleanup_errors=True) as profile:
            lumen = Lumen(exe, profile, {}, url)
            try:
                lumen.until("location.href==='about:blank'?null:1", "nothing loads")
                lumen.eval(f"({HOOK},1)")
                time.sleep(8)
                for what in clicks:
                    if (lumen.eval(PLAYED) or 0) > 0:
                        break
                    if at := lumen.eval(f"{FIND}({json.dumps(what)})"):
                        lumen.click(*at)
                        time.sleep(4)
                        lumen.eval(f"(window.__m||{HOOK},1)")
                first = lumen.until(f"(t=>t>0?t:null)({PLAYED})", "nothing plays", 30)
                time.sleep(3)
                last = lumen.eval(PLAYED)
                ok, said = last - first > 2, f"played from {first:.1f} s to {last:.1f} s"
            except RuntimeError as e:
                ok, said = False, str(e)
            lumen.close()
        report(faults, "site", name, began, ok, said)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lumen", required=True, help="the browser to look at")
    parser.add_argument("--sites", action="store_true", help="real sites as well")
    parser.add_argument("--only", nargs="*", metavar="NAME", help="only these checks")
    args = parser.parse_args()
    exe = str(Path(args.lumen).resolve())
    server = Local(("127.0.0.1", 0), Server)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    faults, began = [], time.monotonic()
    local(exe, f"http://127.0.0.1:{server.server_port}/", args.only, faults)
    if args.sites:
        sites(exe, args.only, faults)
    print(f"{len(faults)} faults in {time.monotonic() - began:.0f} s" + "".join("\n  " + f for f in faults))
    sys.exit(min(len(faults), 100))


if __name__ == "__main__":
    main()
