# Site compatibility run

Renders the sites in `corpus.txt` in Lumen and in a reference Chromium at the
same page size, so the two can be compared side by side. Everything is written
under `target/sites/` (git-ignored). The triage of the last run is in
`target/sites/TRIAGE.md`.

## 1. Lumen captures

```powershell
cargo build --release -p lumen-shell
powershell -ExecutionPolicy Bypass -File crates\shell\examples\sites.ps1
```

For every site the runner starts `target\release\lumen.exe --size=1280x800 <url>`
shown without activation, with a fresh `%APPDATA%` (theme light), and sets
`LUMEN_LOG_LOAD=1` so the shell prints a `lumen-load: tab N finished|failed`
marker to stderr for every document load. It waits for the last such marker
(redirects and `<meta refresh>` load again; at most `-LoadTimeout` seconds),
then `-Settle` seconds, so the settle starts from the page's load event like
the reference's `load` + 4 s, not from window creation. It captures Lumen's own
window with `PrintWindow`, posts a `WM_MOUSEWHEEL` to Lumen's own window (no
desktop input) to scroll the page by `-ScrollPx` CSS px, captures again, and
kills Lumen.

Outputs in `target\sites\lumen\`:

- `<slug>.png`: the top of the page, `<slug>-2.png`: scrolled by 700 px. Both
  include Lumen's 76 px tab strip and toolbar; the page area is 1280×724.
- `<slug>.log`: Lumen's stdout/stderr (console errors, panics, and the
  `lumen-load:` markers the runner waits on).
- `summary.tsv`: slug, url, window scale, whether Lumen exited early, log lines.

Options:

| Option | Effect |
|---|---|
| `-Only hn,gnu` | only these slugs (their rows in `summary.tsv` are replaced) |
| `-JsOff` | run with `--disable-javascript`, write to `target\sites\lumen-nojs\` |
| `-Settle 8` | seconds to wait after the page's load event, before the first capture |
| `-LoadTimeout 30` | give up waiting for the load marker after this many seconds |
| `-ScrollPx 700` | scroll before the second capture (multiple of 100) |
| `-Corpus <file>` / `-Out <dir>` | another URL list / output root (e.g. for local repro pages) |
| `-Exe <path>` / `-Size 1280x800` | another build / window size |
| `-Actions <file>` | drive the page after the settle capture (see below) |

### Automation channel (`-Actions`)

For scripted interaction there is a **test-only** channel: starting Lumen with
`LUMEN_AUTOMATION=1` makes it read one command per line from stdin on a helper
thread and post each into the winit loop (`crates/shell/src/automation.rs`).
Nothing reads stdin unless the variable is set. This is not desktop input:
the commands go through the shell's own pointer/key/text/eval paths.

Commands (coordinates are **page-area CSS px**, origin below the browser
chrome):

| Command | Effect |
|---|---|
| `click X Y` / `move X Y` | pointer move, then a left button press+release (real hover/pointer state) |
| `wheel DY` | scroll down `DY` CSS px |
| `key <Name>` | `Enter`, `Tab`, `Escape`, `Space`, `ArrowDown`, `Home`, `F5`, single characters, … |
| `text <utf8>` | committed text through the IME/page path |
| `eval <js>` | run in the active tab's main realm; prints `lumen-eval: <json>` or `lumen-eval: error: …` to stderr |
| `wait-load` | print `lumen-wait-load: done` when the active load ends |
| `capture <path.png>` | write the current window framebuffer (no PrintWindow) |
| `quit` | exit Lumen |

`sites.ps1 -Actions file.txt` sets `LUMEN_AUTOMATION=1`, pipes the file's lines
after the settle capture, allows `sleep N` (seconds) between commands, and
captures `<slug>-actions.png` afterwards. Example for a game start screen:

```
sleep 1
click 640 641
sleep 4
capture target/sites/auto/krillion-game.png
```

## 2. Reference captures

Run in omp's eval (JavaScript) with a throwaway managed Chromium, never the
user's browser. Viewport 1280×724 at device scale 1, light color scheme, the
same 700 px scroll:

```js
const corpus = (await Bun.file("tests/sites/corpus.txt").text()).split(/\r?\n/)
  .filter(l => /^\s*[^#\s]/.test(l)).map(l => l.trim().split(/\s+/));
const tab = await browser.open({ name: "ref", url: "about:blank", app: "chromium" });
const out = await tab.run(async ({ page }, corpus, dir) => {
  (await import("node:fs")).mkdirSync(dir, { recursive: true });
  await page.setViewport({ width: 1280, height: 724, deviceScaleFactor: 1 });
  await page.emulateMediaFeatures([{ name: "prefers-color-scheme", value: "light" }]);
  const res = [];
  for (const [slug, url] of corpus) {
    try { await page.goto(url, { waitUntil: "load", timeout: 30000 }); } catch {}
    await new Promise(r => setTimeout(r, 4000));
    await page.screenshot({ path: `${dir}/${slug}.png` });
    await page.evaluate(() => window.scrollTo(0, 700));
    await new Promise(r => setTimeout(r, 1500));
    await page.screenshot({ path: `${dir}/${slug}-2.png` });
    res.push({ slug, final: page.url(), mode: await page.evaluate(() => document.compatMode) });
  }
  return res;
}, { args: [corpus, `${process.cwd()}/target/sites/ref`.replaceAll("\\", "/")], timeout: 300 });
await Bun.write("target/sites/ref/summary.json", JSON.stringify(out, null, 1));
```

## 3. Side-by-side images

Lumen (page area, chrome cropped) left, reference right, half size, into
`target/sites/cmp/<slug>[-2].png` (Python with Pillow):

```python
from PIL import Image
import os
root = "target/sites"
os.makedirs(f"{root}/cmp", exist_ok=True)
for line in open("tests/sites/corpus.txt"):
    if not line.strip() or line.lstrip().startswith("#"):
        continue
    slug = line.split()[0]
    for suf in ("", "-2"):
        lp, rp = f"{root}/lumen/{slug}{suf}.png", f"{root}/ref/{slug}{suf}.png"
        if not (os.path.exists(lp) and os.path.exists(rp)):
            continue
        l = Image.open(lp).convert("RGB"); l = l.crop((0, 76, l.width, l.height))
        r = Image.open(rp).convert("RGB")
        c = Image.new("RGB", (l.width + r.width + 8, max(l.height, r.height)), (255, 0, 255))
        c.paste(l, (0, 0)); c.paste(r, (l.width + 8, 0))
        c.resize((c.width // 2, c.height // 2)).save(f"{root}/cmp/{slug}{suf}.png")
```

## Repro pages

The minimal repros from the triage live in `target/sites/repro/*.html`. Serve
them and run them through both browsers with the same tools:

```powershell
python -m http.server 8765 --bind 127.0.0.1 --directory target/sites/repro
powershell -ExecutionPolicy Bypass -File crates\shell\examples\sites.ps1 -Corpus target\sites\repro\corpus.txt -Out target\sites\repro\out -Settle 5
```

## Notes

- Sites change daily (news, rotating logos, consent banners per region), so
  compare structure (missing content, layout, fonts, icons), not pixels.
- The reference runs headless from the same network: Google, YouTube, IMDb,
  Stack Overflow and Microsoft show consent banners there that Lumen may not
  get; `old.reddit.com` redirects both browsers to a login wall.
