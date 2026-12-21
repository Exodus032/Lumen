# Lumen RAM measurements (PLAN.md §1.5)

Method: Windows 11 x64, `cargo build --release -p lumen-shell`, display at
100 % scale (96 DPI), `lumen.exe --size=1920x1080 <urls…>` started fresh per
scenario, **private bytes** (`(Get-Process lumen).PrivateMemorySize64 / 1MB`)
read 25 s after start (≈10 s after the load finished on this connection).
Working set is listed for reference.

The 10-tab scenario opens the URLs from the command line: the first tab is
active, background tabs load while a live-engine slot is free (cap 3), the
rest stay unloaded snapshots until activated → 1 visible, 3 live.

URLs: example = `https://example.com/`; Wikipedia =
`https://en.wikipedia.org/wiki/Rust_(programming_language)`; 10 tabs = that
article, the Firefox and Google Chrome articles, Hacker News, lite.cnn.com,
text.npr.org, doc.rust-lang.org/std and /book, MDN HTML docs, rust-lang.org.

## After the post-phase-4 fixes, real exe, 2026-12-05

Release build, `examples/measure.ps1` / `examples/typing.ps1`, fresh
`%APPDATA%`, 1920×1080. Includes Wikipedia suggestion thumbnails now loading
(detached `new Image()` preloads), border snapping fix, pixel-exact partial
redraw, `Icon::Close`, one script GC 2 s after load.

| Scenario | Target | Private |
|---|---|---|
| Blank tab | ≤ 12 MB | **11.1 MB** |
| Wikipedia "Rust", JS on (3 runs) | ≤ 68 MB | **61.2 / 61.5 / 61.8 MB** |
| 10 tabs, 1 visible, 3 live | ≤ 125 MB | **112.2 MB** |
| Typing 25 keys, key → presented | p90 ≤ 25 ms | **p50 7.4, p90 8.9, max 10.6 ms** |

In-process probe sub-targets are not met (median of 3 runs): settled
+50.59 MB (sub-target ≤ +49) and typing 25 chars +5.13 MB (≤ +4). The typing
figure rose by ≈ 2.5–4.5 MB because the suggestion thumbnails now actually
load and render; duplicate thumbnail fetches were removed (≈ 180 → 119). The
remaining lever, a lower/re-armed QuickJS GC threshold, costs 15–40 ms per
collection on a Wikipedia-sized heap and was not applied because it risks the
per-keystroke budget.

## Phase 4 final (P4-Integration), full real stack, 2026-12-04

All phase-4 packages landed (frameless window, themes, settings, shell
zoom/partial redraw, style invalidation, raster in place + display-list
patch, prefs/typing RAM, third-party cookies + lazy font scan). Same method:
release build, `lumen.exe --size=1920x1080`, fresh empty `%APPDATA%` per run,
no input sent (`examples/measure.ps1`: private bytes 26.5 s after start,
10 tabs 41.5 s; idle CPU over the next 20 s). Before = "Phase 3 final"
below (§1.5) and the §10.1 baseline (§10.7 rows).

| Scenario (§1.5) | Target | Phase 3 final (JS on / off) | Phase 4 JS on | Phase 4 JS off | Working set (on) |
|---|---|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB (§10.7 ≤ 12) | 18.8 / — | **11.1 MB** | — | 24.7 MB |
| `https://example.com/` | ≤ 35 MB | 20.1 / 19.1 | **12.7 MB** | 11.1 MB | 30.0 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB (§10.7 ≤ 68) | 75.7–78.0 / 56.6 | **61.5–62.6 MB** (61.5, 62.6, 61.9) | 45.5 MB | 79.4–80.5 MB |
| 10 tabs, 1 visible, 3 live | ≤ 150 MB (§10.7 ≤ 125) | 137.0 / 96.9 | **114.1 MB** | 81.8 MB | 130.6 MB |

Every scenario is ≈ 7–23 MB lower; the uniform −7.7 MB is the dropped
window-sized paint scratch (raster straight into the softbuffer buffer).
Re-run on the final build (after the `<noscript>` fix): blank 11.1,
example.com 12.7, Wikipedia 61.3 / 62.5 (JS off 45.6), 10 tabs 113.7 MB,
idle CPU 0 ms everywhere, so the fix makes no measurable difference.

| §10.7 item | Baseline (§10.1) | Phase 4 | Target | |
|---|---|---|---|---|
| Process start → first presented frame | window 39–85 ms | window handle 18–49 ms; first `lumen-trace: frame` on stderr 56–76 ms (5 runs) | ≤ 120 ms | met |
| `CosmicTextSystem::new` on the UI thread | 13–26 ms | 0.0 ms (probe, 3 runs) | ≤ 3 ms | met |
| Blank tab RAM | 18.8 MB | 11.1 MB | ≤ 12 MB | met |
| Wikipedia JS on, settled | 74.7–76.0 MB | 61.5–62.6 MB | ≤ 68 MB | met |
| Wikipedia JS on, 25 chars typed in the search box (+25 s) | ≈ 85 MB [INFERENCE] | 65.9 MB (61.3 before typing) | ≤ 76 MB | met |
| 10 tabs, 1 visible, 3 live | 137.0 MB | 114.1 MB | ≤ 125 MB | met |
| Wikipedia JS on style time, first 9 s (probe) | 1.3–1.9 s | 0.13–0.14 s (`compute_styles` 82 ms + restyles 16–17 ms + `restyle_sheets` 23–25 ms + `select` 11–12 ms) | ≤ 0.6 s | met |
| Search-box click → `TextInput` (probe) | 410–564 ms | 12–15 ms | ≤ 250 ms | met |
| Typing, engine `FrameReady` p90 (probe) | 14.5–21.6 ms | 6.6 / 7.0 ms (`TextInput` p90 5.1 / 5.2) | ≤ 10 ms | met |
| Typing key → presented p90 (`typing.ps1`, real exe) | 28–43 ms | 8.3 / 8.4 ms (p50 7.3 / 7.4, max 10.9) | ≤ 25 ms | met |
| Idle CPU 20 s (blank; Wikipedia + hidden example.com) | 0 ms | 0 ms / 0 ms (every run above: 0 ms) | ≤ 20 ms | met |
| `lumen.exe` size | 16.98 MB | 16.54 MB (17,343,807 B); `strip --strip-all` copy 12.32 MB (12,915,200 B, runs fine) | ≤ 12.5 MB | **missed until `strip = "symbols"` is applied** (root profile, Main) |
| Theme switch | — | applied inside the settings page's own reload: 4 full frames, same count as a no-op Save (chrome raster 0.1–0.3 ms); one `Theme` value, 0 B per tab | ≤ 1 chrome frame, 0 B/tab | met |
| Settings page | — | +0.6–0.7 MB while open; after closing +0.5–0.6 MB over the pre-open figure, flat over 3 open/close cycles (12.8 → 13.4/13.3 → 13.6/13.2 → 13.6/13.4) | ≤ 2 MB, 0 after closing | open met; close residue +0.5 MB = shared text-system caches (120 KB) + default-heap pages they pin; bounded, reused by the next open (see "Settings page close residue") |

In-process probe (Wikipedia JS on, `examples/probe.rs`, 2 runs): settled
+50.07 / +50.30 MB (P4-ScriptPage acceptance ≤ +50: **at the edge**),
typing 25 chars +0.64 / +2.47 MB (≤ +4), tab memory report 28.1 MB (script
15.0, layout 4.3, DOM 4.3, display 2.1, images 2.1, style 1.6). Closing the
tab leaves 18.3–18.5 MB over the new-tab baseline (15.6–16.2 MB with
P4-NetText's `trim_caches` hook, which the shell does not call yet; 11.3–12.3
after also clearing the HTTP cache).

### Settings page close residue (2026-12-05)

`examples/settings_probe.rs` (real services behind `Pages`, a new-tab
engine kept open as in the shell, three settings-tab cycles: load, raster
the frame, `ReportMemory`, shut down, then the shell's own post-close
cleanup `trim_caches` + `HeapCompact`; counting allocator + `VirtualQuery`;
`TRACK=1` records a backtrace per allocation of cycle 1 and lists the
survivors, best in a debug build):

| After cleanup | Cycle 1 | Cycle 2 | Cycle 3 |
|---|---|---|---|
| Live Rust heap over the baseline | +120 KB | +120 KB | +120 KB |
| Private bytes over the baseline (8.8 MB) | +0.6 MB | +0.8 MB | +0.8 MB |

The 120 KB are all shared `lumen-text` state, none of it the shell's or
the settings document's: the glyph cache (≈ 95 KB: 300 rasterized glyphs at
the page's heading/label sizes, their `Arc`s and the grown map; LRU ≤ 4 MiB,
kept on purpose by `trim_caches` because the chrome draws from it), the
cosmic-text faces of the fonts the page uses (≈ 15 KB) and harfrust shape
plans (≈ 10 KB). Reopening settings reuses them (cycle 2 adds no glyph).
The rest of the private bytes is default (NT) heap the allocator keeps
committed around those small survivors: `HeapCompact` and
`HeapSetInformation(HeapOptimizeResources)` return nothing more
(`settings_probe` runs both). Same probe with `about:newtab` as the cycled
page: +0 KB live / +0.08 MB private; `about:bookmarks`: +23 KB / +0.1 MB;
settings with the raster skipped (`NORASTER=1`, no glyphs cached): +37 KB
live, still +0.45–0.55 MB private, so the pinning is not specific to the
glyph cache. Nothing in the shell to free: the trim/compaction path
already runs when a settings tab closes (live-engine count drops); its text
trim is skipped only while a web page is live, which keeps the ≤ 2 MiB
shape cache for that page (+58 KB of settings shapes).

## Phase 3 final (after layout-peak fix), full real stack, 2026-11-30

Same method, release build, 1920×1080, fresh empty `%APPDATA%` per run, no
input sent. Adds the layout transient-peak reduction (emission frees the box
tree as it goes; exact-size fragment/glyph arrays) and confined subtree
relayout for layout boundaries (e.g. the search suggestions menu).

| Scenario | Target | JS on (private) | JS off (private) |
|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB | **18.8 MB** | — |
| `https://example.com/` | ≤ 35 MB | **20.1 MB** | 19.1 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **75.7–78.0 MB** (76.6, 76.4, 75.7 @ 25 s; 78.0 @ 60 s) | 56.6 MB |
| 10 tabs, 1 visible, 3 live (40 s) | ≤ 150 MB | **137.0 MB** | 96.9 MB |

All four scenarios are within their targets with JavaScript on.

## Phase 3 after the typing/restyle/transform fixes, full real stack, 2026-11-30

Same method, release build, 1920×1080, fresh empty `%APPDATA%` per run, no
input sent. Includes incremental text-control relayout, uncached shaping of
the edited value, per-document rule index with fingerprint-based restyle,
display-list capacity reservation, axis-aligned CSS transforms,
IntersectionObserver/PerformanceObserver, and re-fetched (not kept) source
text for stripped scripts.

| Scenario | Target | JS on (private) | JS off (private) |
|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB | **18.8 MB** | — |
| `https://example.com/` | ≤ 35 MB | **20.2 MB** | 18.8 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **81.1–83.6 MB** (81.2, 81.1, 83.3 @ 25 s; 83.6 @ 60 s) — over | 62.5 MB |
| 10 tabs, 1 visible, 3 live (40 s) | ≤ 150 MB | **138.3 MB** | 97.3 MB |

Wikipedia JS on is over target. In-process attribution (FixWikiJsRam):
MediaWiki's module store now holds real module sources in `localStorage`
(≈ +1.6 MB, since `Function.prototype.toString` returns source again);
Vector finishes initialising with IntersectionObserver (≈ +0.6 MB);
run-to-run page payload variation (up to ≈ +0.5 MB). Private bytes track the
peak, not the settled heap: a full layout allocates ≈ 10 MB transiently on
top of the settled heap.

## Phase 3 (forms), full real stack, 2026-11-29

All phase-3 packages landed (page forms/editing, script form APIs, css UA
control sheet, layout controls, paint widgets, html/net POST, shell caret/
IME/popup/bubble/clipboard/POST history). Release build, `--size=1920x1080`,
fresh empty `%APPDATA%`/`%LOCALAPPDATA%` per run, private bytes read with
`GetProcessMemoryInfo` 25 s after start (10 tabs: 40 s). Input for the
typing measurements was posted to lumen's own HWND only (no desktop input).

| Scenario (§1.5) | Target | JS on (private) | JS off (private) | Working set (on) |
|---|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB | **18.8 MB** | — | 31.4 MB |
| `https://example.com/` | ≤ 35 MB | **20.2 MB** | 18.8 MB | 37.2 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **75.8–81.2 MB** (3 runs: 75.8, 81.2 @ 25 s; 80.1 @ 60 s) | 61.2 MB | 89.6–94.8 MB |
| 10 tabs, 1 visible, 3 live | ≤ 150 MB | **135.1 MB** | 99.7 MB | 146.9 MB |

Unchanged from the phase-2 final run within noise; Wikipedia with JS on
stays at the edge of its 80 MB target (2 of 3 runs ≥ 80 MB). Phase 3 adds
nothing measurable to pages without focused controls, as budgeted.

§9.4 rows (local in-process test server, 1,000 `<p>N <input name=f></p>`
vs the same markup with `<span>field</span>`):

| Item | Budget | Measured |
|---|---|---|
| 1,000-control page vs 1,000 spans | ≤ +2 MB | JS off: 22.1 vs 22.3 MB (**−0.2 MB**); JS on: 22.0 vs 22.0 MB (**±0**) — untouched controls cost nothing |
| Typing 100 chars into one field afterwards | < 0.5 MB | **+0.7–2.7 MB** (4 runs, JS on and off) — **over budget**; growth stops after ≈ 300–400 chars: 1,000 chars typed → +5.8 MB total, flat from char 400 to 1,000 (bounded, not a leak) |
| Caret blink | 0 engine work | shell overlay only: 530 ms on/off verified by `PrintWindow` sampling; one caret rect of saved pixels |
| Select popup | items while open | `Popup` lives on the tab only while open; nothing kept after the reply |
| POST bodies in session history | ≤ 64 KiB/entry | `Arc<PostData>` shared with the message; > 64 KiB not kept (unit-tested) |
| Typing latency, Wikipedia "Rust" search field, 1920×1080 | ≤ 30 ms | JS off: median **34.4 ms**, p90 37.6, max 40.0 (25 keys) — **slightly over**; JS on: median **48.9 ms**, p90 249 ms (19 TextInputs for 25 keys; Codex typeahead fetches + Vue re-render per key) — **over** |

Latency is measured inside the shell from processing the key event to
receiving the engine's `TextInput` for it (temporary trace, removed again);
it includes the full relayout + display list of the whole article per
keystroke. [INFERENCE] The typing growth is the high-water mark of a second
layout tree / display list alive during each full relayout plus the text
shape cache (≤ 2 MiB) filling with every intermediate value of the field;
both are bounded. Levers outside the shell: an incremental relayout fast
path for edits inside one control (allowed by F3-Page's spec), and not
caching shapes of focused-control values.

## Results (full real stack, 2026-11-27)

All packages real: net (WP1), html (WP2), css (WP3), text (WP4), layout
(WP5), paint (WP6), page (WP7), shell (WP8); no fakes in `main.rs`.

| Scenario | Target | Lumen (private) | Working set | Threads |
|---|---|---|---|---|
| Startup, one blank tab (`about:newtab`) | ≤ 25 MB | **18.8 MB** | 31.3 MB | 10 |
| `https://example.com/` | ≤ 35 MB | **19.3 MB** | 33.6 MB | 11 |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **58.7 MB** | 70.2 MB | 11 |
| 10 tabs, 1 visible, 3 live | ≤ 150 MB | **122.0 MB** | 129.4 MB | 13 |

All four scenarios are within their targets.

## Phase 2 final (JS on, CSS images/masks/SVG), full real stack, 2026-11-29

Same method, release build, 1920×1080, fresh empty `%APPDATA%` per run, no
input sent to the window. Includes the fixes after the first phase-2 run:
stripped source for external scripts ≥ 16 KiB (`context::eval_stripped`),
QuickJS on the Rust allocator, one style/layout generation at a time, full
GC after `load`; CSS `mask-image`/`background-image` with SVG kept as
vectors (renders cached ≤ 2 MiB), clip mask bounded to the clip's rows.

| Scenario | Target | JS on (private) | JS off (private) | JS cost |
|---|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB | **18.7 MB** | — | 0 |
| `https://example.com/` | ≤ 35 MB | **20.1 MB** | 18.5 MB | +1.6 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **74.0–75.6 MB** (3 runs: 74.9, 75.6 @ 25 s; 74.0 @ 60 s) | 61.8 MB | ≈ +13 MB |
| 10 tabs, 1 visible, 3 live (40 s) | ≤ 150 MB | **132.7 MB** | 101.2 MB | +31.5 MB |

All four scenarios are within their targets with JavaScript on. The
section below is the first phase-2 run, before these fixes.

## Phase 2 (JavaScript on by default), full real stack, 2026-11-29

All phase-2 packages landed (script = QuickJS-NG, page with script loading
and event loop, css, layout, text/paint, html/net, shell). Same method,
1920×1080; a fresh, isolated `%APPDATA%` per run (empty history, so the
`:visited` set is tiny; at the 5,000-entry cap it is a sorted `Vec<u64>`,
≤ 40 KB). One `Painter` rasterizes page, chrome, notices, dialogs and the
status bubble, so phase 1's second chrome `Painter` is gone. JS-heavy page:
TodoMVC React (`https://todomvc.com/examples/react/dist/`, DOM built by
React); example.com now also builds most of its text from `/s.js`.

| Scenario | Target | JS on (private) | JS off (private) | JS cost | Working set (on) |
|---|---|---|---|---|---|
| Startup, one blank tab | ≤ 25 MB | **18.8 MB** | 18.8 MB | 0 | 31.2 MB |
| `https://example.com/` (script-built text) | ≤ 35 MB | **20.2 MB** | 18.8 MB | +1.4 MB | 37.0 MB |
| TodoMVC React | — | **24.8 MB** | 19.2 MB | +5.6 MB | 40.9 MB |
| Wikipedia "Rust (programming language)" | ≤ 80 MB | **80.9–85.1 MB** (4 runs: 84.4, 80.9, 85.1, 83.3 @ 60 s) | 64.3 MB | ≈ +19 MB | 94–98 MB |
| 10 tabs, 1 visible, 3 live (40 s) | ≤ 150 MB | **153.5 MB** | 102.2 MB | +51 MB | 163.4 MB |

**Over budget with JS on:** Wikipedia exceeds 80 MB by 1–5 MB (JS costs
≈ +19 MB against the +15 MB budget of §8.1), and 10 tabs exceeds 150 MB by
3.5 MB (JS ≈ +51 MB against +25 MB; the three live tabs are all Wikipedia
articles: Rust, Firefox, Google Chrome). The shell's own phase-2 state
(visited set, dialog, per-tab focus/scroll bookkeeping) is a few hundred
bytes per tab, so the excess sits in the engines — not broken down further
here; presumably QuickJS heaps plus the DOM/style/layout work of
Wikipedia's ResourceLoader modules (≈ 27 console messages per load, mostly
missing `IntersectionObserver`). Possible levers outside the shell: a lower
JS GC threshold or a full GC after `load` (P2-Script/P2-Page). JS on vs off
is identical at startup (no context for a script-free document).

Per-tab JS heap: the shell cannot see `ScriptContext::heap_bytes`; the
JS-on minus JS-off private bytes above are the per-document upper bound
(≈ 1.4 MB example.com, 5.6 MB TodoMVC, ≈ 19 MB Wikipedia).

## Phase 2 interim (inert script scaffold), 2026-11-28

Built before P2-Script/P2-Page landed (HEAD script scaffold, page, css,
layout + finished net/html/text/paint + this shell): blank 18.8 MB,
example.com 18.7 MB, Wikipedia 55.1 MB, 10 tabs 124.3 MB with JS "on",
i.e. the shell's phase-2 plumbing alone costs nothing measurable.

## Where the baseline goes (1920×1080)

* softbuffer window buffer: 1920 × 1080 × 4 B ≈ 7.9 MB.
* Paint's tiny-skia scratch pixmap: page area 1920 × 1004 × 4 B ≈ 7.4 MB
  (phase 1 kept a second, chrome-sized one in a separate `Painter`; phase 2
  shares one scratch for everything).
* Everything else at startup (font metadata only, mmapped; HTTP agent; UI
  state; the engine thread for the new-tab page): ≈ 3.5 MB.

So about 15 MB of the startup figure is the window-sized pixel buffers.
The next saving would be rasterizing straight into the window buffer, which
`lumen-paint` cannot do without `unsafe` byte reinterpretation.

## Reproduce

```powershell
cargo build --release -p lumen-shell
$p = Start-Process target\release\lumen.exe -ArgumentList '--size=1920x1080','https://example.com/' -PassThru
# JavaScript off: add '--disable-javascript' to the arguments.
Start-Sleep 25; $p.Refresh(); $p.PrivateMemorySize64 / 1MB
```
