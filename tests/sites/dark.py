"""Dark pages on real sites: every site once, light and then dark in the same visit.

    python dark.py --lumen <exe> --out <dir> [--only a,b] [--screens 2] [--jobs 1]

Each visit: load, settle, answer the cookie window, a picture of each screen; then the
switch "Dark pages" of the page information, and the same screens again. For every line of
text on a screen the contrast is measured in the pixels of both pictures (the most common
color of its box against the color that differs most from it).
Results: <out>/results.jsonl (one line per site), <out>/<site>-<screen>-{light,dark}.png and
<out>/<site>-<screen>.png with both side by side; lines that could be read before (4.5:1)
and cannot any more are marked red there.
"""
import argparse, asyncio, json, os, shutil, sys, time
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

sys.path.insert(0, str(Path(__file__).parent))
import survey

# Every visible line of text: its box and the start of what it says.
LINES = "(()=>{" + survey.ALL + """const o=[];const see=(d,dx,dy)=>{const w=d.createTreeWalker(d.body||d,4);let n;const g=d.createRange();
while(n=w.nextNode()){const t=n.data.trim();if(!t||o.length>1500)continue;const p=n.parentElement;if(!p||/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(p.tagName))continue;const s=getComputedStyle(p);if(s.visibility!='visible'||+s.opacity<.1||p.checkVisibility&&!p.checkVisibility({opacityProperty:true}))continue;
g.selectNodeContents(n);for(const r of g.getClientRects()){const x=r.x+dx,y=r.y+dy;if(r.width<6||r.height<6||x<0||y<0||x+r.width>innerWidth||y+r.height>innerHeight)continue;
const h=d.elementFromPoint(r.x+r.width/2,r.y+r.height/2);if(h&&!(h==p||p.contains(h)||h.contains(p)))continue;o.push([x,y,r.width,r.height,t.slice(0,40),s.color,parseFloat(s.fontSize)])}}};
see(document,0,0);for(const f of document.querySelectorAll('iframe')){try{const r=f.getBoundingClientRect();f.contentDocument&&see(f.contentDocument,r.x+f.clientLeft,r.y+f.clientTop)}catch(_){}}
return JSON.stringify({lines:o,url:location.href.slice(0,160),title:document.title.slice(0,80),dark:matchMedia('(prefers-color-scheme: dark)').matches})})()"""
STILL = "(()=>{document.querySelectorAll('video').forEach(v=>v.pause());return '1'})()"
TOP = survey.SIZE[1] - survey.VIEWPORT[1]
ICON = (128, 57 - TOP)  # the page information button, in the page's coordinates


def linear(a):
    a = a.astype(np.float32) / 255
    return np.where(a <= .04045, a / 12.92, ((a + .055) / 1.055) ** 2.4)


def contrast(box):
    """What a line of text in these pixels has against its ground, and the ground."""
    p = box.reshape(-1, 3)
    key = (p[:, 0].astype(np.int32) >> 2 << 16) | (p[:, 1].astype(np.int32) >> 2 << 8) | (p[:, 2] >> 2)
    v, n = np.unique(key, return_counts=True)
    ground = p[key == v[n.argmax()]].mean(axis=0)
    y = linear(p) @ np.array([.2126, .7152, .0722], np.float32)
    g = float(linear(ground) @ np.array([.2126, .7152, .0722]))
    c = (np.maximum(y, g) + .05) / (np.minimum(y, g) + .05)
    return float(np.sort(c)[-max(3, len(c) // 200)]), [int(x) for x in ground]


def compare(out, name, k, lines, done):
    """Both pictures side by side; the lines that can no longer be read."""
    light, dark = (Image.open(out / f"{name}-{k}-{s}.png").convert("RGB") for s in ("light", "dark"))
    a, b = np.asarray(light), np.asarray(dark); lost, n = [], 0
    draw = ImageDraw.Draw(dark)
    for x, y, w, h, text, color, size in lines:
        x0, y0, x1, y1 = int(x), int(y) + TOP, int(x + w) + 1, int(y + h) + TOP + 1
        if y1 > a.shape[0] or x1 > a.shape[1] or b.shape != a.shape: continue
        was, _ = contrast(a[y0:y1, x0:x1]); now, ground = contrast(b[y0:y1, x0:x1])
        if was < 3: continue
        n += 1
        if now < min(was, 4.5) * .93:
            lost.append({"text": text, "was": round(was, 1), "now": round(now, 1), "at": [x0, y0, x1, y1], "ground": ground, "color": color})
            draw.rectangle([x0 - 2, y0 - 2, x1 + 2, y1 + 2], outline=(255, 0, 0))
    both = Image.new("RGB", (light.width * 2 + 8, light.height), (255, 0, 255)); both.paste(light, (0, 0)); both.paste(dark, (light.width + 8, 0)); both.save(out / f"{name}-{k}.png")
    done["checked"] += n; done["lost"] += lost
    done["mean"].append([round(float(x.mean()), 1) for x in (a[TOP:], b[TOP:])])


async def visit(name, url, a):
    out = Path(a.out); prof = survey.ROOT / "target/tmpprofile-main/dark" / f"{name}-{os.getpid()}"
    shutil.rmtree(prof, ignore_errors=True); prof.mkdir(parents=True)
    b = survey.Lumen(a.lumen, prof); r = {"site": name, "checked": 0, "lost": [], "mean": []}
    try:
        await b.open(url); await asyncio.sleep(5)
        for _ in range(2):
            if await survey.agree(b): await asyncio.sleep(3)
        await b.ev(STILL)
        async def screens(kind):
            seen = []
            for k in range(a.screens):
                await b.ev(f"(()=>{{scrollTo({{top:innerHeight*{k},behavior:'instant'}});return '1'}})()"); await asyncio.sleep(1.5)
                seen.append(await b.ev(LINES)); await b.shot(str(out / f"{name}-{k}-{kind}.png"))
            return seen
        light = await screens("light")
        await b.click(ICON); await asyncio.sleep(.5); await b.cmd("menu Dark pages"); await asyncio.sleep(2)
        dark = await screens("dark")
        r["url"], r["title"], r["told"] = dark[0]["url"], dark[0]["title"], dark[0]["dark"]
        for k, (x, y) in enumerate(zip(light, dark)):
            # Lines that did not move in between.
            there = {(round(l[0]), round(l[1]), l[4]) for l in y["lines"]}
            compare(out, name, k, [l for l in x["lines"] if (round(l[0]), round(l[1]), l[4]) in there], r)
    except Exception as e: r["fault"] = f"{type(e).__name__} {e}"[:200]
    finally:
        await b.close()
        r["errors"] = [x[:200] for x in b.lines if "panicked" in x][:4]
    await asyncio.sleep(.5); shutil.rmtree(prof, ignore_errors=True)
    return r


async def main():
    q = argparse.ArgumentParser(); q.add_argument("--lumen", required=True); q.add_argument("--out", required=True); q.add_argument("--only", default=""); q.add_argument("--screens", type=int, default=2)
    q.add_argument("--sites", nargs="+", default=[str(Path(__file__).with_name("survey-sites.txt"))])
    a = q.parse_args(); os.makedirs(a.out, exist_ok=True); all = survey.sites(a.sites)
    for name in a.only.split(",") if a.only else all:
        r = await visit(name, all[name], a)
        with open(Path(a.out) / "results.jsonl", "a", encoding="utf8") as f: f.write(json.dumps(r, ensure_ascii=False) + "\n")
        print(name, r.get("fault") or f"{r['checked']} lines, {len(r['lost'])} lost, brightness {r['mean']}", *[f"\n    {l['was']} -> {l['now']} {l['text']!r} {l['color']} on {l['ground']} at {l['at'][:2]}" for l in r["lost"][:8]], flush=True)


if __name__ == "__main__":
    asyncio.run(main())
