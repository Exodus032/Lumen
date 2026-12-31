"""Lumen at the end of memory: ten heavy local pages in a job that may only have a little.

python run.py <lumen.exe> [--mb 700] [--only name,name] [--profile dir]

Only the browser started here gets the limit (a job object of Windows); the
computer's memory is not touched. Says for every case whether the browser
lives, whether the tab in front answers or shows its error page, and how long
the longest answer took. Ends with 1 if one of that is not so."""
import argparse, ctypes as C, functools, http.server, json, os, re, subprocess, sys, tempfile, threading, time
from ctypes import wintypes as W

HERE = os.path.dirname(os.path.abspath(__file__))
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateJobObjectW.restype = k.OpenProcess.restype = C.c_void_p


class Limits(C.Structure):
    _fields_ = [("a", C.c_int64 * 2), ("flags", W.DWORD), ("low", C.c_size_t), ("high", C.c_size_t), ("active", W.DWORD),
                ("affinity", C.c_size_t), ("priority", W.DWORD), ("scheduling", W.DWORD), ("io", C.c_uint64 * 6),
                ("process", C.c_size_t), ("job", C.c_size_t), ("peak_process", C.c_size_t), ("peak_job", C.c_size_t)]


class Memory(C.Structure):
    _fields_ = [("cb", W.DWORD), ("faults", W.DWORD)] + [(f"f{i}", C.c_size_t) for i in range(9)]


def left():
    """GB Windows can still hand out."""
    m = (C.c_uint64 * 8)(); C.cast(m, C.POINTER(C.c_uint32))[0] = 64
    k.GlobalMemoryStatusEx(m); return m[4] / 2**30


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass


class Lumen:
    def __init__(self, exe, mb, profile, env):
        self.job = C.c_void_p(k.CreateJobObjectW(None, None))
        limits = Limits(flags=0x200 | 0x2000, job=mb << 20)  # JOB_MEMORY, KILL_ON_JOB_CLOSE
        assert k.SetInformationJobObject(self.job, 9, C.byref(limits), C.sizeof(limits)), C.get_last_error()
        env = dict(os.environ, LUMEN_AUTOMATION="1", APPDATA=profile, LOCALAPPDATA=profile, **env)
        # CREATE_SUSPENDED: nothing runs outside of the job.
        self.p = subprocess.Popen([exe, "--headless", "--size=1200x800", "about:blank"], stdin=subprocess.PIPE,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=env, text=True, errors="replace",
                                  creationflags=4)
        handle = C.c_void_p(int(self.p._handle))
        assert k.AssignProcessToJobObject(self.job, handle), C.get_last_error()
        C.WinDLL("ntdll").NtResumeProcess(handle)
        self.lines, self.answers = [], []
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.p.stderr:
            line = line.rstrip()
            (self.answers if line.startswith("lumen-eval:") else self.lines).append(line)

    def say(self, line):
        if self.alive():
            try: self.p.stdin.write(line + "\n"); self.p.stdin.flush()
            except OSError: pass

    def go(self, url, tab=False):
        # (The page may have the keys first.)
        self.say("key Ctrl+t" if tab else "key Ctrl+l"); time.sleep(0.7); self.say("text " + url); self.say("key Enter")

    def alive(self): return self.p.poll() is None

    def ask(self, js, wait=20):
        """Its answer and how long it took; (None, seconds) without one."""
        n, t = len(self.answers), time.perf_counter()
        self.say("eval " + js)
        while time.perf_counter() - t < wait and self.alive():
            if len(self.answers) > n: return self.answers[-1].split(":", 1)[1].strip(), time.perf_counter() - t
            time.sleep(0.02)
        return None, time.perf_counter() - t

    def private(self):
        m = Memory(); m.cb = C.sizeof(m)
        k.K32GetProcessMemoryInfo(C.c_void_p(int(self.p._handle)), C.byref(m), m.cb); return m.f8 / 2**20

    def close(self):
        self.say("quit")
        try: self.p.wait(15)
        except subprocess.TimeoutExpired: pass
        code = self.p.poll()
        k.TerminateJobObject(self.job, 1); k.CloseHandle(self.job)
        return code


PAGES = ["objects", "buffers", "strings", "dom", "canvases", "pictures", "wasm", "source", "workers", "garbage"]


def main():
    a = argparse.ArgumentParser(); a.add_argument("exe"); a.add_argument("--mb", type=int, default=700)
    a.add_argument("--only"); a.add_argument("--profile"); a.add_argument("--env", default=""); a.add_argument("--shots")
    a.add_argument("--seconds", type=float, default=12)
    o = a.parse_args()
    if left() < o.mb / 1024 + 1.5: sys.exit(f"only {left():.1f} GB of the computer's memory are left")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=HERE))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    page = lambda name, much=1: f"http://127.0.0.1:{server.server_port}/heavy.html?{name}&{much}"
    env = dict(e.split("=", 1) for e in o.env.split(",") if e)
    names = o.only.split(",") if o.only else [*PAGES, "together"]
    failed = 0
    for name in names:
        with tempfile.TemporaryDirectory(dir=o.profile, ignore_cleanup_errors=True) as profile:
            b = Lumen(o.exe, o.mb, profile, env)
            try:
                b.ask("1"); time.sleep(1)
                if name == "together":
                    # Each a part of the limit, all of them more than it.
                    for n in PAGES: b.go(page(n, 0.3), tab=True); time.sleep(1.5)
                else:
                    b.go(page(name))
                longest, last, top, end = 0, None, 0, time.time() + o.seconds
                while time.time() < end and b.alive():
                    last, took = b.ask("typeof state=='undefined'?'-':state"); longest = max(longest, took); top = max(top, b.private())
                    time.sleep(0.3)
                if o.shots: b.say(f"capture {o.shots}/{name}.png"); time.sleep(1)
                # A page without a script engine answers with an error: that is its error page.
                ended = any("no memory" in l or "out of memory" in l for l in b.lines) or "error" in (last or "")
                # (A page that waits for memory answers late whether Ctrl+L is its own: what was typed meanwhile
                # went to the page, and is typed again.)
                asked = typed = time.time(); after = None; b.go(page("little"))
                while time.time() < asked + 15 and b.alive() and after != '"fine"':
                    if time.time() > typed + 4: typed = time.time(); b.go(page("little"))
                    time.sleep(0.2); after, _ = b.ask("state")
                next_page = time.time() - asked; alive = b.alive(); code = b.close()
                good = alive and after == '"fine"' and last is not None and longest < 15
                failed += not good
                print(f"{'ok    ' if good else 'FAILED'} {name:9} said {last} | then {after} after {next_page:.1f} s | longest answer {longest:.1f} s | "
                      f"most {top:.0f} MB | exit {code if code is None or code < 1 << 31 else hex(code)}{' | gave up once' if ended else ''}", flush=True)
                if not good or os.environ.get("VERBOSE"): print("   ", "\n    ".join(b.lines[-25:]))
            finally:
                b.close()
    sys.exit(bool(failed))


main()
