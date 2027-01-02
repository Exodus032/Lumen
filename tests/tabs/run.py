"""Session backups, tab search and tab groups in the headless browser, pictures of every state.

    python tests/tabs/run.py <lumen.exe> <work dir> [light|dark] [scale]

Profile and pictures are below the work dir; pages come from a server of its own."""
import asyncio, http.server, json, os, shutil, sys, threading, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "sites"))
import survey
EXE, WORK, THEME = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), (sys.argv[3] if len(sys.argv) > 3 else "light")
SCALE = float(sys.argv[4]) if len(sys.argv) > 4 else 1.0
DX, PH = (0, 824) if SCALE == 1 else (-140, 564)
PROF = WORK / "profile"
OUT = WORK / f"{THEME}{'' if SCALE == 1 else SCALE}"; OUT.mkdir(parents=True, exist_ok=True)
NAMES = ["Train times Rome", "Hotel near the station", "Museum tickets", "Recipe for lasagne", "Weather this week", "Invoice 2026-114", "Team calendar", "Bug list", "Meeting notes", "Photo backup"]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(s, *a): pass
    def do_GET(s):
        n = s.path.strip("/").split("?")[0]
        b = f"<!doctype html><title>{NAMES[int(n) % 10] if n.isdigit() else n}</title><h1>{n}</h1><a href=/99>link</a><textarea></textarea>".encode()
        s.send_response(200 if n != "favicon.ico" else 404); s.send_header("Content-Type", "text/html"); s.send_header("Content-Length", str(len(b))); s.end_headers(); s.wfile.write(b)
srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); threading.Thread(target=srv.serve_forever, daemon=True).start()
def u(n): return f"http://127.0.0.1:{srv.server_port}/{n}"
def session():
    try: return (PROF / "Lumen/session.tsv").read_text("utf8")
    except OSError: return ""                                      # (not written yet, or just now)
def backups(): return sorted((PROF / "Lumen/sessions").glob("*.tsv")) if (PROF / "Lumen/sessions").exists() else []
def tabs(t): return [l.split("\t")[1] for l in t.splitlines() if l.startswith("tab\t")]
async def until(there, t=20):
    """What `there` gives once it is something, or at last. (What Lumen writes or says comes when it is done, not after so many seconds.)"""
    end = time.time() + t
    while True:
        found = there()
        if asyncio.iscoroutine(found): found = await found
        if found or time.time() > end: return found
        await asyncio.sleep(.05)
fails = []
def check(ok, what):
    print("ok  " if ok else "FAIL", what, flush=True)
    if not ok: fails.append(what)
class L(survey.Lumen):
    async def k(s, *keys):
        for k in keys:
            await s.cmd("key " + k)
            # (A page may keep a shortcut for itself: it works when the page has answered, and what comes before that is typed into the page.)
            if "+" in k: await s.cmd("eval 0", "lumen-eval:")
            await asyncio.sleep(.05)
    def since(s, n, pre):
        out, on = [], False
        for l in s.lines[n:]:
            if l.startswith(pre): out, on = [l], True
            elif l.startswith("lumen"): on = False
            elif on: out.append(l)
        return out
    async def rows(s, n, there, pre="lumen-search"):
        """The list Lumen has described since line `n`, as `there` wants it."""
        await until(lambda: there(s.since(n, pre)), 10); return s.since(n, pre)
    async def said(s, n, *what): return await until(lambda: all(any(w in l for l in s.lines[n:]) for w in what))
    async def pic(s, n): f = str(OUT / f"{n}.png"); await asyncio.sleep(.25); await s.cmd("capture " + f, "lumen-capture: " + f)
    async def menu(s, m): await s.cmd("menu " + m); await asyncio.sleep(.2)
async def start(*urls, keep=False):
    l = L(EXE, PROF)
    await l.open(urls[0] if urls else "about:newtab")
    for x in urls[1:]:
        await l.k("Ctrl+t"); await l.cmd("text " + x); await l.k("Enter"); await l.cmd("wait-load", "lumen-wait-load:", 15)
    if SCALE != 1: await l.cmd(f"scale {SCALE}"); await l.cmd("resize 1000 640")
    return l
async def main():
    shutil.rmtree(PROF, ignore_errors=True); (PROF / "Lumen").mkdir(parents=True)
    (PROF / "Lumen/settings.tsv").write_text(f"version\t2\ntheme\t{THEME}\n", "utf8")
    l = None
    try:
        # --- sessions
        l = await start(*[u(i) for i in range(5)])
        check(await until(lambda: tabs(session()) == [u(i) for i in range(5)]), "five tabs are written down")
        l.end(); await l.p.wait(); l = None                        # killed
        l = await start(u(7))                                      # a start with one tab
        check(await until(lambda: tabs(session()) == [u(7)] and [len(tabs(b.read_text("utf8"))) for b in backups()] == [5]), "the killed session is a backup")
        await l.pic("restore-question")
        n = len(l.lines); await l.k("Alt+f"); await l.pic("app-menu"); await l.menu("Recently closed\u2026"); await l.pic("recently-closed")
        m = l.since(n, "lumen-context-menu"); print(m[-1:])
        await l.k("Escape", "Ctrl+h"); await l.cmd("wait-load", "lumen-wait-load:", 10); await l.pic("history")
        await l.click((340 + DX, 178)); await l.pic("history-open"); n = len(l.lines); await l.click((963 + DX, 184))
        check(await l.said(n, "lumen-restore: 1 windows 5 tabs", "lumen-windows: 2"), "about:history opens it as a window")
        n = len(l.lines); await l.cmd("memory"); await l.said(n, "lumen-memory"); print([x for x in l.lines if x.startswith("lumen-memory")])
        # --- search over windows
        n = len(l.lines); await l.k("Ctrl+Shift+a"); await l.pic("search")
        both = lambda rows: sum("Open tabs" in r for r in rows) == 1 and any("Recipe" in r for r in rows) and any("Photo" in r or "Bug" in r for r in rows)
        rows = await l.rows(n, both); print("\n".join(rows)); check(both(rows), "tabs of both windows are listed")
        n = len(l.lines); await l.cmd("text bug"); await l.pic("search-typed")
        only = lambda rows: len(rows) >= 3 and "Bug list" in rows[2]
        rows = await l.rows(n, only); check(only(rows), "typing filters"); print(rows)
        await l.k("Enter"); await l.cmd("window 0"); check("Bug list" in await l.ev("JSON.stringify(document.title)"), "Enter goes to the tab of the other window")
        await l.cmd("window 1"); await l.k("Ctrl+Shift+a"); await l.cmd("text zzz"); await l.pic("search-none"); await l.k("Escape")
        n = len(l.lines); await l.k("Ctrl+Shift+a"); await l.cmd("text invoice"); await l.k("Delete"); await l.k("Escape")
        # --- omnibox
        await l.k("Ctrl+l"); await l.cmd("text " + u(7)); n = len(l.lines)
        async def offered():                                       # (The list fills while one types.)
            await l.cmd("omnibox-list"); return any("tab" in r[:4] for r in l.since(n, "lumen-omnibox-list"))
        found = await until(offered); await l.pic("omnibox-switch"); print(l.since(n, "lumen-omnibox-list")); check(found, "the omnibox offers the open address"); await l.k("Escape", "Escape")
        # --- groups
        await l.k("Ctrl+1", "Alt+Shift+p"); await l.pic("group-card"); await l.cmd("text Rome trip"); await l.k("Tab", "ArrowRight", "ArrowRight"); await l.pic("group-card-colors"); await l.k("Enter")
        n = len(l.lines); await l.cmd("rclick 330 -60"); await asyncio.sleep(.2); await l.pic("tab-menu"); await l.menu("Add to group\u2026"); await l.pic("groups-menu"); await l.menu("Rome trip")
        await l.pic("group"); await l.k("Alt+Shift+t", "ArrowLeft"); await l.pic("strip-focus"); await l.k("Home"); await l.pic("strip-focus-label"); await l.k("Shift+F10"); await l.pic("group-menu"); await l.k("Escape", "Enter"); await l.pic("group-folded"); await l.k("Escape")
        folded = await until(lambda: "\t1\tRome trip" in session()); print([x for x in session().splitlines() if x.startswith(("group", "tab"))]); check(folded, "the folded group is written down")
        await l.k("Alt+Shift+t", "Home", "Enter", "Escape"); await l.cmd("move 60 -60"); await l.cmd("down 60 -60"); await l.cmd("move 420 -58"); await l.pic("group-dragged"); await l.cmd("up 420 -58"); await l.cmd("move 500 300")
        # --- tabs in and out of a group, sound, a second window
        if SCALE == 1:
            def strip(s): return [(l.split("\t")[1].rsplit("/", 1)[1], (l.split("\t") + [""] * 7)[6]) for l in s.split("window\n")[-1].splitlines() if l.startswith("tab\t")]
            # (Unfolded and where the drag left it: what stands there goes on from that.)
            await until(lambda: "\t0\tRome trip" in session() and [g for _, g in strip(session())][2:4] == ["0", "0"]); a = strip(session()); print(a)
            x = 8 + 74 + 40; await l.cmd("rclick 100 -60"); await l.k("Escape")
            order = [g for _, g in a]; first = order.index("0"); tab_w = (1280 - 138 - 8 - 44 - 73) / 5
            at = lambda i: 8 + i * tab_w + (73 if i >= first else 0) + 60
            # the first one (outside) onto the second of the group, and out again at the end
            await l.cmd(f"down {at(0)} -60"); await l.cmd(f"move {at(0) + 20} -60"); await l.cmd(f"move {at(first + 1) + 30} -60"); await l.pic("tab-dragged-in"); await l.cmd(f"up {at(first + 1) + 30} -60")
            into = await until(lambda: [g for _, g in strip(session())].count("0") == 3); b = strip(session()); print(b)
            check(into, "a tab dragged onto a group is in it")
            i = [n for n, _ in b].index(a[0][0]); first = [g for _, g in b].index("0")
            await l.cmd(f"down {at(i)} -60"); await l.cmd(f"move {at(i) + 20} -60"); await l.cmd("move 1120 -60"); await l.cmd("up 1120 -60")
            out = await until(lambda: (c := strip(session()))[-1:] == [(a[0][0], "")] and [g for _, g in c].count("0") == 2); c = strip(session()); print(c)
            check(out, "and out of it at the end of the strip")
            await l.cmd("rclick 1000 -60"); await l.menu("Mute tab"); await l.k("Ctrl+Shift+a"); await l.pic("search-sound"); await l.k("Escape")
            await l.k("Ctrl+Shift+a"); await l.cmd("text rome trip"); await l.pic("search-group"); await l.k("Escape")
            n = len(l.lines); await l.k("Alt+Shift+t", "Home"); first = [g for _, g in c].index("0")
            for _ in range(first): await l.k("ArrowRight")
            await l.k("Shift+F10"); await l.menu("Move group to new window"); check(await l.said(n, "lumen-windows: 3"), "the group gets a window of its own"); await l.pic("group-window")
            moved = lambda w: len(w) == 4 and "group\t" in w[3] and tabs(w[3]) == [u(x) for x, g in c if g == "0"]
            check(await until(lambda: moved(session().split("window\n"))), "and keeps its name and tabs")
            await l.k("Alt+Shift+w"); await asyncio.sleep(1); await l.pic("group-closed"); await l.cmd("window 0"); n = len(l.lines); await l.k("Ctrl+Shift+w"); await l.said(n, "lumen-windows: "); await l.cmd("window 0"); await l.k("Alt+f"); await l.menu("Recently closed\u2026"); await l.pic("recently-closed-window"); await l.k("Escape")
            n = len(l.lines); await l.k("Ctrl+n"); await l.said(n, "lumen-windows: "); await l.cmd("window 1")
        # --- many tabs
        for i in range(10, 30): await l.cmd("window 1"); await l.k("Ctrl+t"); await l.cmd("text " + u(i)); await l.k("Enter")
        await l.cmd("wait-load", "lumen-wait-load:", 15); await l.pic("many"); await l.k("Ctrl+Shift+a"); await l.pic("many-search"); await l.k("ArrowDown", "ArrowDown", "ArrowDown", "PageDown"); await l.pic("many-search-scrolled"); await l.k("Escape")
        await l.cmd("resize 500 500"); await asyncio.sleep(.5); await l.k("Ctrl+Shift+a"); await l.pic("narrow-search"); await l.k("Escape")
        # --- incognito
        n = len(l.lines); await l.k("Ctrl+Shift+n"); await l.said(n, "lumen-windows: "); n = len(l.lines); await l.k("Ctrl+Shift+a"); rows = await l.rows(n, len); print(rows); check(rows and not any("Rome" in r or "Recipe" in r for r in rows), "incognito sees only its own"); await l.pic("incognito-search"); await l.k("Escape")
        await l.cmd("text " + u("secret")); await l.k("Enter"); await asyncio.sleep(4); check("secret" not in session(), "incognito is not written down")
        await l.cmd("window 1"); await l.k("Ctrl+Shift+a"); n = len(l.lines); await l.cmd("text secret"); await asyncio.sleep(.3); check(not any("secret" in r for r in l.since(n, "lumen-search")[1:]), "nor seen from outside"); await l.k("Escape")
        await l.close(); l = None
        # --- clear
        l = await start(u(3)); await l.k("Ctrl+h"); await l.cmd("wait-load", "lumen-wait-load:", 10); check(len(backups()) >= 2, f"{len(backups())} backups")
        await l.k("End"); await l.pic("history-end"); await l.click((338 + DX, PH - 52)); gone = await until(lambda: not backups()); await l.pic("history-cleared"); check(gone, "cleared history takes the backups along")
        check(not [x for x in l.lines if "panicked" in x], "no panic")
    finally:
        if l:
            (OUT / "lines.txt").write_text("\n".join(l.lines), "utf8"); l.end()
    print("FAILED" if fails else "ALL OK", fails)
asyncio.run(main())
sys.exit(bool(fails))
