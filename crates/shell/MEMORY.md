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

## Where the baseline goes (1920×1080)

* softbuffer window buffer: 1920 × 1080 × 4 B ≈ 7.9 MB.
* Paint's tiny-skia scratch pixmap for the page area: 1920 × 1004 × 4 B ≈
  7.4 MB. It is sized exactly to the raster target, so the shell uses a
  separate `Painter` instance for chrome + status bubble; with one instance
  the page-sized scratch would be reallocated up to three times per frame.
* Everything else at startup (font metadata only, mmapped; HTTP agent; UI
  state; the engine thread for the new-tab page): ≈ 3.5 MB.

So about 15 MB of the startup figure is the two window-sized pixel buffers.
The next saving would be rasterizing straight into the window buffer, which
`lumen-paint` cannot do without `unsafe` byte reinterpretation.

## Reproduce

```powershell
cargo build --release -p lumen-shell
$p = Start-Process target\release\lumen.exe -ArgumentList '--size=1920x1080','https://example.com/' -PassThru
Start-Sleep 25; $p.Refresh(); $p.PrivateMemorySize64 / 1MB
```
