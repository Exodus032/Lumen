"""What Lumen does with the cookie windows of real sites: one visit each, nothing is pressed.

    python cookies.py --lumen <exe> --out <dir> [--sites file] [--only a,b] [--off] [--jobs 1]

Each visit: load, settle, picture, and what Lumen says it pressed (LUMEN_TRACE_ENGINE).
"rejected": Lumen refused and the window went. "window": one still stands there (its
buttons are listed). Whether the right thing was pressed is for the eye: `did` has the
labels, the pictures show what came of it. --off visits with the setting off.
Results: <out>/cookies.jsonl, <out>/<site>.png.
"""
import argparse, asyncio, ctypes, json, os, re, shutil, time
from pathlib import Path
from survey import ALL, ROOT, Lumen, look, sites

LEFT = "(()=>{" + ALL + """const R=/^(accept|allow|agree|i agree|ok|got it|reject|decline|deny|refuse|only necessary|manage|settings|preferences|customi|cookie|akzeptieren|alle|zustimmen|einverstanden|ablehnen|nur|einstellungen|tout|accepter|refuser|continuer sans|param|accetta|rifiuta|aceptar|rechazar|configurar)/i;
const shown=e=>{const r=e.getBoundingClientRect();if(r.width<16||r.height<10||r.bottom<1||r.top>innerHeight-1||r.right<1||r.left>innerWidth)return false;for(let n=e;n&&n.nodeType==1||n&&n.host;n=n.assignedSlot||n.parentNode||n.host){if(n.nodeType!=1)continue;const s=getComputedStyle(n);if(s.opacity<.05||s.visibility=='hidden'||s.display=='none')return false}return true};
const about=e=>{let t='',n=e;for(let i=0;i<9&&n;i++){n=n.parentNode||n.host;if(!n||n==document.body)break;t=n.textContent||'';if(t.length>6000)return false;if(/cookie|consent|einwillig|traceur|privacy|datenschutz|personal data/i.test(t))return true}return false};
return JSON.stringify(all().filter(e=>(/^(BUTTON|A|INPUT)$/.test(e.tagName)||e.getAttribute('role')=='button')&&R.test(String(e.textContent||e.value||'').trim())&&shown(e)&&about(e)).map(e=>String(e.textContent||e.value).trim().slice(0,50)).slice(0,8))})()"""


def room():
    """GB that Windows can still hand out."""
    m = (ctypes.c_uint64 * 8)(); ctypes.cast(m, ctypes.POINTER(ctypes.c_uint32))[0] = 64
    ctypes.windll.kernel32.GlobalMemoryStatusEx(m); return m[4] / 2**30


async def visit(name, url, a):
    out = Path(a.out); prof = ROOT / "target/tmpprofile-main/cookies" / f"{name}-{os.getpid()}"
    shutil.rmtree(prof, ignore_errors=True); (prof / "Lumen").mkdir(parents=True)
    if a.off: (prof / "Lumen/settings.tsv").write_text("version\t2\nanswer_cookie_windows\tfalse\n")
    b = Lumen(a.lumen, prof); r = {"site": name, "url": url, "off": a.off}; t = time.time()
    try:
        await b.open(url); r["load_s"] = round(time.time() - t, 2); r["load_cpu"] = round(b.meter.look()[0], 2)
        await asyncio.sleep(a.settle)
        r["cpu"] = round(b.meter.look()[0], 2)
        try: r["window"] = sum((x for _, x in await look(b, LEFT)), [])
        except Exception as e: r["window"] = [f"? {e}"[:80]]
        try: r["at"] = (await b.ev("JSON.stringify([location.href.slice(0,120),document.title.slice(0,60),(document.body&&document.body.innerText||'').length])"))
        except Exception: pass
        if not a.nopic: await b.shot(str(out / f"{name}{'-off' if a.off else ''}.png"))
    except Exception as e: r["fault"] = f"{type(e).__name__} {e}"[:200]
    finally:
        try: await b.close()
        except Exception as e: r.setdefault("fault", repr(e)[:150])
    r["rejected"] = any(x.startswith("lumen-cookie-window:") for x in b.lines)
    r["did"] = [x.split("cookie window: ", 1)[1][:120] for x in b.lines if "cookie window: " in x and "no more looks" not in x]
    r["errors"] = [x[:200] for x in b.lines if re.search(r"panicked|stopped working", x)][:4]
    await asyncio.sleep(.3); shutil.rmtree(prof, ignore_errors=True); return r


async def main():
    q = argparse.ArgumentParser(); q.add_argument("--lumen", required=True); q.add_argument("--out", required=True); q.add_argument("--sites", nargs="+", default=[str(Path(__file__).with_name("survey-sites.txt"))])
    q.add_argument("--only", default=""); q.add_argument("--off", action="store_true"); q.add_argument("--nopic", action="store_true"); q.add_argument("--jobs", type=int, default=1); q.add_argument("--settle", type=float, default=12); q.add_argument("--floor-gb", type=float, default=4)
    a = q.parse_args(); os.makedirs(a.out, exist_ok=True); os.environ["LUMEN_TRACE_ENGINE"] = "100000"
    only = [x for x in a.only.split(",") if x]; todo = asyncio.Queue(); [todo.put_nowait(x) for x in sites(a.sites).items() if not only or x[0] in only]
    log = open(Path(a.out) / "cookies.jsonl", "a", encoding="utf8")
    async def work():
        while not todo.empty():
            n, u = todo.get_nowait()
            while room() < a.floor_gb: await asyncio.sleep(5)
            r = await visit(n, u, a); log.write(json.dumps(r, ensure_ascii=False) + "\n"); log.flush()
            print(f"{n:16} {'rejected' if r['rejected'] else 'WINDOW' if r.get('window') else '-':8} load {r.get('load_s')} cpu {r.get('cpu')} {r['did'][:5]} {r.get('window', [])[:4]} {r.get('fault', '')} {r['errors'] or ''}", flush=True)
    await asyncio.gather(*[work() for _ in range(a.jobs)])


if __name__ == "__main__":
    asyncio.run(main())
