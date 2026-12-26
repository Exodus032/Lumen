"""Run window scenarios in the real browser and compare their logs with Chromium's (`chromium.txt`):

    python tests/popups/windows/lumen.py --lumen <lumen.exe> --work <scratch dir> [scenario ...]

`crates/shell/tests/windows.rs` has them all, without the window around the tabs.
"""

import argparse
import difflib
import os
import pathlib
import re
import socket
import subprocess
import sys
import threading
import time
from http.server import ThreadingHTTPServer

import serve

PORT = 8790
# Those whose clicks go to the page or to the window just opened.
PLAIN = ["blank", "same", "cross", "crossScripts", "disown", "noopener", "nested", "openerLeaves", "frames", "siblings", "history", "coopSame", "features", "geometry", "elsewhere", "leaving", "screens", "focus"]


class Six(ThreadingHTTPServer):
    address_family = socket.AF_INET6


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--lumen", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("scenarios", nargs="*", default=PLAIN)
    args = ap.parse_args()
    sections = re.split(r"^## (.*)\n", (serve.HERE / "chromium.txt").read_text("utf-8"), flags=re.M)
    answers = dict(zip(sections[1::2], sections[2::2]))
    server = ThreadingHTTPServer(("127.0.0.1", PORT), serve.Page)
    server.handle_error = lambda *_: None  # (The browser ends with connections open.)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    six = Six(("::1", PORT), serve.Page)  # (`localhost` is this address first.)
    six.handle_error = lambda *_: None
    threading.Thread(target=six.serve_forever, daemon=True).start()
    work = pathlib.Path(args.work).resolve()
    env = dict(os.environ, LUMEN_AUTOMATION="1", APPDATA=str(work / "roaming"), LOCALAPPDATA=str(work / "local"))
    failed = []
    for name in args.scenarios:
        page = f"http://127.0.0.1:{PORT}/run.html?{name}"
        with open(work / f"{name}.log", "wb") as log:
            lumen = subprocess.Popen([args.lumen, "--headless", f"http://127.0.0.1:{PORT}/child.html"], stdin=subprocess.PIPE, stdout=log, stderr=log, env=env)

            def do(line):
                lumen.stdin.write(f"{line}\n".encode())
                lumen.stdin.flush()

            try:
                time.sleep(3)
                do(f"eval location.href = '{page}'")
                time.sleep(2)
                do("click 400 300")
                end = time.time() + 120
                while name not in serve.LOGS and time.time() < end and lumen.poll() is None:
                    if serve.NEED:
                        need = serve.NEED.pop(0)
                        time.sleep(0.3)
                        if need >= 0:
                            do("window 0")
                            do(f"key Ctrl+{need + 1}")
                            time.sleep(0.2)
                        do("click 400 300")
                    time.sleep(0.03)
            finally:
                lumen.terminate()
                lumen.wait()
        got, want = serve.LOGS.pop(name, ["no log"]), answers[name].rstrip("\n").split("\n")
        diff = list(difflib.unified_diff(want, got, "Chromium", "Lumen", lineterm="", n=0))
        print("same" if not diff else "DIFFERS", name, *diff, sep="\n  " if diff else " ", flush=True)
        failed += [name] if diff else []
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
