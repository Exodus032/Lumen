"""Compare Lumen's content security policies and navigation targets with
Chromium's.

    python tests/csp/diff.py --lumen <lumen.exe> --work <scratch dir> [-v] [case or prefix* ...]

Loads the pages of cases.py in headless Lumen (own throwaway profiles) and
compares what they logged, the console, the requests the server got and the
final URL with what Chromium 159 did (chrome159.json).
"""

import argparse
import difflib
import json
import multiprocessing
import os
import pathlib
import re
import subprocess
import threading
import time
import urllib.request

import cases
import serve

HERE = pathlib.Path(__file__).parent


def norm(text, ports):
    for name in "AB":
        text = text.replace(ports[name], "{%s}" % name)
        text = text.replace(ports[name].replace("http:", "ws:"), "{WS%s}" % name)
        host = ports[name].split("//")[1]
        text = text.replace(host.replace(":", "%3A"), "127.0.0.1%3A" + {"A": "8181", "B": "8182"}[name])
        text = text.replace(host, "127.0.0.1:" + {"A": "8181", "B": "8182"}[name])
    return re.sub(r"blob%3A.*?[0-9a-f-]{36}", "blob", text)


def lumen(exe, url, profile):
    os.makedirs(profile, exist_ok=True)
    env = dict(os.environ, APPDATA=profile, LOCALAPPDATA=profile, LUMEN_AUTOMATION="1")
    p = subprocess.Popen([exe, "--headless", url], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                         stderr=subprocess.PIPE, env=env, text=True, encoding="utf-8", errors="replace")
    kill = threading.Timer(60, p.kill)
    kill.start()
    console = []
    try:
        def ask(cmd, prefix):
            p.stdin.write(cmd + "\n")
            p.stdin.flush()
            for line in p.stderr:
                if line.startswith(prefix):
                    return line[len(prefix):].strip()
                m = re.match(r"\[tab \d+\] (\w+): (.*)", line.rstrip("\n"))
                if m:
                    console.append(f"{m[1]}: {m[2]}")
            raise SystemExit("lumen exited")

        ask("wait-load", "lumen-wait-load:")
        time.sleep(1.2)
        got = ask("eval JSON.stringify([window.lines || null, location.href])", "lumen-eval:")
        try:
            while isinstance(got, str):
                got = json.loads(got)
        except ValueError:
            got = [["no answer: " + str(got)], None]
        return {"lines": got[0], "url": got[1], "console": console}
    finally:
        kill.cancel()
        try:
            p.stdin.write("quit\n")
            p.stdin.flush()
            p.wait(5)
        except (OSError, subprocess.TimeoutExpired):
            p.kill()


def run(job):
    name, exe, work = job
    if not serve.ports:
        serve.start()
    own = serve.ports["A"]
    urllib.request.urlopen(own + "/reset").read()
    r = lumen(exe, f"{own}/case/{name}", str(pathlib.Path(work) / f"csp-{os.getpid()}"))
    r["requests"] = sorted(json.load(urllib.request.urlopen(own + "/requests")))
    return name, json.loads(norm(json.dumps(r), serve.ports))


def comparable(r):
    """The parts of a result, without what may differ by timing."""
    text = lambda s: re.sub(r"[0-9a-f]{8}-[0-9a-f-]{27}", "UUID", s)
    # (Lumen's are read line by line.)
    console = [re.sub(r"^\w+: ", "", line).split("\n")[0] for line in r["console"]]
    # (Chromium's own network errors, warnings and the like.)
    console = [c for c in console if re.search(r"Content Security|Trusted|Unsafe attempt|sandbox|Blocked", c)]
    return {
        "lines": sorted(map(text, r["lines"] or [])),
        "console": sorted(map(text, console)),
        "requests": [text(q) for q in r["requests"]],
        "url": [r["url"] or ""],
    }


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--lumen", required=True)
    a.add_argument("--work", required=True)
    a.add_argument("-v", action="store_true", help="show the differences")
    a.add_argument("cases", nargs="*")
    o = a.parse_args()
    chrome = json.loads((HERE / "chrome159.json").read_text("utf-8"))
    pick = lambda n: not o.cases or any(n == c or (c.endswith("*") and n.startswith(c[:-1])) for c in o.cases)
    names = [n for n in cases.CASES if pick(n)]
    same = 0
    with multiprocessing.Pool(3) as pool:
        for name, got in pool.imap(run, [(n, o.lumen, o.work) for n in names]):
            want, got = comparable(chrome[name]), comparable(got)
            wrong = [k for k in want if want[k] != got[k]]
            same += not wrong
            print(f"{'same' if not wrong else 'DIFF ' + ' '.join(wrong):28} {name}", flush=True)
            if o.v:
                for k in wrong:
                    for line in difflib.ndiff(want[k], got[k]):
                        if line[0] in "-+":
                            print(f"    {k} {line}")
    print(f"{same} of {len(names)} the same")


if __name__ == "__main__":
    main()
