# Lumen — a low-RAM browser in Rust

Lumen is "Firefox rebuilt in Rust" in spirit, shaped like Chromium on the outside
(tabs on top, minimal chrome, one omnibox), with one overriding goal:
**use far less RAM than Chrome or Firefox**. Every design decision below is
judged against that goal first, then simplicity.

Contract crate: **`crates/common` (package `lumen-common`)**. It is frozen;
phase 2 revised it once, up front (§8.3), phase 3 once more (§9.3), and
phase 4 once more (§10.6).

---

## 1. Architecture

### 1.1 Rendering pipeline (per tab, on that tab's engine thread)

```text
 Navigate(url)
     │
     ▼
 Fetcher (net) ──Response{bytes}──▶ HtmlParser (html) ──Document (arena DOM)──┐
     ▲                                                                         │
     │ <link rel=stylesheet>, @import, <img src>   (page engine fetches,       │
     │                                              ≤6 in parallel)            ▼
     └──────────────────────────────────────────── StyleEngine (css) ──StyleMap (Arc<ComputedStyle> per element)
                                                                               │
                         TextSystem (text, shared) ◀── measure/shape ── LayoutEngine (layout)
                                                                               │ LayoutTree (absolute fragments)
                                                                               ▼
                                                           DisplayListBuilder (paint)
                                                                               │ Arc<DisplayList> (whole document)
                                                                               ▼
                                         EngineEvent::FrameReady ──▶ shell (UI thread)
                                                                               │
                                     Rasterizer (paint, tiny-skia) + TextSystem glyphs
                                                                               ▼
                                                  softbuffer window (CPU, 0x00RRGGBB)
```

* Each stage is a trait in `lumen-common`; the page engine holds them as
  `Arc<dyn Trait>` inside `EngineServices`. Packages never call each other
  directly, so each can be built and tested alone with fakes.
* The display list covers the **whole document** in document coordinates. The
  shell keeps only the `Arc<DisplayList>` of visible tabs and rasterizes just the
  viewport slice when it needs pixels. Scrolling is purely a shell operation
  (no engine round-trip, no retained page bitmaps, no tiles).
* JavaScript (phase 2, §8): QuickJS-NG through `rquickjs` in `crates/script`,
  one lazily created JS realm per scripted document, driven by the tab thread.
  Pages are parsed with the scripting flag on when JS is enabled and scripts
  run after the parse, in document order (§8.2). Pages without scripts never
  create a JS heap.

### 1.2 Browser shell (UI thread)

* One winit window; the shell draws its own chrome (no toolkit) into the same
  softbuffer framebuffer as the page, using the same `DisplayList` +
  `Rasterizer` + `TextSystem`. Layout: 36 px tab strip on top, 40 px toolbar
  (back, forward, reload/stop, omnibox), page area below, a status bubble for
  hovered links.
* The shell owns all navigation **state**: per-tab session history
  (back/forward entries with scroll offsets), global history (for omnibox
  suggestions, persisted as a small TSV file), tab order, active tab. Engines
  just load what they are told and report back (`lumen_common::msg`).
* Omnibox: URL-looking input → URL (`https://` added), otherwise a search URL
  (`https://html.duckduckgo.com/html/?q=…`, a no-JS page).

### 1.3 Process and threading model

| Thread | Count | Holds |
|---|---|---|
| UI (main) | 1 | winit loop, chrome state, `Arc<DisplayList>` of visible tab, one framebuffer |
| Tab engine | 1 per **live** tab | that tab's `Document`, `StyleMap`, `LayoutTree`, `ImageMap` |
| Fetch helpers | transient, ≤6 per loading tab | scoped threads during subresource loading only |

* **Single process**, not Chromium's process-per-site. A renderer process costs
  tens of MB before content (separate heaps, V8 isolates, duplicated
  fonts/caches, IPC buffers); Lumen pays that once. Isolation comes from the
  language and the threads instead: all engine crates are
  `#![forbid(unsafe_code)]`, and each tab thread runs its pipeline under
  `catch_unwind` so a panic becomes a "this tab crashed" page instead of
  killing the browser (release profile keeps `panic = "unwind"` for this
  reason). The one exception is the JavaScript engine (QuickJS-NG, C, §2.1):
  it is the main attack surface, is confined by per-tab heap/stack/time
  limits, and a memory-safety bug in it would take the process down.
* **No GPU process / no GPU at all.** A wgpu/D3D context costs 50–150 MB of
  driver and staging memory. Software rasterization of one viewport with
  tiny-skia is fast enough for static pages, and presenting through softbuffer
  needs one window-sized buffer (≈8 MB at 1080p).
* **Blocking I/O, no async runtime.** No tokio (runtime + per-task state +
  futures). Tab threads call a blocking `Fetcher`; concurrency for
  subresources is `std::thread::scope`.

### 1.4 Memory strategy (the reason this project exists)

1. **Tab discarding.** At most 3 live engines (active + 2 most-recently used).
   Older background tabs, or any tab hidden for >10 min, get `Shutdown`: their
   engine thread exits and frees DOM, styles, layout and images in one go. The
   shell keeps a tiny `TabSnapshot` (URL, title, session history, scroll) and
   respawns + reloads (from the HTTP memory cache when possible) on
   activation. Hidden-but-live tabs drop their display list (`SetVisible(false)`).
2. **Shared, bounded caches**, one per process, never per tab: font database
   and glyph cache (`TextSystem`, ≤4 MiB glyph bitmaps, ≤2 MiB shaped runs),
   HTTP memory cache (≤8 MiB, LRU), connection pool and cookies (`Fetcher`),
   UA stylesheet (`StyleEngine`).
3. **Compact data structures.** Arena DOM (`Vec<Node>`, `u32` ids, no
   `Rc<RefCell>`), comments dropped at parse time, computed styles shared via
   `Arc` and deduplicated (style sharing between identical siblings), layout
   output is a flat fragment `Vec`, response bodies dropped right after parsing.
4. **Pixels only where visible.** No per-tab bitmaps, no tiles, no thumbnails;
   decoded images are capped (32 Mpx each) and released with their tab.
5. **Lazy everything.** Fonts are memory-mapped by fontdb and loaded on first
   use; tabs restored from a previous session are not loaded until activated.
6. **JavaScript only where needed** (phase 2). No JS heap for pages without
   scripts; one small QuickJS runtime (≈0.33 MB empty) per scripted
   document, hard heap limit 128 MiB per tab, GC on hide, the whole runtime
   freed on navigation and discard (§8.1).

### 1.5 RAM targets

Measured on Windows 11 x64, release build, 1920×1080 window at 100 % scale,
as **private working set** of `lumen.exe` (PowerShell:
`(Get-Process lumen).PrivateMemorySize64 / 1MB`) 10 s after load finished.
Chrome/Firefox figures are typical sums across all their processes. Phase 2
keeps these targets **with JavaScript enabled** (the default).

| Scenario | Lumen target | Typical Chrome |
|---|---|---|
| Startup, one blank tab (`about:newtab`) | **≤ 25 MB** | ~150 MB |
| `https://example.com/` | **≤ 35 MB** | ~180 MB |
| English Wikipedia article (e.g. "Rust (programming language)") | **≤ 80 MB** | ~250 MB |
| 10 tabs (Wikipedia/news/docs), 1 visible, 3 live | **≤ 150 MB** | ~1 GB |

---

## 2. Dependency choices (the only sanctioned crates and versions)

Versions verified on crates.io (2026-11) and pinned in root `[workspace.dependencies]`.
Crates use `foo.workspace = true`. **Do not add a second crate for something
already covered here.**

| Concern | Crate | Version | Reason |
|---|---|---|---|
| URLs | `url` | 2.5.9 | WHATWG-compliant, the de-facto standard; re-exported as `lumen_common::Url`. |
| HTTP(S) | `ureq` (rustls, gzip, brotli, cookies) | 3.5.2 | Small blocking client; pure-Rust TLS; no async runtime (RAM). |
| HTML parsing | `html5ever` | 0.40.1 | Spec-compliant tree builder from Servo; we supply our own arena `TreeSink`. |
| Charsets | `encoding_rs` | 0.8.44 | Firefox's encoding implementation (WHATWG Encoding). |
| CSS tokenizing | `cssparser` | 0.38.0 | Servo/Firefox CSS syntax parser; selectors/cascade are our own (small). |
| Text | `fontdb` 0.24, `harfrust` 0.15, `skrifa` 0.49 (the versions resvg links) | — | System font discovery (mmap), shaping, metrics, hinted outlines, COLR color glyphs; Lumen's own fallback and rasterizer (`lumen-text`, session 9: replaced cosmic-text 0.19 + swash, one OpenType stack in the binary). |
| Line breaking | `unicode-linebreak` | 0.1.5 | UAX #14 break opportunities (already a cosmic-text dependency). |
| Layout | `taffy` | 0.16.0 | Block (incl. floats, margin collapsing), flexbox and grid; inline layout is ours via measure functions. |
| 2D raster | `tiny-skia` | 0.12.0 | Pure-Rust CPU Skia subset: AA paths, clips, image blits. No GPU. |
| PNG / JPEG / GIF / WebP | `png` 0.18.1, `zune-jpeg` 0.5.15, `gif` 0.14.2, `image-webp` 0.2.4 | — | Individual decoders instead of the heavy `image` umbrella crate. |
| Windowing | `winit` | 0.30.13 | Standard cross-platform windowing (latest stable; 0.31 is beta). |
| Presentation | `softbuffer` | 0.4.8 | Blits a CPU `u32` buffer to the window; no GPU context. |
| Media decode/playback (media) | `windows` (`std`, `Win32_Media_MediaFoundation`, `Win32_Media_Audio`, `Win32_Media_KernelStreaming`, `Win32_Media_Multimedia`, `Win32_System_Com`, `Win32_System_Threading`; no default features) | 0.101.0 | Media Foundation H.264/AAC decode and WASAPI audio through the system DLLs; used only by `lumen-media`'s `sys` wrappers (no extra native build). |
| Channels | `std::sync::mpsc` | std | Enough for shell⇄engine; no crossbeam. |
| Errors | `lumen_common::Error` | — | One hand-written enum; no thiserror/anyhow. |
| JavaScript (phase 2) | `rquickjs` (QuickJS-NG 0.18; features `std`, `classes`, `properties`, `loader`, `macro`; no default features) | 0.15.0 | ~3× less RAM and 4–8× faster than boa on measured workloads; builds here with the MinGW gcc; see §2.1. |
| Bidi (phase 2) | `unicode-bidi` | 0.3.18 | UAX #9 levels and reordering for layout; already in the lock file via cosmic-text. |
| SVG images (post-phase-2) | `resvg` (no default features: no text/fonts, no embedded raster images, no svgz; re-exports `usvg`) | 0.50.0 | The maintained SVG renderer built on our own tiny-skia 0.12; needed for SVG `<img>`/`background-image`/`mask-image` (Wikipedia's icons). RAM: ≈ +0.96 MB `lumen.exe` (image-backed code, not private bytes); a decoded SVG keeps only its parsed tree (≈ source size) and is rendered at the size it is drawn into the painter's vector-render cache (≤ 2 MiB LRU, renders of dropped images freed each frame, one render ≤ `MAX_SVG_PIXELS` = 4 Mpx). |
| Text segmentation (phase 3) | `unicode-segmentation` | 1.13.3 | UAX #29 grapheme and word boundaries for caret movement, deletion and double-click selection in text controls (lumen-page); already compiled in through cosmic-text, so +0 code size. |

Not used, deliberately: tokio/reqwest (runtime RAM), wgpu (GPU memory),
egui/iced (second UI stack), `image` (pulls every codec), `selectors`/`stylo`
(huge, Servo-specific), thiserror/anyhow (one error enum is enough),
mimalloc (revisit only with measurements), `boa_engine` (measured, §2.1).

### 2.1 JavaScript engine decision (phase 2, measured 2026-11-27)

Probe: a throw-away crate (`%TEMP%\lumen-jsprobe`, release, thin LTO, this
machine) creating engines in one process and reading private bytes via
PowerShell after each step. boa was built with `default-features = false,
features = ["annex-b"]` (no Temporal/ICU data, i.e. its leanest web-usable
build); rquickjs with defaults. "Library" = 300 KB of generated
bundle-style code (3,000 functions with object literals, then calling each).

| Measurement (delta to process start) | boa_engine 0.22.0 | rquickjs 0.15.0 (QuickJS-NG 0.18) |
|---|---|---|
| one empty context | +0.26 MB | +0.33 MB (runtime + full context) |
| + small script (2k objects, JSON round trip, regex), after GC | +2.67 MB | +0.89 MB |
| + 300 KB library, after GC | +18.6 MB | +6.45 MB |
| 10 more contexts each running the small script, after GC | +8.7 MB (0.87 MB/ctx) | +3.0 MB (0.30 MB/ctx) |
| dropping those 10 contexts | memory not returned (+18.2 MB remains) | back to the level before (+6.5 MB) |
| time: small script / library / CPU bench (fib(25), 200k object writes, 200k-element sort, string building) | 41 / 204 / 621 ms | 8 / 27 / 142 ms |
| probe executable size | 9.2 MB | 2.5 MB |

**Decision: `rquickjs` 0.15.0** (QuickJS-NG). The RAM difference is large
(2.8× on library code, which dominates real pages: a 1 MB bundle would cost
≈60 MB in boa vs ≈20 MB in QuickJS, enough to break the Wikipedia and
10-tab targets on its own), and QuickJS frees memory promptly (reference
counting + cycle collector) while boa kept it after dropping contexts.
QuickJS also has what a per-tab budget needs: `set_memory_limit`,
`set_gc_threshold`, `set_max_stack_size` and an interrupt handler (abort
runaway scripts), plus a native ES module loader; boa 0.22 has no heap
limit or interrupt API. Spec coverage is comparable (both ES2023+; QuickJS-NG
has modules, Proxy, BigInt, WeakRef/FinalizationRegistry, async
generators). Pure Rust was preferred, but not at ~3× the RAM.

Build feasibility: the default toolchain is `stable-x86_64-pc-windows-gnu`;
the QuickJS C sources compile via the `cc` crate with the WinLibs MinGW gcc
16.1 on `PATH`, and rquickjs-sys ships pre-generated bindings for
`x86_64-pc-windows-gnu`/`-msvc`, so no clang/bindgen is needed. (An MSVC
toolchain build would need the VS Build Tools, which are not installed.)
Cost accepted: a C engine is memory-unsafe; it runs without JIT, under
per-tab limits, and our own crates stay `forbid(unsafe_code)` — with one
exception (approved 2026-11-29): `lumen-script` is `deny(unsafe_code)` and
its single `#[allow(unsafe_code)]` function `context::eval_stripped`
compiles external classic scripts ≥ 16 KiB with `JS_Eval(COMPILE_ONLY)`,
round-trips the bytecode through `JS_WriteObject(STRIP_SOURCE)` /
`JS_ReadObject` and runs it with `JS_EvalFunction`. QuickJS-NG 0.18 keeps a
private copy of every function's source text, nested functions included
(no `JS_SetStripInfo` in this version, no safe rquickjs API for scripts);
on Wikipedia that was ≈ 3.7 MB of a 9.9 MB heap. Cost: `toString()` of
functions from such scripts returns `function name() {\n    [native code]\n}`,
so `/\[native code\]/` checks classify them as native.

Rejected without a probe: V8 (`v8`/rusty_v8: ~50–100 MB static library,
MSVC-only prebuilt binaries, multi-MB isolates and JIT memory — the
opposite of the project goal), SpiderMonkey (`mozjs`: C++/Python build
system, very large), Nova and other young Rust engines (too incomplete for
the web).

---

## 3. Workspace layout and ownership

```text
Cargo.toml            workspace, [workspace.dependencies], profiles     (Main)
Cargo.lock            shared; changes only via dependency changes       (Main)
PLAN.md               this file; packages append only to §7            (Main)
crates/common/        lumen-common  — CONTRACTS (frozen)               (Main / WP0)
crates/net/           lumen-net     — Fetcher                           WP1
crates/html/          lumen-html    — HtmlParser                        WP2
crates/css/           lumen-css     — StyleEngine                       WP3
crates/text/          lumen-text    — TextSystem                        WP4
crates/layout/        lumen-layout  — LayoutEngine                      WP5
crates/paint/         lumen-paint   — DisplayListBuilder, Rasterizer, ImageDecoder   WP6
crates/media/         lumen-media   — media decode/players/surfaces    PA (media)
crates/page/          lumen-page    — TabSpawner (per-tab engine)       WP7
crates/import/        lumen-import  — other-browser cookie/bookmark/history reader  WP8
crates/shell/         lumen-shell   — shell UI + `lumen` binary (integration)        WP8
crates/script/        lumen-script  — ScriptService (JavaScript)        P2-Script (phase 2)
```

Phase 2 ownership is in §8.4 (same rules, new package names).

What `lumen-common` owns (all with doc comments; read them, they are the spec):

| Module | Contents |
|---|---|
| `lib.rs` | `Url` re-export, `EngineServices` (the bundle of `Arc<dyn …>` services shared by all tabs; phase 2 adds `script: Option<…>` and `visited`) |
| `error` | `Error`, `Result` |
| `geom` | `Point`, `Size`, `Rect`, `Edges<T>`, `EdgeSizes` (CSS px) |
| `net` | `Request`, `Response`, `Method`, `Destination`, `CacheMode`, `Credentials`, trait `Fetcher` (+ `document.cookie` hooks) |
| `dom` | `Document` arena, `NodeId`, `Node`, `NodeData`, `ElementData`, `ElementState`, `Attribute`, traversal iterators, mutation methods + `ChangeLog`/`DomChange`, hover/active/focus/target designations, `recycle`, traits `HtmlParser`, `VisitedLinks` |
| `style` | `ComputedStyle` (+ all value enums, `CalcLength`, `CornerRadius`, `Content`), `StyleMap` (+ pseudo-element styles), `MediaContext`, `StyleInput`, `StyleDamage`, `StyleImport`, trait `Stylesheet`, trait `StyleEngine` |
| `text` | `FontDescriptor`, `FontKey`, `FontMetrics`, `ShapedText`, `BreakOpportunity`, `GlyphKey`, `GlyphImage`, trait `TextSystem` (direction-aware shaping) |
| `image` | `DecodedImage`, `ImageRef`, trait `ImageDecoder` |
| `layout` | `LayoutTree`, `Fragment`, `FragmentKind` (phase 3: `Control(Widget)`), `TextFragment`, `PositionedGlyph`, `ImageMap`, `LayoutInput`, (phase 3) `TextControlGeometry`, `CaretLine`, trait `LayoutEngine`, `LayoutTree::hit_test` |
| `display` | `DisplayList`, `DisplayItem` (phase 3: `Icon`), `CornerRadii`, `FrameBufferMut`, `RasterParams`, traits `DisplayListBuilder`, `Rasterizer` |
| `script` | (phase 2) traits `ScriptService`, `ScriptContext`, `ScriptHost` (phase 3: form methods, `pattern_matches`); `DomEvent`, `EventDetail`, `InputKind`, `EventTarget`, `ViewportInfo` |
| `forms` | (phase 3) `InputType`, `ControlState`, `TextSelection`, `Validity`, `ValidityFlags` |
| `msg` | `TabId`, `EngineCommand`, `EngineEvent`, `InputEvent`, `KeyEvent`, `Frame`, `Disposition`, `LoadKind`, dialogs, console, (phase 3) `PostData`, `TextInputState`, `SelectPopup`, `ValidationMessage`, traits `EventSink`, `TabSpawner` |
| `fakes` | `FixedWidthText`, `MapFetcher` (+ `request_log`), `ChannelSink`, `SolidImageDecoder`, `NoVisitedLinks`, `DocBuilder`, `simple_styles` — for tests |

Each package exposes exactly one public entry type with a `new()` constructor
(already stubbed; the names are frozen because `crates/shell/src/main.rs` uses them):
`NetFetcher`, `Html5everParser`, `CssEngine`, `LumenTextSystem`, `TaffyLayout`,
`Painter` + `ImageCodec`, `PageSpawner::new(EngineServices)`,
`lumen_shell::{ShellDeps, run}`, and (phase 2) `lumen_script::ScriptEngine`.

---

## 4. Work packages

Summary:

| WP | Name | Owned paths (exclusive) | Implements | Depends on (contracts only) |
|---|---|---|---|---|
| WP0 | Contracts | `crates/common/`, root `Cargo.toml`, `Cargo.lock`, `PLAN.md` | — | — (done, frozen, owner Main) |
| WP1 | Networking | `crates/net/` | `Fetcher` | common |
| WP2 | HTML parser | `crates/html/` | `HtmlParser` | common |
| WP3 | Style | `crates/css/` | `StyleEngine` | common |
| WP4 | Text | `crates/text/` | `TextSystem` | common |
| WP5 | Layout | `crates/layout/` | `LayoutEngine` | common (`FixedWidthText` in tests) |
| WP6 | Paint & images | `crates/paint/` | `DisplayListBuilder`, `Rasterizer`, `ImageDecoder` | common (`FixedWidthText` in tests) |
| WP7 | Page engine | `crates/page/` | `TabSpawner` | common (fakes for every service) |
| WP8 | Shell & integration | `crates/shell/`, `crates/import/` | `EventSink`, binary `lumen` | common + all packages' entry types |

All packages can start at once; none needs another's code to pass its own tests.

### WP1 — Networking (`crates/net/`, `lumen-net`)

* **Responsibilities:** `NetFetcher: Fetcher`. One process-wide `ureq::Agent`
  (rustls, gzip, brotli, cookie store, connection pool), redirects ≤10,
  connect+read timeout 30 s, body limit 32 MiB (→ `Error::TooLarge`),
  `User-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) Lumen/0.1`, `Accept`
  by `Destination`. Non-2xx statuses returned as `Ok`. Schemes: `http(s)`,
  `data:` (base64 and percent-encoded), `file:` (MIME from extension, directory
  → simple HTML listing), `about:blank`, `about:newtab` (small built-in HTML
  page). Bounded in-memory LRU cache (≤8 MiB total, GET only, honours
  `Cache-Control: no-store/max-age`, `Expires`; `CacheMode::Reload` bypasses
  lookups, `NoStore` bypasses both). Content-Type sniffing only when the header
  is missing (HTML vs. image magic bytes vs. text/plain).
* **Inputs/outputs:** `Request` → `Result<Response>` (final URL, decompressed body).
* **Acceptance (isolated):** unit tests for `data:`, `file:` (temp dir),
  `about:`; integration tests against an in-test `std::net::TcpListener` HTTP/1.1
  server (no internet): 200 with body, 404 returned as Ok, 301→200 redirect
  updates `Response.url`, redirect loop → error, gzip-encoded body decoded,
  `Set-Cookie` sent back on the next request, oversize body → `TooLarge`,
  cache hit avoids a second server hit and `Reload` forces one. `cargo test -p lumen-net` green with no network access.
* **Non-goals:** HTTP/2/3, proxies, auth dialogs, disk cache, CORS/CSP,
  service workers, POST forms beyond passing `body` through, cancellation.

### WP2 — HTML parser (`crates/html/`, `lumen-html`)

* **Responsibilities:** `Html5everParser: HtmlParser`. Implement html5ever
  0.40's `TreeSink` over `lumen_common::dom::Document` (interior mutability
  inside the sink, the `Document` is moved out at `finish`). Scripting
  disabled. Encoding sniffing: BOM → `charset_hint` → `<meta charset>` /
  `http-equiv` prescan of the first 1024 bytes → UTF-8; decode with
  `encoding_rs` (replacement on errors). Set `quirks_mode`. Keep SVG/MathML
  namespaces; HTML attribute names lowercase. Drop comments (RAM). Merge
  adjacent text (`Document::append_text`). `<template>` contents become
  children of the template element (they are `display:none` anyway).
* **Inputs/outputs:** `(&[u8], Option<&str>, &Url)` → `Document`.
* **Acceptance:** tests for implied `html/head/body`, misnested formatting
  tags (`<b><i></b></i>`), tables with stray text, `<p>` auto-closing, entities
  (`&amp; &nbsp; &#x1F600;`), `<noscript>` content parsed as markup, `title()`
  and `base_url()` on parsed docs, windows-1252 bytes via hint and via
  `<meta charset>`, Shift_JIS via meta, UTF-8 BOM overriding a wrong hint,
  quirks mode for missing doctype. A ~1 MB generated document parses in
  <150 ms (release) — `#[ignore]` benchmark test.
* **Non-goals:** fragment parsing / `innerHTML`, `document.write`,
  speculative parsing, streaming/incremental parsing (whole body is buffered).

### WP3 — Style (`crates/css/`, `lumen-css`)

* **Responsibilities:** `CssEngine: StyleEngine`. Own rule/declaration parser
  on top of `cssparser` 0.38. Selectors: type, universal, `#id`, `.class`,
  attribute (`[a] = ~= |= ^= $= *=`, `i` flag), combinators (descendant, `>`,
  `+`, `~`), pseudo-classes `:root :first-child :last-child :only-child
  :nth-child(an+b) :nth-last-child :first-of-type :last-of-type :not() :is()
  :where() :link :any-link` (`:visited :hover :focus :active` never match),
  pseudo-elements never match (rule dropped). At-rules: `@media`
  (screen/all/print, `min/max-width/height`, `prefers-color-scheme: light`,
  `and`/`,`/`not`), `@supports` (property:value support check), `@import`
  (reported via `import_urls`), `@layer` contents treated as unlayered, others
  ignored. Cascade by origin/importance/specificity/order, inline
  `style=""`, UA stylesheet (subset of the HTML spec's rendering section,
  embedded as a `&'static str`), inheritance, `inherit/initial/unset/revert`,
  custom properties + `var()` with fallbacks, `calc()` of lengths/percentages
  reduced where resolvable. Units: px, em, rem, %, pt, pc, in, cm, mm, vw, vh,
  vmin, vmax, ch/ex (approx. 0.5em). Colors: 148 named, hex 3/4/6/8, `rgb[a]()`,
  `hsl[a]()` (comma and space syntax), `currentColor`, `transparent`. All
  shorthands needed by `ComputedStyle` fields (margin, padding, inset,
  border[-side|-width|-style|-color|-radius], background (color + first url),
  font, flex, flex-flow, gap, place-*, list-style, overflow, text-decoration,
  grid-area/column/row, grid-template-*). Computed values per the field docs in
  `lumen_common::style`, `text-decoration` propagated, `border-width` zeroed
  when style is none. Style sharing: dedupe `Arc<ComputedStyle>` (e.g. cache
  keyed by parent `Arc` pointer + matched-rule list).
* **Inputs/outputs:** CSS text → `Arc<dyn Stylesheet>`; `Document` + sheets +
  `MediaContext` → `StyleMap` honouring the `StyleMap` invariant.
* **Acceptance:** documents built with `fakes::DocBuilder` (no HTML parser):
  selector matching table tests (≥40 cases), specificity/order/`!important`,
  inheritance of `color`/`font-size` with `em` chains, UA defaults (`<h1>`
  2em bold block, `<a>` blue underline, `<head>` display none, `<li>`
  list-item), `var()` with fallback and cycles, `@media (max-width: 600px)`
  toggling with `MediaContext`, shorthand expansion, invalid declarations
  dropped without losing the rest of the rule, style sharing (two identical
  `<p>` siblings → `Arc::ptr_eq`). Style 5,000 elements against 2,000 rules
  in <100 ms release (`#[ignore]` bench).
* **Non-goals:** `::before/::after` and generated content, animations,
  transitions, transforms, filters, CSSOM, dynamic restyle on hover/focus,
  container queries, `@font-face` loading, counters.

### WP4 — Text (`crates/text/`, `lumen-text`)

* **Responsibilities:** `CosmicTextSystem: TextSystem` on cosmic-text 0.19
  (`FontSystem` + `SwashCache` behind one `Mutex`, created once). Map generic
  families on Windows: serif → Times New Roman, sans-serif → Arial,
  monospace → Consolas, cursive → Comic Sans MS, fantasy → Impact,
  system-ui → Segoe UI; named families by fontdb name match; weight/style
  matching. `shape`: single-line shaping with per-character fallback (each
  glyph carries its own `FontKey`; keep a stable `FontKey ↔ fontdb::ID` table),
  `cluster` = byte offset, break opportunities from `unicode-linebreak`
  (contract rules in `ShapedText::breaks` docs), primary-font metrics.
  `rasterize_glyph` via swash at the key's device size and sub-pixel bucket,
  alpha masks for outlines and RGBA for color emoji. Bounded LRU caches: glyph
  images ≤4 MiB, shaped runs ≤2 MiB (key: text + descriptor). Must not load
  every system font's data at startup (metadata only; mmap).
* **Inputs/outputs:** `FontDescriptor` + `&str` → `ShapedText`/`FontMetrics`;
  `GlyphKey` → `Arc<GlyphImage>`.
* **Acceptance:** tests (skipping gracefully if a system font is missing):
  Arial 16 px ascent ≈ 14.5 ± 1.5, `"Hello"` width > 0 and `"Hello World"` wider,
  bold wider than regular, monospace advances equal, breaks for
  `"hello world"` = `[6]` and `"a\nb"` mandatory at 2, CJK text gets non-zero
  glyph ids via fallback, emoji gets an RGBA image, `'A'` rasterizes to a
  non-empty alpha mask, cache stays under budget after rasterizing 10k distinct
  keys, concurrent `shape` from 8 threads works. Construction + first shape
  adds <20 MB to the process (measured, recorded in a test comment).
* **Non-goals:** web fonts, bidi reordering/RTL layout, vertical text,
  hyphenation, OpenType feature control, subpixel (LCD) AA.

### WP5 — Layout (`crates/layout/`, `lumen-layout`)

* **Responsibilities:** `TaffyLayout: LayoutEngine`. Build a box tree from
  `Document` + `StyleMap` (skip `display:none`, flatten `contents`, wrap mixed
  inline/block children in anonymous blocks, list markers for `list-item`),
  map `ComputedStyle` → `taffy::Style` (block incl. floats and margin
  collapsing, flex, grid, `position` relative/absolute; `fixed` laid out like
  absolute against the initial containing block; tables approximated: table →
  block, row → flex row, cell → flex item with equal-ish distribution).
  Inline formatting contexts are taffy leaves with a measure function running
  **our** inline layout: white-space processing per `WhiteSpace`,
  `text-transform`, shaping via `TextSystem::shape`, greedy line breaking on
  `BreakOpportunity`, letter/word spacing, `text-indent`, `text-align`
  (justify may fall back to start), line height and baseline alignment,
  `vertical-align` sub/super/middle/top/bottom, atomic inlines (`<img>`,
  inline-block/flex) placed on lines, `<br>`. `<img>`: size from `ImageMap`
  intrinsic size, `width`/`height` attributes/CSS, aspect ratio. Emit an
  absolute-coordinate `LayoutTree` (pre-order arena, `document_size` ≥
  viewport). Overflow clipping info is in each fragment's style.
* **Inputs/outputs:** `LayoutInput` → `LayoutTree`.
* **Acceptance:** tests with `fakes::DocBuilder` + `fakes::simple_styles` +
  `fakes::FixedWidthText` (exact numbers are predictable): block stacking and
  sibling margin collapsing, padding/border/box-sizing, percentage widths,
  `margin: 0 auto` centering, wrapping a long sentence at a given width (line
  count and break positions), `text-align: center`, nested inline styles
  producing several text fragments on one line with a shared baseline,
  `white-space: pre` keeps newlines, `<img>` sizing from ImageMap and
  attributes, flex row/column with grow, absolute positioning, `display:none`
  subtree produces no fragments, `hit_test` on the produced tree finds the
  text node. 5,000 paragraphs lay out in <300 ms release (`#[ignore]` bench).
* **Non-goals:** incremental relayout, bidi, vertical writing modes, real
  table layout algorithm, multi-column, `position: sticky` (= relative),
  transforms, fragmentation/printing.

### WP6 — Paint & images (`crates/paint/`, `lumen-paint`)

* **Responsibilities:** `Painter: DisplayListBuilder + Rasterizer`;
  `ImageCodec: ImageDecoder`.
  *Builder:* CSS painting order approximation (per stacking context:
  background/border of the box → negative z-index → in-flow blocks → floats →
  inline content/text → positioned descendants by z-index), canvas background
  propagated from `html`/`body`, `overflow != visible` → `PushClip/PopClip` on
  the padding box, `visibility:hidden` skipped, `opacity` multiplied into
  colors, text decorations (underline/overline/line-through from
  `FontMetrics`) as `Rect` items, list markers already come as text
  fragments.
  *Rasterizer:* tiny-skia 0.12 into a scratch `Pixmap` sized to `dest`
  (reused across calls, reallocated only on resize), cull items outside the
  visible region, AA (rounded) rects, borders (solid/dashed/dotted/double;
  others drawn solid), glyph masks from `TextSystem::rasterize_glyph` at
  `font_size × scale` with quarter-pixel buckets, tinted with item color (RGBA
  glyphs drawn as is), images scaled bilinearly, nested rectangular clips,
  then convert premultiplied RGBA → `0x00RRGGBB` into `FrameBufferMut` inside
  `dest` only.
  *Codec:* sniff magic bytes; PNG (`png`), JPEG (`zune-jpeg`), GIF first
  frame (`gif`), WebP (`image-webp`); 32 Mpx limit before allocating
  (`Error::TooLarge`); output premultiplied RGBA.
* **Inputs/outputs:** `LayoutTree` → `DisplayList`; `DisplayList` +
  `TextSystem` + `FrameBufferMut` + `RasterParams` → pixels; bytes →
  `DecodedImage`.
* **Acceptance:** rasterize hand-built display lists into small buffers and
  assert pixels: solid rect color, alpha blending over background, clip
  limits drawing, `scroll` offsets content, `scale = 2.0` doubles extents,
  `dest` sub-rectangle leaves other pixels untouched, glyph run with
  `fakes::FixedWidthText` paints its boxes in the text color, image item
  scaled. Builder tests from hand-built `LayoutTree`s: background before
  border before text, z-index ordering, clip push/pop balanced, hidden
  skipped. Codec tests on tiny fixtures in `crates/paint/tests/fixtures/`
  (PNG/GIF may be generated in-test with the encoders; check in a tiny JPEG and
  WebP), corrupted data → `Decode`, huge header dims → `TooLarge`.
  Rasterizing a 1920×1080 page of text in <30 ms release (`#[ignore]` bench).
* **Non-goals:** GPU, transforms, filters, blend modes, box-shadow,
  gradients and background images (stretch after MVP), animated GIFs,
  SVG/AVIF.

### WP7 — Page engine (`crates/page/`, `lumen-page`)

* **Responsibilities:** `PageSpawner: TabSpawner`. One named thread
  (`tab-<id>`) per tab running a command loop, the pipeline under
  `catch_unwind` (panic → `LoadFailed` + crash page frame). **Navigate:**
  `LoadStarted` → fetch (`Destination::Document`, `CacheMode::Reload` for
  `LoadKind::Reload`) → `NavigationCommitted(final url)` → dispatch by MIME:
  HTML → `HtmlParser`; `text/plain` → synthetic `<pre>` document; image →
  synthetic image document; other → error page. Collect `<style>` text and
  `<link rel=stylesheet href>` in document order, fetch links (+ one level of
  `@import`) concurrently (≤6 scoped threads), parse with `StyleEngine`,
  compute styles with `MediaContext{viewport, scale}`, `TitleChanged`, layout,
  build display list, `FrameReady`; then fetch + decode `<img src>` (≤6
  concurrent), relayout, second `FrameReady`, `LoadFinished`. Network failure →
  `LoadFailed` + generated error page frame. Same-document `#fragment`
  navigation: no fetch, `NavigationCommitted` + `ScrollTo`. Fragment targets
  (`id`/`a[name]`) also scrolled to after a normal load. **Resize:** restyle
  (media queries) + relayout + new frame. **Input:** `MouseMove` → `hit_test`
  → nearest `<a href>` ancestor → `LinkHovered` (only on change) and
  `CursorChanged` (pointer/text/default); click (down+up on the same link, left
  or middle) → `OpenUrl` with `Disposition` (ctrl/middle → background,
  ctrl+shift → foreground). **Stop:** abandon the in-flight load between
  stages. **SetVisible(false):** stop emitting frames, drop the display list;
  on `true` rebuild and emit one. **Shutdown:** drop state, `Exited`, end thread.
  After a frame, keep only `Document`, `StyleMap`, `LayoutTree`, `ImageMap`,
  stylesheet `Arc`s; drop response bytes. Frames carry increasing
  `generation`. Each frame/frame-skip decision is O(1) messages.
* **Inputs/outputs:** `EngineCommand`s in, `EngineEvent`s out via `EventSink`;
  uses every service in `EngineServices`.
* **Acceptance:** all tests use fakes only: `fakes::MapFetcher`,
  `fakes::ChannelSink`, `fakes::FixedWidthText`, `fakes::SolidImageDecoder`,
  plus test-local fakes for `HtmlParser` (e.g. returns a prebuilt
  `DocBuilder` document per URL), `StyleEngine` (wraps `fakes::simple_styles`),
  `LayoutEngine` (one fragment per element stacked vertically) and
  `DisplayListBuilder` (one `Rect` per fragment). Verify: event order for a
  successful load, error path emits `LoadFailed` then an error-page frame,
  stylesheets fetched and passed in document order, `<img>` fetched and present
  in `LayoutInput.images`, link hover/click events with correct resolved URL and
  disposition, fragment navigation does not refetch, `Resize` produces a new
  frame with the new viewport, hidden tabs emit no frames, `Shutdown` →
  `Exited` and the thread joins, a panicking fake layout yields `LoadFailed`
  without killing the test process.
* **Non-goals:** JavaScript, forms submission, iframes, session history (shell
  owns it), favicons, prefetch/preload, timers/animations, cancellation of
  in-flight sockets (just ignore late results).

### WP8 — Shell & integration (`crates/shell/`, `lumen-shell`, binary `lumen`)

* **Responsibilities:** `src/main.rs` wires real services (already stubbed;
  keep it compiling as packages land — **stub missing pieces behind the
  contracts**, e.g. use `fakes::FixedWidthText` if text is unusable).
  `src/lib.rs` + modules: winit 0.30 `ApplicationHandler` with a user-event
  `EventLoopProxy` implementing `EventSink`; softbuffer 0.4 surface; chrome
  drawn as a `DisplayList` via `Rasterizer` (tab strip with titles, close
  buttons, new-tab button, loading indicator; toolbar with back/forward/reload
  or stop; omnibox with caret, selection, select-all on focus, Enter, Esc,
  inline autocomplete from global history; status bubble). Page area:
  rasterize the active tab's `Arc<DisplayList>` at its scroll offset; scrolling
  (wheel, PageUp/Down, Space, Home/End, arrows) clamped to `document_size`;
  pointer events translated to document coordinates. Shortcuts: Ctrl+T/W,
  Ctrl+Tab/Ctrl+Shift+Tab, Ctrl+1..9, Ctrl+L/Alt+D, Ctrl+R/F5, Alt+←/→,
  Backspace not used. Per-tab session history (entries: URL, title, scroll)
  driving back/forward via `Navigate`; `OpenUrl` handling per `Disposition`;
  global history persisted to `%APPDATA%\Lumen\history.tsv` (append-only,
  capped at 5,000 entries); window title = page title. **Tab lifecycle:**
  live-engine cap 3 (LRU) and 10-min hidden timeout → `Shutdown` + keep
  `TabSnapshot`; lazy respawn + `Resize` + `Navigate` on activation; restore
  scroll after the first frame; `SetVisible` on tab switches; HiDPI via
  `scale_factor` → `Resize{scale}`. CLI: `lumen [url…]` opens tabs.
* **Inputs/outputs:** OS events → `EngineCommand`s; `EngineEvent`s → UI state
  and pixels.
* **Acceptance:** pure-logic modules unit-tested without a window: omnibox
  input → URL/search classification (`example.com`, `localhost:8080`,
  `foo bar`, `file:///C:/x.html`, `http://[::1]/`), session history
  back/forward/new-branch semantics, discard policy (given access times and
  visibility → which tabs to shut down), history file round-trip and cap, tab
  model (open/close/activate ordering, closing last tab opens a new one). A
  test-local fake `TabSpawner` (thread that answers `Navigate` with a canned
  frame) drives the tab manager end-to-end without winit. Manual check:
  `cargo run --release -p lumen-shell -- https://example.com` renders, and the
  §1.5 RAM table is measured and recorded in `crates/shell/MEMORY.md` once all
  packages are in.
* **Non-goals:** bookmarks, downloads, settings UI, extensions, devtools,
  multiple windows, tab drag-reorder, private mode, find-in-page, zoom
  (stretch), session restore across restarts (stretch).

---

## 5. Rules for parallel agents

1. **Ownership is exclusive.** Edit only files under your package's path.
   Never edit `crates/common/`, root `Cargo.toml`, `Cargo.lock` by hand, or
   another package's crate. Integration (WP8) edits only `crates/shell/`.
2. **The contract crate is frozen.** If a contract is wrong or missing
   something, append an entry to §7 below (append-only, under your WP
   heading; never edit others' entries) and message Main. Until Main applies
   it, work around it inside your own crate. Main applies accepted changes and
   updates every affected stub so the workspace keeps compiling.
3. **Dependencies.** Only crates listed in §2 via `x.workspace = true`, in your
   own `Cargo.toml`. Need another crate (including dev-dependencies)? Request it
   in §7. Never depend on another package crate, not even as a dev-dependency:
   use `lumen_common::fakes` or test-local fakes.
4. **Keep public entry points.** The type names and `new()` signatures listed in
   §3 are used by `crates/shell/src/main.rs`; don't rename or change them.
   Everything else in your crate is yours to design (keep other items private
   or `pub(crate)` unless tests need them).
5. **Your tests stay green:** `cargo test -p lumen-<pkg>` and
   `cargo clippy -p lumen-<pkg> --all-targets` without warnings before you
   finish. Never run workspace-wide formatters or fixers (`cargo fmt` without
   `-p`, `cargo clippy --fix --workspace`); format only your crate
   (`cargo fmt -p lumen-<pkg>`).
6. **Shared build directory.** All agents share `target/`; cargo serializes
   with a file lock ("Blocking waiting for file lock" is normal). Don't
   `cargo clean`.
7. **No `unsafe`** in engine crates (`#![forbid(unsafe_code)]` in each
   `lib.rs`; two exceptions: `lumen-script`'s `eval_stripped`, see §2.1, and
   `lumen-media`'s `sys` module, which wraps Media Foundation/WASAPI COM calls
   under `#![deny(unsafe_code)]` + `#[allow(unsafe_code)] mod sys`); the
   shell may need it only if winit/softbuffer require it (they don't for
   normal use).
8. **RAM discipline:** no unbounded caches; every cache documents its byte
   budget; no per-tab copies of shared data; prefer `Arc` sharing to cloning
   large values; don't keep raw response bytes after parsing.
9. **Commits:** commit only your own files, with subject `WPn: …`.
10. **Done** = acceptance criteria above met, tests green, public API documented,
    `PLAN.md` §6 status line for your WP updated (only your line).

## 6. Status

| WP | Status |
|---|---|
| WP0 Contracts | done — scaffold compiles (`cargo check --workspace`) |
| WP1 Networking | done — shared ureq agent (rustls, gzip/br, cookies), ≤10 redirects, 30 s timeouts, 32 MiB limit; data:/file:/about:; 8 MiB LRU cache; 27 tests (in-test HTTP server) |
| WP2 HTML parser | done — html5ever arena sink, charset sniffing (BOM/hint/meta prescan/UTF-8), 31 tests; 1 MB parse ≈40 ms release |
| WP3 Style | done — own selectors (incl. :is/:not/:where/:nth-*(of S)), cascade (origins, !important, specificity, inline, presentational hints, revert), UA sheet, var()/cycles, calc/min/max/clamp, @media/@supports/@import/@layer, shorthands, style sharing; 44 tests; 5,000 elements × 2,000 rules ≈28 ms release |
| WP4 Text | done — `LumenTextSystem` (shared fontdb/harfrust/swash state, per-char fallback, UAX #14 breaks, glyph ≤4 MiB / shape ≤2 MiB LRUs); tests + clippy clean; init + first shape ≈0.13 MB private |
| WP5 Layout | done — box tree (anon blocks, inline splits, lists, replaced elements, approximate tables), taffy low-level API for block/float/flex/grid/positioning, own inline layout (white-space, justify, baselines, vertical-align, floats); 36 tests; 5,000 paragraphs ≈45 ms release |
| WP6 Paint & images | done — Appendix-E painting order (stacking contexts, z-index, floats, atomic inline-blocks, CB-aware overflow clips), group opacity into colors and image alpha, tiny-skia rasterizer with reused scratch pixmap, PNG/JPEG/GIF/WebP codec (32 Mpx limit, premultiplied); 59 tests; 1080p text frame ≈9 ms release |
| WP7 Page engine | done — per-tab threads, ≤6 parallel subresources, catch_unwind crash page, fragment nav, cancel semantics (§7 accepted); 26 tests |
| WP8 Shell & integration | done — winit/softbuffer shell, self-drawn tab strip/toolbar/omnibox (inline autocomplete)/status bubble, shortcuts, per-tab back/forward with scroll restore, `%APPDATA%\Lumen\history.tsv` (cap 5,000), ≤3 live engines + 10-min hidden discard; `about:settings`/`about:bookmarks` and cross-browser import (cookies, bookmarks, history) via `crates/import/` (own SQLite reader + JSON parser + AES-GCM, no new crates); 41 tests; RAM in `crates/shell/MEMORY.md` |

Integration order once packages land (WP8 drives it): net + html + page →
first text-only frame; + css + text + layout → real rendering; + paint
images → MVP; then RAM measurement (§1.5) and tuning.

### Phase 2 status

| WP | Status |
|---|---|
| P2-0 Contracts | done — §2.1 engine decision; §8.3 contract revision applied to `crates/common` (+ `fakes`); `crates/script` scaffold (`ScriptEngine::new()`, inert contexts); every caller adapted behaviour-preservingly (JS stays off: `main.rs` passes `script: None`); `cargo check/test/clippy --workspace --all-targets` green (279 tests) |
| P2-Script | done — QuickJS-NG runtime+context per document (64 MiB heap, 2 MiB GC threshold, 1 MiB stack, 5 s interrupt per entry); native core on `NodeId`s + JS prelude with lazily loaded chunks (DOM, events with capture/bubble/inline handlers, timers/rAF, fetch/XHR on helper threads with CORS/preflight/mixed content, modules, localStorage/sessionStorage, cookies, location/history, dialogs, rate-limited console, MutationObserver, URL/TextEncoder/FormData/Blob); wrapper identity + recycling of unreferenced detached subtrees; 44 tests (+1 ignored RAM probe); empty context 0.49 MB heap, 300 KB library +2.4 MB heap |
| P2-Page | done — `DocState` in `Rc<RefCell<…>>` as `ScriptHost` (flushing `computed_style`/`layout_rects`, popup gate, blocking `dialog()` queueing commands); lazy `ScriptContext` (scripts, inline `on*` handler about to fire, `javascript:` URL); steps 3–8 incl. 200 ms intermediate frame, `document.write` scripts (via a fragment-marking `HtmlParser` wrapper; `innerHTML` scripts never run); `recv_timeout` loop (timers, rAF ≤ 60 Hz visible-only, ≤ 1 frame/16 ms, 10 ms fetch polling), hidden → `set_visible(false)` + GC, no frames/rAF; change log → inserted scripts/sheets/links/images/`<base>`/`<title>`/`:visited` → `restyle` → relayout or repaint (fragment style retargeting) → one coalesced frame; background loader (≤ 6 helpers) for images/inserted scripts/sheets; trusted mouse/key/focus events, enter/leave, dblclick, Tab navigation + `:focus-visible`, Enter on links, `KeyUnhandled`; `ScrollPosition`/`SetFocus`/`SetColorScheme`; pushed-URL traversal (`popstate`/`hashchange`), `:target`; CSS Syntax decoding (encoding_rs), media lists via `parse_stylesheet`, nested `@import` ≤ 4 + cycles; `srcset`/`sizes`/`<picture>` with refetch on resize; 50 tests (14 unit + 36 integration) + clippy clean |
| P2-HtmlNet | done — html: `parse_fragment` (html5ever fragment algorithm into the caller's arena, context = real element or `<body>` stand-in, nearest `<form>`, quirks inherited, scripting on; helper slots recycled), `serialize` (iterative, escaping, void/raw-text, namespaced attrs); net: `document.cookie` over the shared jar (HttpOnly hidden, HttpOnly writes refused, domain/path/Secure/expiry), redirects followed in `lumen-net` so every hop's `Set-Cookie` keeps `HttpOnly`/`Secure` (ureq's own storage drops them), `Credentials::Omit` via a lazily created cookie-less agent, PUT/DELETE/PATCH/OPTIONS tested end to end |
| P2-Style | done — state pseudo-classes (`:visited` colors only), `:has()`, `:dir()`, CSS nesting, pseudo-elements + `content`/counters (sparse), incremental `restyle` (per-sheet invalidation maps with compound filters, in-place, damage classification), `select`/`matches`/`media_matches` (LRU ≤ 256 entries / 256 KiB), sheet/`@import` media, `CalcLength`, real `ch`/`ex`, elliptical radii, `color-scheme`/`light-dark()`/system colors/dark UA defaults (+ `<meta name=color-scheme>`), grid names/areas/auto-repeat/`fit-content()`, table props + `cellspacing`, `direction`/`unicode-bidi` + `dir`; 68 tests (200-seed restyle ≡ recompute property test); release: 5,000 × 2,000 compute ≈ 35–50 ms, hover restyle ≈ 2.7 ms |
| P2-Layout | done — exact `CalcLength` (taffy calc handles → `resolve_calc_value`), `fit-content()`/`repeat(auto-fill/fit)` tracks, `direction` → taffy; pseudo boxes (`::before`/`::after` inline/block/atomic/out-of-flow, `::marker` content/none, `::first-line` re-shaped + re-broken first line, `::first-letter` inline or floated), counters (`list-item` implicit, `ol start`/`li value`, `counter()`/`counters()`) and quotes in tree order; real tables (wrapper + grid, anonymous table objects, `colspan`/`rowspan` slot grid, `<col>` widths, auto + fixed column algorithms, row heights, cell `vertical-align` via intrinsic padding, `border-spacing`, collapsed borders, captions by side, thead/tfoot order, RTL columns); UAX #9 bidi (`unicode-bidi` incl. embed/isolate/override controls, level runs shaped per direction, per-line L2 reordering, `bidi_level`, `start`/`end` alignment); inline `position: relative`, inline containing blocks for abspos (`compute_oof_layout_for_area`), line-box `vertical-align: top/bottom`, floats anchored on their line; whole-px snapping; root fragment ≥ viewport; 66 tests + clippy clean; release (under concurrent builds): 5,000 paragraphs ≈ 73–90 ms, 200×10 table ≈ 25 ms |
| P2-TextPaint | done — RTL shaping (harfrust direction + script per font run, runs reversed for RTL → visual order, descending clusters, mirrored brackets, per-glyph fallback kept; direction in shape-cache and shape-plan keys; budgets unchanged); paint: `CornerRadius` resolved against the border box + CSS overlap reduction, elliptical rects/borders (padding-edge inner curves), anti-aliased rounded `PushClip`s via one reused analytic coverage mask (nested rounded/rect clips intersect), rounded clips for `overflow` + radius and rounded `<img>`, dark canvas `#121212` (`lumen_paint::DARK_CANVAS`); scratch buffer keeps the largest recent dest and draws into a prefix (one `Painter` can serve page + chrome); text 29 + paint 71 tests; 1080p text frame 12–21 ms release (machine shared with other builds) |
| P2-Shell | done — `script: Some(ScriptEngine)` unless `--disable-javascript`; `:visited` = sorted `Vec<u64>` URL-key set mirrored by global history (startup, visits, imports, evictions); key routing (shortcuts → omnibox → dialog → page `KeyDown`/`KeyUp`/`Text`, scroll keys only on `KeyUnhandled`); `SetFocus`/`ScrollPosition` (≤ 1 per frame, per document)/`SetColorScheme` (spawn + `ThemeChanged`); tab-modal alert/confirm/prompt (pending on hidden tabs, cancel on close/discard, dropped on navigation); console → stderr; `HistoryUpdate`/`HistoryTraverse`/`CurrentTabReplace`; one shared `Painter`; 61 tests (46 unit) + clippy clean; RAM with JS on (`crates/shell/MEMORY.md`): blank 18.8, example.com 20.2, Wikipedia 81–85 (**over 80**), 10 tabs 153.5 MB (**over 150**) — JS cost exceeds the §8.1 budget in the engines |

Phase 2 integration order (P2-Shell drives it): P2-HtmlNet + P2-Script +
P2-Page → JS runs with fakes elsewhere; then P2-Shell flips
`EngineServices.script` to `Some(ScriptEngine)` and adds the UI plumbing;
P2-Style / P2-Layout / P2-TextPaint land independently at any time; last,
RAM measurement with JS (§8.1) and tuning.

### Phase 3 status

| WP | Status |
|---|---|
| F3-0 Contracts | done — §9 design; §9.3 contract revision applied to `crates/common` (+ `fakes::MapFetcher::request_log`, unit tests for `InputType`/`TextSelection`/control table); `unicode-segmentation` sanctioned (§2, already in the lock file); every caller adapted behaviour-preservingly (POST bodies dropped → GET, new events/commands ignored, new pseudo-elements never computed, `Icon` not drawn); `cargo check/test/clippy --workspace --all-targets` green |
| F3-Page | done — `forms` (owners, fieldset disabledness, value modes/sanitization, radio groups, option selectedness, constraint validation + messages, entry list, urlencoded/multipart/text-plain, GET/POST plans, reset) + one-pass flag sync (before first style, every rendering update, `form_sync` via `pending_changes`; 11k nodes/1k inputs ≈ 0.11 ms release); `editing` (UAX #29 graphemes/words, undo ≤ 100 steps/64 KiB with word grouping, maxlength in UTF-16, number filter); keyboard/pointer editing with `keypress`→`beforeinput`→`input`, `change` on blur/Enter, `select`, copy/cut/paste (`RequestPaste`/`Paste`, `clipboard_text`), password refuses copy; trusted-click activation in the page (checkbox/radio pre-activation + revert, submit/image/reset, labels, `<summary>` toggles `<details>` + `toggle`, select popup/list box/type-ahead, range drag/keys); implicit submission, interactive validation (`invalid`, focus, `ValidationMessage`), `OpenUrl{post}` with `formaction/method/enctype/target`; `Navigate{post}` as POST (`NoStore`, Content-Type, Referer/Origin); `TextInput` (caret from `text_control`, caret-only moves without relayout, used-scroll write-back), autofocus + focus scrolling; every `ScriptHost` form method; control flag changes (CHECKED/INDETERMINATE/DISABLED/FOCUS_VISIBLE/PLACEHOLDER_SHOWN) relayout regardless of style damage; 25 form integration tests + unit tests; `ControlState` 72 B, none for untouched controls |
| F3-Script | done — JS control state removed: `value`/`checked`/`selected`/`selectedIndex`/`indeterminate`/selection over `ScriptHost` form methods + `ElementState` flags (`forms.rs` natives `F`, built on first use; UTF-16 ↔ byte offsets); trusted clicks run no default action in script (page does them, `<summary>` included); `el.click()` does checkbox/radio pre-activation with revert, buttons, labels, links, `<summary>`; `requestSubmit`/`checkValidity`/`reportValidity`/`reset` fire `invalid`/`submit`/`reset` then `submit_form`/`show_validation_message`/`reset_form`; `form.submit()` → `submit_form` (POST); `FormData(form, submitter)` from `form_entries`; `form.elements`/`form[name]`/`form[i]` (LegacyOverrideBuiltIns proxy, `RadioNodeList`); `ValidityState`, `valueAsNumber`, `stepUp/Down`, `setRangeText`, `select()`; `InputEvent.inputType`, `SubmitEvent.submitter`, `ClipboardEvent.clipboardData`/`DataTransfer`, `navigator.clipboard.writeText` → `SetClipboard`; `form_sync` before selector matching; `pattern_matches` (saved `RegExp`, `v` flag, LRU ≤ 16); new lazy `forms` chunk (+0.15 MB heap when used; `dom` chunk 0.35 → 0.31 MB); empty context ≈ 509 KB; tests/forms.rs (14) |
| F3-Style | done — UA control sheet (light/dark), appearance/accent-color/caret-color, form pseudo-classes from flags, ::placeholder/::selection, 16-bit state invalidation; tests/forms.rs |
| F3-Layout | done — `control.rs`: `<input>` (not `hidden`; `image` with a decoded image stays a replaced image), `<textarea>`, `<select>` are atomic replaced-like `Control(Widget, ElementState)` boxes (natural size from `size`/`cols`/`rows` × average char width, line height, widest option label + arrow area, button labels, 13 px checks, 129×16 range; CSS sizes win, no natural aspect ratio; text baseline); inner text in an anonymous IFC laid out after the main pass with the final width (`pre`/`pre-wrap`, value byte ranges, `::placeholder`, `•` per grapheme, button/file/select labels); stored scroll applied; focused text control: `::selection`/UA highlight boxes + selected-text color, caret stops per visual line, used scroll keeping the focus visible → `LayoutTree::text_control`; list boxes emit visible option rows (checked highlighted); tests/forms.rs; 5,000 paragraphs + 1,000 inputs 60 ms release (5,000 paragraphs 61 ms) |
| F3-Paint | done — `Control` fragments paint like boxes, then the widget (checkbox accent fill + `Check`/`Dash`, radio accent disc/field gap/dot, `ChevronDown` at the inline-end of the content box in the text color, range track + accent progress + round thumb; native field frame for unchecked checkbox/radio without a CSS border; accent = `accent-color` or `#0075FF`/`#99C8FF`; the fragment's `ElementState`: `DISABLED` ⇒ `GrayText` accent + faded frame, `FOCUS_VISIBLE` ⇒ 2 px accent ring 1 px outside checkbox/radio/range); children always clipped to the (rounded) padding box; `DisplayItem::Icon` rasterized as AA stroked tiny-skia paths in the centred square; no new caches; 1080p text frame 11 ms release |
| F3-HtmlNet | done — parser `associate_with_form` → `parser_form` (misnested only); POST semantics verified by `post_navigation_semantics` |
| F3-Shell | done — `caret` (530 ms blink state machine, active only with window+page+tab focused and no dialog/list/preedit; pixel overlay saving ≤ one caret rect, damage-only `present_with_damage`), IME (`set_ime_allowed` only for non-password text controls, cursor area at the caret, preedit overlay, commits → `Text`), `popup` (shell-drawn `<select>` list: ≤ 20 rows + scroll bar, above/below placement, hover/click, ↑↓/Home/End/PgUp/PgDn, type-ahead, Enter/Tab/Alt+↑↓/F4/Space choose, Escape/outside click/wheel-scroll/tab switch/deactivation/navigation dismiss → `SelectPopupReply`), validation bubble (≤ 2 lines, 5 s, hidden by key/press/scroll/navigation/tab switch), `SetClipboard`, `RequestPaste` → helper-thread paste → `Paste` to the requesting engine, `OpenUrl{post}` → `Navigate{post}` for all dispositions (deferred for unloaded background tabs), session entries keep `Arc<PostData>` ≤ 64 KiB, "Resend form data?" on reload/back/forward, respawned tabs and redirected/replaceState'd entries load as GET; 68 unit + 12 integration tests, clippy clean; e2e (posted messages to lumen's HWND + `PrintWindow`) JS off and on: local fixture (text/textarea/checkbox/radio/select/POST echo/resend/validation/GET), DuckDuckGo HTML search, Wikipedia search; RAM and §9.4 in `crates/shell/MEMORY.md` (typing growth and typing latency over budget, see there) |

Phase 3 integration order (F3-Shell drives it): F3-Page + F3-Script land
together (trusted-click activation moves from script to page, §9.2
"Activation"; with only one of them in, checkboxes toggle twice or never
with JS on); F3-Style + F3-Layout + F3-Paint make controls visible; F3-HtmlNet
any time; then F3-Shell wires caret/IME/popup/bubble/clipboard/POST history
and re-measures RAM (§9.4).

### Phase 4 status

| WP | Status |
|---|---|
| P4-0 Contracts | done — §10 design + §10.1 profiling baseline; §10.6 contract revision (`prefs`/`EngineServices::prefs`, `Request::top_level`, `ReportMemory`/`Memory(TabMemory)`, `StyleEngine::restyle_sheets`, `DisplayListBuilder::patch`, `windows-sys`/`bytemuck` sanctioned, `NetFetcher::{with_prefs, clear_cache, cache_bytes, clear_cookies}` + DNT/GPC headers); shell split into owner files with landed hooks (`frame`, `sys`, `theme`, `settings`, `newtab`, `app_frame`, `app_settings`); `examples/probe.rs`; `cargo check/test/clippy --workspace --all-targets` green (692 tests) |
| P4-Frame | done — undecorated window with DWM shadow + Windows 11 round corners; `sys` subclass (`SetWindowLongPtrW`, original procedure first, restored on destroy; every `unsafe` with `SAFETY:`): `WM_NCHITTEST` from `HitRegions` in device px (DPI-aware side/bottom border, 5 CSS px top band, 16 CSS px corners, none while maximized; maximize button → `HTMAXBUTTON` for Snap Layouts; empty strip incl. the 6 px above the tabs → `HTCAPTION`), NC hover/press/click of the maximize button → `UserEvent::Frame`, DWM immersive dark mode per theme; `draw_caption` (minimize, maximize/restore two squares, close X, theme hover/pressed, red close hover, inactive icon color); `app_frame`: close posts `WM_CLOSE` (same path as Alt+F4, session saved), `maximized` per resize, focus redraw, regions re-sent on DPI change, fallback move/resize/cursors/double-click if the subclass is missing; 4 unit tests (caption geometry, hit map at 1.5×, no band while maximized, red close). Real exe (posted messages + `PrintWindow`): strip is the top row, no caption band; `SC_MAXIMIZE` → client = work area (−8,−8…1928,1088 window, 1920×1080 client), restore glyph; `SC_RESTORE`; `WM_CLOSE` exits. RAM +0 |
| P4-Themes | done — six palettes (Light, Dark, Ocean, Forest, Rose, Midnight) + Follow-system in `theme::resolve`; every `chrome.rs` color is a theme field (tabs, strip active/inactive, toolbar, omnibox, dialog, select list, status/validation bubbles, page notice, IME preedit; a source-scan test keeps color literals out); bookmarks bar (28 px row, equal slots 96–160 px, ellipsized titles, overflow hidden, hover); themed `about:newtab` (≈ 1.6 KB, GET search form to the configured engine, no script/images, `color-scheme` meta); tests: WCAG ≥ 4.5:1 text / 3:1 icons on every palette, dark palettes `scheme == Dark`, every builder × every theme paints only palette colors, bar layout/hits/ellipsis, new-tab size/escaping. RAM: one `Theme` (≈ 160 B) in `App` and `Pages`, 0 B per tab |
| P4-Settings | done — `settings.tsv` load/save (`version\t1` first, list keys repeat, unknown keys kept in file order incl. tabs, bad value → that key's default, numbers clamped, newer versions read, atomic temp + rename, written only on change); `about:settings` engine-rendered and themed (`ntp_*`/`surface*`/`accent`/`highlight` colors, `color-scheme` meta): Appearance (theme preview picker with palette swatches, zoom select, bookmarks bar), On startup (new tab / continue / pages with text fields), Search engine (DDG HTML, DDG, Google, Bing, Wikipedia, custom `%s` template), Privacy and security (3rd-party cookies, DNT, GPC + "Clear browsing data" history/cookies/cache), JavaScript (live via `prefs`; `--disable-javascript` notice), Performance and memory (live-tab cap 1–16, discard timeout, throttling), Import, About (version, process private bytes, per-tab `TabMemory` table + Refresh); one GET form per section with hidden `section` (absent checkbox = off), no script, everything escaped. Bridge: `about:settings?…`/`about:import?…` applied only from `is_internal(tab, epoch)` documents, dropped from web tabs/stale epochs, every POST to an internal page dropped; result replaces the settings entry (no history growth). Live apply: prefs, discard policy, zoom, omnibox + new-tab search template, theme, bookmarks bar (`Pages::bar_items`: other browsers' bar folder, else first 20). `session.tsv` at exit; Continue restores lazily (only the active tab loads) with the saved active tab. `GlobalHistory::clear` (+ `:visited`, file removed). `main.rs`: script engine always unless `--disable-javascript` (lumen-page reads `prefs.javascript`). Tests: 4 `settings_forms` (every rendered form round-trips to the settings it shows, each section applies only its fields, theme links/actions, no `<script`/escaping) + unit tests (file round trip/forward compat/bad values/missing file, every section incl. absent checkboxes, actions, search templates `%s`-encoded, session round trip, history clear, bar items, bridge: internal applies, web tab/stale epoch/POST dropped, `is_internal` false after leaving settings). Measured (release, `pages_render -- --ignored settings_page_memory`): `about:settings` loads in 19 ms, +0.34 MB private while open, −0.06 MB after leaving (target ≤ 2 MB / 0). Manual `PrintWindow` run left to P4-Integration |
| P4-Shell | done — **zoom**: `set_page_zoom` drives viewport (`device/(scale×zoom)`), engine scale, page raster scale, `PageMap` for input/caret/IME/popup/bubble (chrome unzoomed; wheel deltas ÷ zoom). **Redraw**: `Redraw::{Page,Full}` — page-only events (frames, scroll, link hover, bubbles, select list, dialogs, preedit) skip chrome build/raster; page-only frames diff the new display list against the shown one (common prefix/suffix, clip scopes) and raster + `present_with_damage` only the changed device rect (+ caret); `CursorChanged` no longer redraws. Real exe, Wikipedia JS on, 25 keys posted to lumen's HWND (`examples/typing.ps1`, `LUMEN_TRACE_FRAMES=1`): key→presented p50/p90 12.9/14.4 and 12.4/14.8 ms (full redraw, same build otherwise) → 10.2/11.2 and 10.3/11.0 ms; per frame 4.7–5.1 ms → 2.2 ms (≈ 3–6 K px damaged per key). **Residue**: embedded manifest (`build.rs`, replaces MinGW's `default-manifest.o` via `-B`; segment heap + PerMonitorV2 + longPathAware): real exe Wikipedia settled 70.5/70.2 → 63.7/62.6 MB; probe settled +56.5/+57.7 → +52.1/+52.2 MB, close-tab residual over new-tab 29.7 → 24.3/24.7 MB (probe's own frame excluded); what stays: 7.7 MB live (HTTP cache 2.4, shape cache 2.0, glyphs 0.2, ≈ 3 process-wide) + ≈ 17 MB committed-free segment-heap fragments; `HeapCompact` returns 2.6 MB → `sys::compact_heaps` 2 s after the live-engine count drops; `HeapOptimizeResources` 0 on the segment heap; clearing the HTTP cache frees 3.0 MB more. Post-close cleanup (`Compaction`) also calls `CosmicTextSystem::trim_caches` when no live web engine remains (`TabManager::live_web_count` == 0): probe, Wikipedia closed + 3 s, residual over new-tab 19.1/20.2 MB (compaction only) → 16.7/17.1 MB (trim + compaction, 0.7–0.8 ms). Idle CPU 0 ms/20 s (blank, Wikipedia). Tests: zoom mapping (2× click, caret device rect), redraw plan, event classification, list damage, device region, compaction/trim schedule, `live_web_count`. |
| P4-Style | done — whole-document restyles on Wikipedia JS on came from (1) `class` changes on `<html>`/`#bodyContent` (`client-nojs`→`client-js`) whose descendant selectors marked whole subtrees, (2) `Children` of `<head>` (every inserted `<script>`/`<link>`) forcing a full restyle, (3) `Children` of `<html>`/`<body>` marking every child subtree, (4) sheet insertions → `compute_styles`. Now: descendant/sibling invalidation sets (selectors bucketed by a necessary subject feature; `class`/`id` changes check the selector minus the changed name), head changes only re-check `<meta name=color-scheme>`/base URL, `DomChange::Inserted` (§7) marks inserted subtrees and structural selectors decide the rest, `:has()` anchors only if they can be subjects, the walk skips clean subtrees, `var()`-free elements skip inherited custom-property changes, own custom properties cached per document; `restyle_sheets` diffs sheet sets (added/removed sheets' rules matched once, removed sheets' maps for DOM changes, index rebuilt). Restyle ≡ recompute property tests (200 seeds DOM, 120 seeds sheet insert/remove/reorder + DOM) with mutation-checked structural/exact/anchor/skip paths; 75 tests + clippy clean. Probe (Wikipedia JS on, release, 3 runs vs 2 before): style in first 9 s (`compute`+`restyle`+`restyle_sheets`; with select/parse) 874–981 → 126–136 ms (147–159); search click → `TextInput` 334–354 → 12–16 ms (style in the 4 s after ≈ 590 → 27–31 ms); per-key restyle p90 6.2–12.6 → 4.6–5.3 ms; 5,000 × 2,000: compute 35 → 29–30 ms, worst hover 0.97 → 0.35–0.64 ms |
| P4-LayoutPaint | done — **raster in place**: `Painter` has no pixel scratch; `rasterize` views the destination rows of the `u32` window buffer as RGBA bytes (`bytemuck`), fills/draws only the destination columns and swizzles them to `0x00RRGGBB` in place (pixels outside `dest` never written; anti-aliased paths crossing a narrow destination's side edge are cut through a path-sized temp so results stay identical); `tests/raster_exact.rs` hashes 7 scenes (all item kinds, clips/masks, the codec fixtures, sub-rect/overlay/fractional/clamped destinations, scale 1–2) recorded with the old scratch path — pixel-exact — plus sub-rect == dest-sized buffer with untouched surroundings. 1080p text bench (release, `bench_full_hd_text_page`) 9.1–12.4 → 7.1–9.3 ms; probe Wikipedia viewport warm raster 4.5–6.0 → 3.4–5.1 ms; real exe blank tab (`measure.ps1`, all phase-4 packages in) 18.8 → 11.0–11.1 MB. **`DisplayListBuilder::patch`**: each build/patch records per thread the item ranges of stacking contexts, positioned/control atomic boxes and block controls' deco/content calls plus a key per clip push (≈ 40 B/call); a patch re-paints only the outermost abs/fixed ancestor-or-self of each root (or the text control) and recomputes the clip transitions at both seams; declines on any mismatch (other list, unknown root, overlapping calls). `tests/patch.rs`: random trees (positioning, z-index, opacity, floats, masks, transforms, background images, clips, controls) with chains of subtree/control edits — patched == fresh build (114,480 edits / 30k seeds checked once; 400 seeds in CI, ≥ 70 % patched). Probe typing 25 keys JS on: display 6.2–6.5 / 7.8–7.9 ms (full build) → `display_patch` p50 0.8–0.9 / p90 1.2–1.3 ms; engine `FrameReady` p90 11.8 ms. **Layout misses**: changes reported under `<head>` (script/typeahead inserting `<script>`/`<link>`/JSONP while typing) had no boundary → full layout (the 46–50 ms key [INFERENCE: matches; not reproduced]); `relayout_subtrees` now treats roots in undisplayed subtrees (no style or `display: none` ancestor-or-self, not inside select/datalist/option/textarea) as no-ops — probe typing: 0 full layouts per 25 keys (2 runs). Remaining misses are in-flow changes (Wikipedia header/TOC/navbox), not provably safe to widen. Fragment `Vec` growth in both splices bounded to `delta + len/16` instead of doubling (P4-ScriptPage measured layout 4.33 → 7.25 MB while typing). |
| P4-ScriptPage | done — `prefs.javascript` read once per navigation (`Engine::scripting_for`; off → parser scripting off so `<noscript>` renders, `DocState::scripting` false, no context, inline handlers inert); `about:settings`/`bookmarks`/`newtab` (any query) never get a context; `navigator.doNotTrack` (`"1"`/null) and `globalPrivacyControl` from prefs per document; hidden-tab timer throttling follows `prefs.throttle_background` live; `Request::top_level` on the document request and every page/script subresource request (`FetchCx::get`, module/`toString` refetch); `ReportMemory` → one `Memory(TabMemory)` (dom/style/layout/display/images estimated from capacities, `Arc`s once, + `heap_bytes`); sheet-set changes call `restyle_sheets` (unchanged sheet lists skip it); `DisplayListBuilder::patch` on a copy of the last list after incremental relayouts only (roots = union since that list). Optimizations: CSS images no style names any more are dropped; `<img>` loads relay out the parent subtree, not the whole page; fragment vector headroom capped at 1/8 after splices; script heap collected 1 s into an input burst, in a ≥ 150 ms input pause (QuickJS waits for 1.5× growth). Probe, in-process, Wikipedia JS on, 25 chars: **typing RAM +10.86 / +13.53 MB → +3.33 / +3.59 / +3.39 MB** (`TabMemory.layout` 4.33→7.25 MB before vs 4.34→4.54 after; script 15.3→18.8–20.5 vs 15.0→15.0); **search click → `TextInput` 1,203 / 212 ms → 247 / 46 / 46 ms** (most of the gain comes from P4-Style's `restyle_sheets`; the machine was loaded during the early runs). Typing on a quiet machine: `TextInput` p50/p90 5.1/6.3 ms, `FrameReady` 8.8/11.3 ms. 11 new engine tests (`tests/phase4.rs`) + 2 script tests |
| P4-NetText | done — **net:** third-party cookie blocking per hop via `Request::top_level` (`site.rs`: site = last two labels, three under 66 built-in multi-part suffixes like `co.uk`; IPs whole; PSL-free approximation documented), redirects to non-http(s) schemes fail (`Error::Network("redirect to a about: URL refused")`); tests: third-party/first-party/redirect hop/live pref toggle, DNT/GPC iff prefs, redirect to `about:settings`/`about:blank`/`file:`/`data:`/`javascript:` refused, `clear_cache`/`cache_bytes`/`clear_cookies` (+ file). **text:** font scan on a background thread started by `CosmicTextSystem::new` (one `LazyLock` database, first user waits for it): `new` 12.2–14.7 ms → 0.06–0.16 ms (`examples/init_probe`, release), probe 0.0–0.1 ms; shaping unchanged (tests). Shape cache: hit/miss counters in `CacheUsage`; entries packed (12 B/glyph, 4 B/break, boxed): Wikipedia JS on (load + 8 s + 25 keys, probe) hit rate 63 % (≈ 59,000 misses; text needed ≈ 2.5 MiB > 2 MiB budget, LRU walked in document order) → **98.3 %** (≈ 3,077 misses) with `SHAPE_CACHE_BUDGET` 2 → **1.5 MiB** (1.22 MB used); 1 MiB falls back to 62 % (not taken). `CosmicTextSystem::trim_caches()` (drops the shape cache): after closing the Wikipedia tab −4.3/−8.5/−4.4 MB private (3 runs). HTTP cache not trimmed on close (would cost reload/back hits; clearing it measured −3.1…−6.1 MB). html: no changes. `cargo test`/`clippy --all-targets` clean for lumen-net, lumen-text, lumen-html |
| P4-Integration | done — real release exe, messages posted to lumen's HWND + `PrintWindow` only, fresh `%APPDATA%`: frameless strip (no caption band), `WM_NCHITTEST` max button/strip/bottom-right/top = `HTMAXBUTTON`/`HTCAPTION`/`HTBOTTOMRIGHT`/`HTTOP`, maximize (client = work area, restore glyph)/restore/caption close (exit 0, session saved); all 7 themes live; every settings section live + persisted across restart (theme, zoom 125 %, bookmarks bar, Continue (3 tabs, active index), search engine (omnibox + "Search Google" on the new tab), clear history/cookies/cache, third-party cookie blocking, DNT/GPC headers + `navigator`, JS off → next navigation renders `<noscript>`, live-tab cap 1 → discard, 1-minute discard timeout); bridge drops `about:settings?theme=…` links and forms from web pages; Wikipedia search typing; About per-tab memory. Fixes: new-tab placeholder shows the engine name; `FRAMELESS` switch and an unused `set_regions` parameter removed; `<noscript>` shown as raw markup with JS on → `MediaContext::scripting` (§7). Every §1.5/§10.7 target met (blank 11.1, example 12.7, Wikipedia 61.5–62.6, typed 65.9, 10 tabs 114.1 MB; typing p90 8.3 ms; first frame 56–76 ms) except exe size (needs `strip = "symbols"`: 16.54 → 12.32 MB) and settings close residue +0.5 MB; details in `crates/shell/MEMORY.md`. 773 tests pass, clippy clean |

Phase 4 integration order (P4-Integration drives it): P4-Frame, P4-Themes,
P4-Settings and P4-Shell land independently (all hooks exist); P4-Settings
switches `main.rs` to "script engine unless `--disable-javascript`" only
after P4-ScriptPage reads `prefs.javascript`; P4-Style's `restyle_sheets`
and P4-LayoutPaint's `patch` pay off once P4-ScriptPage calls them (each
side is testable alone); then P4-Integration re-measures (§10.7).

## 7. Contract change requests

Append-only. Format: `- [WPn] <what> — <why> — status: open|accepted|rejected (by Main)`.

### WP1

### WP2

### WP3

### WP4

### WP5

### WP6

- [WP6] Add `opacity: f32` to `DisplayItem::Image` (rasterizer already supports pattern opacity) — `opacity` is approximated by multiplying alpha into item colors, but `Image` items carry no color, so images inside `opacity < 1` subtrees are currently drawn opaque (fully transparent ones are skipped) — status: accepted (by Main; field added to `display.rs`)

### WP7

- [WP7] Doc-only clarification in `msg.rs` (`EngineEvent` order note): a load abandoned by `Stop` or by a superseding `Navigate` ends with `LoadFailed { error: Error::Cancelled }` and is **not** followed by an error-page `FrameReady` (the shell keeps the last frame); loads interrupted by `Shutdown`/dropped sender emit nothing more. Same-document `#fragment` navigation emits only `NavigationCommitted` (+ `ScrollTo` when the target exists), no `LoadStarted`/`LoadFinished`. lumen-page already behaves this way — why: the current note says every `LoadFailed` is followed by an error page, which contradicts `Stop` ("keep showing whatever was last rendered"); WP8 needs the exact sequence to drive the reload/stop button — status: accepted (by Main; `msg.rs` doc updated)

### WP8

- [WP8] Import from other browsers: `crates/import` (`lumen-import`) reads
  Chrome/Edge/Brave/Vivaldi/Opera/Chromium/Firefox/LibreWolf profiles
  read-only — SQLite pager (WAL-aware, no rusqlite), bounded JSON parser
  (Chromium bookmarks), AES-128/256-GCM for `v10` cookie values and DPAPI via
  one PowerShell spawn (no FFI, no `unsafe`). The shell serves
  `about:settings` (import buttons, per-profile links) and `about:bookmarks`,
  intercepts `about:import?from=…&profile=…&what=…` only from `about:` pages,
  runs the import on a helper thread and writes `%APPDATA%\Lumen\{bookmarks,cookies}.tsv`.
  Chrome/Edge cookies are `v20` (app-bound, SYSTEM DPAPI scope) and are
  reported in a note instead of imported; Firefox cookies import fully.
- [WP8] A loaded page that paints no glyph and no image gets a shell-drawn
  notice (page title, URL, "this page needs JavaScript") instead of a blank
  white area. Measured over 30 top sites: pages that ship their text as HTML
  render (Wikipedia, BBC, GitHub, Hacker News, MDN, Netflix, CNN); the blank
  ones (Facebook, TikTok, Reddit, `google.com`) serve an empty mount node and
  build the document in script, which P2-Script will fix at the source.

### Phase 2

Same format, package tag `[P2-…]`. The phase-2 contract revision itself is
recorded in §8.3.

#### P2-Script

- [P2-Script] Add `color_scheme: ColorScheme` (the OS preference the page last got via `SetColorScheme`) to `script::ViewportInfo` — `matchMedia('(prefers-color-scheme: dark)')` needs a `MediaContext` with the *preference*, but `ScriptHost` only exposes styles, whose `color_scheme` is the *used* scheme (preference ∩ the root's `color-scheme`); lumen-script currently approximates the preference with the root element's used scheme, which reports `light` on dark systems for pages without `color-scheme` — status: accepted (by Main; landed as `ViewportInfo::preferred_color_scheme`)

#### P2-Page

#### P2-HtmlNet

- [P2-HtmlNet] `HtmlParser::parse_fragment` doc says change tracking "records nothing until the caller inserts", but every `Document` link method (`append_child`/`insert_before`/`recycle`) records unconditionally, so a fragment parse with tracking on logs `Children { parent }` for detached fragment parents and `Recycled` for two helper slots. Either relax the doc (consumers already must ignore changes to disconnected nodes) or have `Document::record` skip `Children` for disconnected parents — why: no record-free linking API exists; turning tracking off would discard the caller's pending entries — status: accepted (by Main; `Document::record` now skips `Children`/`Attribute`/`Text`/`State` on disconnected nodes, `Recycled` always recorded; `DomChange` and `parse_fragment` docs updated)

#### P2-Style

- [P2-Style] Add `TrackSize::Calc(CalcLength)` — `grid-template-*` tracks like `calc(50% - 10px)` have no exact representation; lumen-css maps them to their percentage part (or clamped px when there is none) — status: accepted (by Main; landed)

#### P2-Layout

#### P2-TextPaint

#### P2-Shell

#### Post-phase-2 fixes

- [FixRenderingIcons] CSS image layers and masks: `style::{LayerGeometry, LayerSize, MaskImage}`;
  `ComputedStyle::{background_geometry, mask_image, mask_geometry}` (+ accessors
  `background_geometry()`/`mask_geometry()`/`css_image_urls()`; geometry boxed as
  `Option<Arc<…>>`, `None` = initial values, so a `ComputedStyle` grows by 32 B);
  `layout::CssImageMap` (`HashMap<Url, ImageRef>`) and `LayoutTree.css_images: Arc<CssImageMap>`
  (filled by the page engine before `build`, layout leaves it empty);
  `display::{ImageTiling, DisplayItem::TiledImage, DisplayItem::PushMask}` (popped by
  `PopClip`); `ImageDecoder` documents SVG — why: Wikipedia's Vector 2022/Codex icons are
  `background-color` boxes with `mask-image: url(…svg)` (`.vector-icon`, `.cdx-button__icon`;
  the `@supports not (mask-image)` fallback is an SVG `background-image`), and Lumen had no
  masks, no background-image painting and no SVG decoder, so every icon painted as a solid
  `#202122` square. A mask whose image is not decoded (yet) paints nothing (transparent
  black, as the spec says for unloaded masks); an unsupported mask (gradient, `url(#mask)`)
  drops the element's own background/border so it can never show as an unmasked block. Page
  side (fetch each distinct URL once per document, set `tree.css_images`) requested from
  FixScriptRam — status: accepted (by Main)
- [FixRenderingIcons] `image::DecodedImage.vector: Option<Arc<dyn VectorImage>>` (+ trait
  `VectorImage { render(w, h), byte_size }`, `DecodedImage::raster(w, h, pixels)`; `width`/
  `height` are the intrinsic size, `pixels` is empty for vector images) — why: decoding SVGs
  to bitmaps at their intrinsic size cost 4.5 MB on Wikipedia "Rust" for two 595×945
  `Lock-green.svg` citation icons drawn at 10×16 px; the rasterizer now renders vector images
  at the drawn device size (also crisp at 2× scale). With the clip mask limited to the rows of
  the clip in effect (and not kept when > 256 KiB), the CSS-image/mask/SVG cost on that page
  went from ≈ +6.9 MB to within measurement noise — status: accepted (by Main)

### Phase 3

Same format, package tag `[F3-…]`. The phase-3 contract revision itself is
recorded in §9.3.

#### F3-Page

#### F3-Script

- [FixWikiScript] `ComputedStyle.transform` (at least `translate`/`translateX`/`translateY`/`translate3d` and `matrix` translation parts; lengths in px or % of the element's own border box; `none` initial), applied after layout as an offset of the element's fragments by paint, by the page's hit testing and by `ScriptHost::layout_rects` (`getBoundingClientRect`) — why: with JavaScript on, Wikipedia (Vector 2022) shows `.vector-sticky-header-container { display:flex; position:fixed; top:0; left:0; right:0; z-index:3; opacity:0; transform:translateY(-100%) }`; Lumen ignores `transform`, so the invisible 50 px header stays over the top of the page and every left click on the search field (≈ 450, 33) hits `div.vector-sticky-header-start` instead of the input (verified in-process: mousedown/click target is that div, `defaultPrevented` false; JS off works because the container is `display:none` without `.client-js`) — status: accepted (by Main) as the axis-aligned subset, landed by EngineFixesTransforms: `style::Transform { scale_x, scale_y, translate_x, translate_y: LengthPercentage }` (all `translate*()`/`scale*()` functions folded into one scale then one translation; any `rotate*`/`skew*`/`matrix*`/3D function or a negative scale → `none`), `ComputedStyle.transform: Option<Transform>` and `.transform_origin: style::TransformOrigin` (initial `CENTER`), `Transform::resolve(origin, &Rect) -> geom::AxisTransform` (new: non-negative scales + offset, `apply`/`apply_rect`/`invert`/`then_outer`), `LayoutTree.transforms: Vec<(FragmentId, AxisTransform)>` (own transform of each transformed fragment; fragment geometry stays untransformed) with `accumulated_transforms()`, `transform_of(node)`, `visual_rect(s)(node)`; `hit_test` and the page's `layout_rects`/scroll targets/caret geometry use the transformed boxes, paint maps every item of the subtree (glyph outlines scale by `scale_y`). A side table instead of a `Fragment` field because `Fragment` is 168 bytes with no padding: a field would cost +24 B per fragment (~0.5 MB on Wikipedia) for every page. Transformed boxes are stacking contexts and contain absolute/fixed descendants (layout via taffy's `is_containing_block`). Not done: transformed content does not grow `document_size`.

#### F3-Style

- [EngineFixesTransforms] `style::StyleMap` gains an engine-private slot, `StyleMap::engine_data(&mut self) -> &mut Option<Box<dyn Any + Send + Sync>>`; `StyleMap`'s `Clone` is now manual and leaves the slot empty (no consumer changes) — why: every lumen-css `restyle` on Wikipedia JS on took 93–124 ms whatever its size; measured in `cascade::run`: rule index 0.6–1.0 ms, and ~95 ms re-styling all ~8,900 elements because any mark on an element (`:has()` anchors always mark `<html>`) with custom properties anywhere forced its whole subtree. lumen-css now keeps per document, in that slot, the rule index of the sheet set (rebuilt only when sheets, media or quirks mode differ) and a 64-bit fingerprint of the custom properties / grid names of the few elements declaring their own (23 on Wikipedia), so a restyle forces descendants only when what they inherit really changed. A cloned map simply restyles fully once — status: accepted (by Main; landed in `common/src/style.rs`).
- [EngineFixesTransforms] `dom::DomChange::Attribute { element, name }` → `{ element, name, old: Option<Box<str>> }`: the value before the mutation for `class` and `id` (`None` for other attributes); consumers `{ element, name }` → `{ element, name, .. }` (page) — why: on Wikipedia JS on, almost every class toggle (`<html>`, `<body>`, the Codex typeahead `div`/`input`/menu, TOC items) made lumen-css restyle the whole document (~90 ms): its class dependencies did not know which class changed, so any `:has()` left of a combinator in Wikipedia's CSS meant "anything may change". lumen-css now keys class/id dependencies by name and looks up only the names the change added or removed. ≤ 4,096 log entries, so ≤ one class string each — status: accepted (by Main; landed in `common/src/dom.rs`).

#### F3-Layout

- [FixTypingPerf] `layout::LayoutEngine::relayout_controls(&self, input: &LayoutInput<'_>, tree: &mut LayoutTree, controls: &[NodeId]) -> bool`, a default method returning `false` (no consumer changes) — why: §9.4 typing budgets are missed because every keystroke re-runs the full layout (measured in-process on Wikipedia "Rust", 1920×1004, JS off: style 0.01 ms, **layout 28–35 ms**, display list 2 ms per key; the full layout's box tree is a +10.5 MB transient allocation peak that leaves +2–3.5 MB of private bytes behind). Text-control boxes are sized from attributes and font only, so edits confined to them (value, selection, scroll, focus, form flags without a layout-affecting restyle) can re-shape just those controls' inner text and splice their fragment children into the previous tree. Contract: `tree` is the previous result for the same document, styles and viewport; `true` = patched, equal to what `layout` would return now; `false` = not possible (not a text control, no single control fragment, …), tree untouched, the caller lays out fully. lumen-layout implements it (`TaffyLayout`), lumen-page calls it from `flush_layout` — status: accepted (by Main; landed in `common/src/layout.rs` exactly as proposed)
- [FixTypingPerf] `text::TextSystem::shape_uncached(&self, text, font, direction) -> ShapedText`, a default method forwarding to `shape_with_direction`; `LumenTextSystem` overrides it to skip inserting into the shape cache — why: layout shapes the focused text control's value through the shared shape cache, so typing n characters stores every intermediate value (≈ n²/2 glyphs): +0.14 MB live heap for 100 chars on a 1,000-input page, filling the 2 MiB budget after ~400 chars (the "+5.8 MB plateau" in `crates/shell/MEMORY.md`); on pages whose text already fills the cache it evicts the page's runs instead. Layout uses it only for the focused text control's value — status: accepted (by Main; landed in `common/src/text.rs` and `LumenTextSystem` (lookup kept, no insert), test `uncached_shaping_matches_cached_shaping`)
- [LayoutPeak] `layout::LayoutEngine::relayout_subtrees(&self, input: &LayoutInput<'_>, tree: &mut LayoutTree, roots: &[NodeId]) -> bool`, a default method returning `false` (no consumer changes) — why: on Wikipedia "Rust" with JS on, every search keystroke re-renders the Codex suggestion menu (`div.cdx-menu`, `position: absolute; left: 0; width: 100%`, height from its items) and each re-render cost a 25–35 ms full layout, keeping typing p90 at 49–53 ms in-process. The page passes the elements whose descendants changed (children, text, layout attributes, computed styles; outermost only); lumen-layout relays out the outermost *layout boundary* around them (absolutely positioned/fixed box whose position and width cannot depend on its content, block-container parent, no counter in scope, no fixed descendant) in its snapped box and splices the fragments in, refusing otherwise. Full layout lays boundaries out the same way, so the result equals a full layout by construction (tests compare against fresh full layouts). The menu relayout takes 2–4 ms; typing p90 28–42 ms — status: accepted (by Main, per the LayoutPeak assignment: one small additive default method; landed in `common/src/layout.rs`).

#### F3-Paint

- [EngineFixesTransforms] `display::DisplayListBuilder::build_with_capacity(&self, tree, capacity: usize) -> DisplayList`, a default method calling `build` — why: typing on the 1,000-input page grew private bytes by +0.55 MB (§9.4 budget < 0.5 MB): the new list (3,000 items × 88 B) regrew 2,048 → 4,096 while the shell still held the previous frame's list. The page passes its previous list's length (+1/64); `Painter` reserves exactly that (capped at 8 items per fragment) and `build` reserves one item per fragment — status: accepted (by Main; landed in `common/src/display.rs`).
- [F3-Paint] `layout::FragmentKind::Control(Widget)` → `Control(Widget, ElementState)`: layout copies the control element's `ElementState` (u16, `Copy`) into the fragment (consumers: `Control(w)` → `Control(w, _)`; the page already relayouts on the state changes that restyle controls) — paint only sees the `LayoutTree` (`DisplayListBuilder::build(&LayoutTree)`, no `Document`), so it cannot read `DISABLED` (incl. `<fieldset disabled>` descendants; today it guesses from `color == GrayText`) nor `FOCUS_VISIBLE` (focus ring on checkbox/radio/range, whose UA focus style is `border: none`). Paint is ready: one line in `builder::control_flags` switches to the flags — status: accepted (by Main; landed in `common/src/layout.rs`. Page must re-run layout (not just restyle) whenever a control's CHECKED/INDETERMINATE/DISABLED/FOCUS_VISIBLE flags change, even if restyle reports no damage, because layout copies widget state and these flags)

#### F3-HtmlNet

#### F3-Shell

### Phase 4

Same format, package tag `[P4-…]`. The phase-4 contract revision itself is
recorded in §10.6.

#### P4-Frame

#### P4-Themes

- [P4-Themes] `newtab::html(theme: &Theme, search_template: &str) -> String` (was `html(&Theme) -> Option<String>`): the page's form needs the search engine; `search_template` is `Settings::search_template()` (`%s` must be a query value, else DuckDuckGo HTML). Call site in `internal.rs` switched by P4-Settings — status: applied (shell-internal, agreed with P4-Settings)
- [P4-Themes] New shell items: `chrome::BOOKMARKS_BAR_H`, `ChromeLayout::has_bookmarks_bar`; `ChromeLayout::height` includes the bar. `App::new`'s initial viewport still uses `CHROME_H` (P4-Shell: `layout().height` if the bar is on at startup) — status: open

#### P4-Settings

- [P4-Settings] Shell hooks (agreed with P4-Shell, applied in `app.rs`/`tabs.rs` by P4-Shell): `startup_urls() -> Vec<Url>` replaced by `open_startup_tabs(now) -> bool` (a restored session needs its active index and lazy loading); new `settings_engine_event(tab, &EngineEvent)` called first for every engine event (memory requests on `about:settings` commit, `Memory` replies → About table); `settings_request(tab, epoch, url, post: bool)` now sees every `OpenUrl` incl. POSTs (drops POSTs to internal pages); `refresh_bar_items()` called by `finish_import`; `Tab::id()` no longer test-only — status: applied (shell-internal)
- [P4-Settings] `omnibox::classify(input, search_template)` (was `classify(input)`), new `omnibox::{input_url, search_url(query, template), DEFAULT_SEARCH}`, `Omnibox::set_search_template`; `Pages::{set_notice, set_memory, set_script_unavailable}` + `internal::MemoryRow`; `settings::{Request, ClearData, SavedSession, is_settings_query}` — status: applied (shell-internal)
- [P4-Settings] Integration fixes (requested by Main): section forms carry the settings revision (`rev`, `Pages::settings_revision`, `settings::is_stale_form`); an outdated form is not applied, its tab re-renders with a notice; every applied change re-renders all live settings tabs. `TabManager::reload_where` takes `Fn(&Tab) -> bool` (3 `app.rs` callers adapted); `Tab::memory` is cleared when a new document commits; `settings_engine_event(&event) -> bool` runs before and `update_memory_view()` after `handle_event`, so the About table is rebuilt from tab state — status: applied (shell-internal; `app.rs`/`tabs.rs` edited with Main's go-ahead)

#### P4-Shell

#### P4-Style

- [P4-Style] `dom::DomChange::Inserted { node }`, recorded by `append_child`/`insert_before` right after their `Children { parent }` when the inserted node is connected (consumers that do not care ignore it) — a `Children` entry cannot tell a re-inserted subtree (mutated while detached, unrecorded) from a merely re-positioned sibling, so lumen-css must recompute every child subtree of the parent; on Wikipedia JS on, `Children` of `<html>`/`<body>` force two ≈ 100–150 ms whole-document restyles in the first 9 s. With `Inserted`, only inserted subtrees are recomputed and stable children only when sibling/structural selectors need it — status: accepted (by Main; landed in `common/src/dom.rs`, page's two exhaustive matches ignore it; lumen-css must add arms)

#### P4-LayoutPaint

#### P4-ScriptPage

#### P4-NetText

[P4-NetText] No contract change. Shell hook proposal (shell-owned, not
applied): call `lumen_text::CosmicTextSystem::new().trim_caches()` (any
handle trims the one shared cache) when the last live web engine shuts
down or is discarded; measured −4.3 to −8.5 MB private after closing a
Wikipedia tab, cost ≈ 3,000 re-shapes on the next long page.

#### P4-Integration

- [P4-Integration] Shell-internal cleanups (no cross-crate contract): `newtab::html(theme, search_template, search_name: Option<&str>)` (was two arguments; the new-tab placeholder reads "Search DuckDuckGo"/"Search Google" from `Settings::search_name` → `SearchEngine::name`, a valid custom template shows its host, the DuckDuckGo-HTML fallback shows "DuckDuckGo"); `frame::FRAMELESS` removed (always frameless since P4-Frame); `frame::set_regions(&HitRegions)` lost its unused `&Window` parameter — status: applied (shell-internal)
- [P4-Integration] `style::MediaContext::scripting: bool` (new field) — found end to end: with JavaScript on, `<noscript>` (parsed as raw text, as the HTML parser must) rendered its markup as visible text (e.g. `<p>NOSCRIPT …</p>`, Google Tag Manager's `<noscript><iframe …>` on many sites), and `@media (scripting)` always evaluated as `none`. Now lumen-css evaluates `scripting` from the context (`enabled` / `none`), the UA sheet hides `noscript` under `@media (scripting: enabled)` (as browsers do), lumen-page builds each document's media with its own scripting decision (`Engine::media()` says `false`; `DocState::set_media` keeps the document's value), lumen-script's `matchMedia` says `true`; every other constructor (tests/fixtures) passes `false`. Test: `css/tests/style.rs::noscript_is_hidden_only_when_scripting` + `(scripting…)` cases in `media.rs` — status: applied (common + css + page + script + test fixtures in css/layout/page)

#### Post-phase-4 fixes (EngineFixes)

- [EngineFixes] `display::Icon::Close` (× across the item's square, stroke 1/10 of the side, anti-aliased in lumen-paint) — the shell built its tab/caption close marks from squares; one vector icon draws them cleanly at every scale — status: accepted (by Main; shell never matches on `Icon`, still compiles)
- [EngineFixes] `script::ScriptHost::detached_image_changed(element)` (default no-op) — `new Image()` preloads never loaded: the change log skips disconnected nodes, so lumen-page never saw `src` set on a detached `<img>` and never fired `load`; Wikipedia's suggestion thumbnails (Codex `CdxThumbnail`) are only shown after that `load`. lumen-script reports such changes (and keeps the element alive until its `load`/`error`), lumen-page fetches the source and answers each change with one event — status: accepted (by Main; page implements it, test hosts keep the default)
- [EngineFixes] `msg.rs` docs: error pages are announced with `TitleChanged(<host>)` after `LoadFailed`; `TitleChanged("")` means the title went away; a non-fragment `NavigationCommitted` means "no title" until one arrives (shell follow-up sent to ShellFixes) — status: accepted (by Main; documentation of page behavior, no type change)

#### Site compat (2026-12-09)

- [ScriptApis] Shadow DOM in `dom.rs`: `NodeData::ShadowRoot(ShadowRootData { mode: ShadowRootMode, delegates_focus })`, created only by `Document::attach_shadow(host, data) -> Option<NodeId>` (records `Children { parent: host }`); a shadow root's parent link is its host but it is not in the host's child list (host → root in a sparse `HashMap`, empty without shadow DOM), so `children`/`descendants`/`element_by_id`/serialization stay light-DOM while `ancestors`/`is_connected`/change recording cross the boundary; `detach` ignores shadow roots, `recycle` frees hosts' shadow trees. Flat tree for rendering: `flat_children`/`flat_parent`/`flat_descendants`, slots (`find_slot`, `assigned_slot`, `assigned_nodes`; named assignment computed from the tree, no state), `shadow_root`, `shadow_roots`, `shadow_host`, `shadow_root_data`, `is_shadow_root`, `containing_shadow_root`, `root_node`, `has_shadow_roots` — custom elements/web components (reddit, rust-book, mdn, youtube, github) render nothing without shadow trees; one variant instead of a placeholder element keeps shadow roots out of every selector/box/serializer by type. Exhaustive matches adapted (one arm each): `html/src/serialize.rs`, `html/tests/parse.rs`, `page/src/memory.rs`, `script/src/natives.rs` — status: accepted (by Main)
- [ScriptApis] `Document::font_scope: text::FontScope` (`NONE` by default), requested by StyleFonts for per-document web fonts (bug 4) — status: accepted (by Main)
- [ScriptApis] CSSOM host methods (`ScriptHost`, default no-op; each call is the change signal): `set_sheet_override(owner, css)` (CSSOM-modified `<style>` sheet text until the element's text changes), `set_constructed_sheet(id, css)`, `drop_constructed_sheet(id)`, `set_adopted_sheets(scope: ROOT | shadow root, &[id])` — styled-components/emotion (bbc, reddit) build styles with `insertRule`, Lit/web components with constructable adopted sheets; script parses rule lists in JS and sends only text, constructed sheets are shared by id so a sheet adopted by many shadow roots is parsed once — status: accepted (by Main)
- [ScriptApis] `ScriptContext::register_import_map(json, base)` (default no-op), agreed with Loader: the page calls it where a `<script type=importmap>` would run; script parses/merges and resolves bare specifiers for static and dynamic imports (github's React bundles) — status: accepted (by Main)
- [Loader] `net::user_agent_for(url) -> &'static str` (+ `LUMEN_USER_AGENT`, `CHROME_USER_AGENT`): the single source of the `User-Agent` header (lumen-net, per request and redirect hop) and `navigator.userAgent`/`appVersion` (lumen-script, for the document URL). Lumen's UA everywhere except a site intervention for Google hosts (`google.<tld>`, `*.google.<tld>`, `co.`/`com.` ccTLDs), which serve their legacy basic-HTML homepage to non-Chrome UAs; `lumen_net::USER_AGENT` removed — status: accepted (by Main)
- [ScriptApis] `ElementState::DEFINED` (`1 << 15`), requested by Render for `:defined`: set by script (recorded `State` change) when a custom element is upgraded or constructed; built-ins don't carry it (`:defined` = no `-` in the name or the flag) — status: accepted (by Render)
- [Main, 2026-12-10] `ComputedStyle::pointer_events: PointerEvents { Auto, None }` (inherited; SVG keywords map to `Auto`); `LayoutTree::hit_test_at` skips `None` fragments, so clicks reach what is painted below decorative overlays (Google's search box) — status: accepted (by Main)
- [Main, 2026-12-10] `ScriptHost::hit_test(point) -> Option<NodeId>` (default `None`; the page answers with `LayoutTree::hit_test_at` and the current scroll) for `document.elementFromPoint`/`elementsFromPoint` — status: accepted (by Main)
- [Main, 2026-12-10] `ElementState` widened to `u32`; `ElementState::POPOVER_OPEN` (`1 << 16`, `:popover-open`, set by script's Popover API) and `ElementState::COUNT` (per-bit tables, `lumen-css` deps) — status: accepted (by Main)
- [Main, 2026-12-10] HTML parsing keeps comments when scripting is on (fragment parses always): React hydration boundaries, Lit's `<?lit$…$>` part markers and Vue/Angular anchors are comments; dropped as before with JavaScript off — status: accepted (by Main)
- [Render, 2026-12-11] `ComputedStyle::box_shadow: Arc<[BoxShadow]>` (not inherited; empty = `none`; `BoxShadow { offset_x, offset_y, blur, spread, color, inset }`, `currentColor` resolved at computed time; outer layers paint below the background, inset ones above it) and `DisplayItem::BoxShadow { rect, radii, color, offset, blur, spread, inset }` — bug 1 — status: accepted (by Main)
- [Render, 2026-12-11] `LengthPercentageAuto::{MinContent, MaxContent, FitContent}` (width/height/min/max only; `resolve` → `None`, `is_intrinsic` added); `DisplayItem::Gradient { tiling, layer: Arc<GradientLayer>, opacity }` for CSS background gradients (bug 10); `LayoutTree::top_layer: Vec<FragmentId>` (open popovers/`<dialog open>`, painted last above every stacking context, hit-tested first) — status: accepted (by Main)
- [Render, 2026-12-11] `StyleImport::layer: Option<Box<str>>` (`@import … layer(x)`) and `Stylesheet::prefixed_layers(prefix) -> Option<Arc<dyn Stylesheet>>` (default `None`; the CSS sheet re-nests its rules, imports and `layer_decls` under `prefix`, applied by the page to imported subtrees) for `@layer` cascade order — status: accepted (by Main)
- [Render, 2026-12-11] CSS container queries: `ComputedStyle::{container_type: ContainerType, container_name: Arc<[Arc<str>]>}` (`container-type`/`container-name`/`container` parsed); `ContainerSize { width, height }` (content-box px); `StyleMap::has_container_queries`/`set_has_container_queries`; `StyleInput.container_sizes: &HashMap<NodeId, ContainerSize>`; `LayoutTree.container_sizes: HashMap<NodeId, ContainerSize>` measured by layout (`container-type: size` gets auto-height containment = 0). `crates/css/src/sheet.rs` parses `@container [name]? …` (width/height/inline-size/block-size/aspect-ratio/orientation, ranges, `min-*`/`max-*`, and/or/not, nesting under `@media`/`@layer`) into `StyleRule.container: Vec<Arc<ContainerQuery>>`; the cascade gates rules on the nearest named/size container. The page feeds sizes back after layout and restyles ≤3 passes only when `has_container_queries` (zero cost otherwise). `cq*` units not implemented — status: accepted (by Main)

---

## 8. Phase 2 — JavaScript and the CSS/layout gaps

Phase 2 adds JavaScript and closes the gaps the phase-1 packages reported:

* **CSS:** mixed px/% `calc()`/`min()`/`max()`; `:hover :active :focus
  :visited` (plus `:focus-within :focus-visible :target`); pseudo-elements
  and generated content; `:has()`; CSS nesting; `@import` media conditions;
  named grid lines and `repeat(auto-fill|auto-fit)`; real `ch`/`ex`;
  elliptical radii; dark color scheme (`light-dark()`, system colors).
* **Layout:** real tables (column grid, `colspan`/`rowspan`, cell
  `vertical-align`, border-collapse/spacing, captions); `position: relative`
  on inlines (+ inline containing blocks); `vertical-align: top/bottom`;
  floats inside running text; pixel snapping; root box fills the viewport.
* **Bidi:** UAX #9 levels, RTL shaping and visual reordering.
* **Page:** non-UTF-8 CSS decoding, `@import` inside media-conditioned
  sheets, `srcset`/`<picture>`.

### 8.1 RAM budget

§1.5 targets stay as they are **with JavaScript on** (the default;
`--disable-javascript` turns it off). Every package states its cost below.

| Item | Budget | Mechanism |
|---|---|---|
| Page without scripts or inline handlers | +0 B | no JS context is created (lazy, §8.2) |
| Empty JS context | ≤ 0.5 MB | one QuickJS runtime + context per scripted document (measured 0.33 MB) |
| JS heap per tab | hard limit 128 MiB (`out of memory` inside JS; 64 MiB ran YouTube out of memory during start-up, which settles at ≈ 46 MB of JS heap — measured 2026-12-10), GC threshold 2 MiB, stack 1 MiB | `Runtime::set_memory_limit` / `set_gc_threshold` / `set_max_stack_size` |
| Scripted article (Wikipedia) | total stays ≤ 80 MB (≈ +15 MB of JS allowed) | measured by P2-Shell |
| 10 tabs, 3 live | total stays ≤ 150 MB (≈ +25 MB of JS for the 3 live tabs) | discard drops the whole runtime |
| `localStorage` | ≤ 5 MiB per origin, ≤ 16 MiB per profile (LRU origin eviction, files included) | per-origin files under `%LOCALAPPDATA%/Lumen/Storage`, loaded on an origin's first access |
| IndexedDB / CacheStorage | databases in the realm only after `open`; cache bodies on disk (index in memory), ≤ 64 MiB of loaded cache bodies | `idb_store.rs` append-only files, `cache_store.rs` (same directory) |
| DOM change log | ≤ 4,096 entries (~100 KiB), then "everything dirty" | `dom::MAX_TRACKED_CHANGES` |
| Detached DOM nodes | slots reused | script calls `Document::recycle` for unreachable detached subtrees |
| Hidden live tab | timers ≥ 1 s apart, no rAF, no frames, full GC on hide | `ScriptContext::set_visible` / `collect_garbage` |
| Pseudo-element styles | only elements that generate them | sparse map in `StyleMap` |
| Console | ≤ 100 messages/s per tab, ≤ 4 KiB each | rate limit in P2-Script |

### 8.2 JavaScript architecture

**Roles.** `lumen-script` implements `ScriptService` (one per process, in
`EngineServices.script`; `None` = JS disabled). For each scripted document
the page creates one `ScriptContext` (QuickJS runtime + context) **lazily**
on the tab thread: when the document has an executable `<script>`, when an
event is about to be dispatched to a node whose inclusive ancestors carry an
`on<type>` attribute (or the window/body has `onload` etc.), or when a
`javascript:` URL is activated. The context is dropped with the document
(navigation, crash page, `Shutdown`), which frees the whole JS heap at once.
The page keeps its per-document state (`Document`, sheets, `StyleMap`,
`LayoutTree`, `ImageMap`, viewport/scroll/focus facts) in an
`Rc<RefCell<…>>` that implements `ScriptHost`; the context holds a clone
and borrows it for the duration of one DOM operation. The page never holds
a borrow while calling into the context and host methods never call back
into it, so there is no re-entrancy and no `unsafe` outside rquickjs.

**Script loading: parse first, then run in document order — no parser
pausing.** Our parser consumes the whole buffered body (streaming was a
non-goal in phase 1), and pausing it for blocking scripts would need a
re-entrant incremental tree builder, speculative fetching of later
resources, and `document.write` token injection — a lot of code and state
per tab for little gain. Running after the parse keeps every ordering
guarantee scripts rely on *relative to each other* (blocking scripts in
order, then `defer`/module scripts, then `DOMContentLoaded`, `async`
whenever ready). Observable differences: a blocking script already sees the
elements after it, and `document.write` cannot inject into the token stream
(see below). Steps for a document with JS enabled:

1. Fetch, then parse the whole HTML with the scripting flag on
   (`<noscript>` is raw text, not rendered).
2. Stylesheets and first style as in phase 1 (plus `@import` media and
   non-UTF-8 CSS decoding).
3. Collect scripts in tree order: classic (`type` absent/empty or a JS MIME
   type) and `type=module`; skip `nomodule` scripts, other types, and
   scripts inside `<template>`. Fetch all external ones up front (≤ 6 in
   parallel, `Destination::Script`; charset: `charset` attribute →
   `Content-Type` → document encoding).
4. Run classic scripts without `async`/`defer` in tree order (a failed
   fetch fires `error` on the element and the rest continue).
5. Run `defer` classic scripts and module scripts in tree order.
6. `readyState = interactive`, `DOMContentLoaded` (document, bubbles).
7. Run `async` scripts in fetch-completion order.
8. Images as in phase 1 (+ `srcset`/`<picture>`), `load` on each `<img>`,
   `readyState = complete`, `load` on window, `LoadFinished`.

First frame: after step 6; but if steps 4–5 take more than 200 ms, the page
emits a frame between two scripts and continues, so slow scripts never
leave the tab blank. Scripts inserted later through DOM APIs run as
separate tasks (noticed via the change log, §8.2 "Rendering update");
scripts inserted through `innerHTML` never run (per spec).

**`document.write`/`writeln`:** while a parser-inserted classic script
runs (steps 4–5), written markup is buffered; when the script returns it is
fragment-parsed (`HtmlParser::parse_fragment`, context = the script's
parent) and inserted right after the script element; scripts in it run
next, in order. After `DOMContentLoaded` it is ignored with a console
warning (no implicit `document.open`).

**Modules: in.** Inline and external `type=module`; static imports are
resolved against the importer and fetched synchronously by the rquickjs
loader through the `Fetcher`; dynamic `import()` is asynchronous (helper
thread). No import maps. Modules are deferred (step 5). QuickJS-NG has a
native module system, so the cost is a resolver/loader, and many current
sites ship only modules.

**Event loop (per tab thread, `lumen-page`).** The command loop becomes
`recv_timeout(next deadline)` where the deadline is the earliest of
`ScriptContext::next_wakeup()` (timers; ≤ 10 ms polling while fetches are in
flight), the next animation frame (16 ms, only while visible and
`wants_animation_frame()`), and a pending rendering update. Each turn:
handle commands (input → DOM events), `run_pending(now)`, animation frame
callbacks, then the rendering update. Microtasks are drained by the context
at the end of every entry point. A single script entry running longer than
5 s is aborted by the QuickJS interrupt handler (uncatchable error + console
message); the tab stays usable.

**Rendering update.** If `doc.has_changes()`: `take_changes()`; page-side
effects first — new or changed `<script>` (not yet started), `<style>`
(element or its text), `<link rel=stylesheet>`, `<img>`/`src`/`srcset`/
`<picture>` sources, `<base>`, `<title>` (→ `TitleChanged`); then
`StyleEngine::restyle` → `StyleDamage`; `Children`/`Text` changes and
layout attributes (`colspan rowspan width height src srcset size cols rows
span`) force `Relayout`; `Relayout` → layout, `Repaint` → refresh fragment
styles from the new `StyleMap` and rebuild the display list; then one
`FrameReady` (≤ 1 per 16 ms, coalesced; none while hidden). `Recycled`
entries purge NodeId-keyed side tables (images, "already started" scripts).
Layout stays a full, non-incremental pass (45 ms for 5,000 paragraphs).

**DOM bindings (`lumen-script`).** `window` (self, globalThis, document,
location, history, navigator, screen, innerWidth/Height, devicePixelRatio,
scrollX/Y, scrollTo/By, getComputedStyle, matchMedia,
setTimeout/Interval/clear*, requestAnimationFrame/cancel*, queueMicrotask,
performance.now, atob/btoa, alert/confirm/prompt, open, console,
localStorage/sessionStorage, fetch + Headers/Request/Response,
XMLHttpRequest, URL/URLSearchParams (via the `url` crate), FormData (no
files), TextEncoder/TextDecoder (UTF-8), Event/CustomEvent/MouseEvent/
KeyboardEvent/FocusEvent/InputEvent constructors, MutationObserver
(script-originated mutations)); `Node`/`Element`/`Text`/`Comment`/
`Document`/`DocumentFragment` (a detached placeholder element named
`#document-fragment` that is never connected; inserting it moves its
children) with tree navigation and mutation (`appendChild`, `insertBefore`,
`removeChild`, `replaceChild`, `remove`, `append`/`prepend`/`before`/
`after`/`replaceWith`, `cloneNode`, `contains`), attributes (`get/set/
remove/hasAttribute`, `attributes`, `id`, `className`, `classList`,
`dataset`), `style` (CSSStyleDeclaration over the `style` attribute,
camelCase + `setProperty`/`cssText`), `textContent`/`innerText`,
`innerHTML`/`outerHTML`/`insertAdjacentHTML` (via `HtmlParser`),
`querySelector(All)`/`matches`/`closest` (via `StyleEngine::select/
matches`), `getElementById`/`ByClassName`/`ByTagName`/`ByName`,
`getBoundingClientRect`/`getClientRects`/`offset*`/`client*`/`scroll*`
(via `ScriptHost::layout_rects`/`document_size`), `focus`/`blur`/`click`/
`scrollIntoView`, `addEventListener`/`removeEventListener`/`dispatchEvent`
with capture/bubble, `once`, `passive`, inline `on*` attributes and
properties, and the reflected attributes the web uses most (`href`, `src`,
`value`, `checked`, `disabled`, `hidden`, `title`, `lang`, `dir`, `type`,
`name`). Node wrappers are created on demand, one per `NodeId` (identity
and expandos preserved through a per-context wrapper table with weak
references); when the wrapper of a detached subtree root dies and no node
inside has a live wrapper, the subtree is `recycle`d.

**Events (page → script).** Trusted events synthesized by the page:
`mousemove/over/out/enter/leave` (hit-test changes), `mousedown/up`,
`click`/`auxclick`/`dblclick` (≤ 500 ms), `contextmenu` (no menu),
`keydown/keyup/keypress`, `focus/blur/focusin/focusout`, `resize`, `scroll`
(coalesced per frame), `hashchange`, `popstate`, `visibilitychange`,
`load`/`error` on scripts and images, `DOMContentLoaded`,
`readystatechange`, `load` on window. Default actions run after dispatch
unless `preventDefault()`: link activation (`OpenUrl`), focus on mousedown
(focusable: `a[href]`, `area[href]`, `button`, `input`, `select`,
`textarea`, `[tabindex]`), Tab/Shift+Tab sequential focus navigation (sets
`FOCUS_VISIBLE`), Enter on a focused link, scrolling keys
(`KeyUnhandled`). Popups (`window.open`, `target=_blank` via script) are
allowed only during a trusted `click`/`keydown` dispatch.

**Networking from script.** `fetch`/XHR/dynamic `import()` requests run on
helper threads (≤ 6 per tab, queue beyond) through the shared `Fetcher`;
completions are delivered by `run_pending`. CORS: same-origin requests use
`Credentials::Include`; cross-origin ones send `Origin`, use
`Credentials::Omit` unless `credentials: 'include'`/`withCredentials`, are
readable only with a matching `Access-Control-Allow-Origin` (`*` only
without credentials; `Access-Control-Allow-Credentials: true` with them),
and non-simple requests are preflighted (`Method::Options`); failures are
network errors to JS plus a console message. `mode: 'no-cors'` → opaque
response. Mixed content (`http:` from `https:`) is blocked at every hop
(`Walk::enter`); pictures and films are asked for over `https:`. Synchronous
XHR blocks the tab thread (allowed, discouraged). `document.cookie` uses
`Fetcher::document_cookies`/`set_document_cookie`.

**Storage.** `localStorage`, IndexedDB files and CacheStorage live in the
`ScriptEngine`'s `SiteStorage` (shared by all tabs). With a profile
directory (`with_storage_dir`, the shell passes
`%LOCALAPPDATA%/Lumen/Storage`) they persist: `localStorage` per-origin
files loaded lazily, written by a helper thread ≤ 1 s after the last change
and on shutdown (`flush_storage`), atomic replace; IndexedDB one append-only
file per database, a record per committed transaction written before
`complete` (compacted into snapshots); CacheStorage index + body files.
Without a directory (tests, incognito) everything stays in memory.
`sessionStorage` lives in the context. `storage` events reach the other
same-origin documents of the process through the hub.

**Dialogs and console.** `alert/confirm/prompt` call `ScriptHost::dialog`:
the page emits `EngineEvent::Dialog` and blocks reading its command channel
until `EngineCommand::DialogReply`, queueing other commands; `Stop`,
`Navigate` and `Shutdown` answer "cancelled" and are processed after the
script returns. Console output and uncaught errors become
`EngineEvent::Console`; the shell prints them to stderr.

**Navigation and history.** `location.href = …`/`assign` → `OpenUrl
{CurrentTab}`; `location.replace` → `CurrentTabReplace`; `location.reload`
→ `OpenUrl` of the current URL (shell reloads); setting `location.hash` →
`OpenUrl` (the page then does its same-document fragment navigation and
fires `hashchange`). `history.pushState/replaceState` (same origin only):
the script sets `document.url`, keeps the state (JSON-serialized, ≤ 64 KiB
each, ≤ 50 entries) and emits `HistoryUpdate`; `history.back/forward/go` →
`HistoryTraverse`. A `Navigate` to a URL the current document pushed (or
started with) is a same-document traversal: the page sets `document.url`,
emits `NavigationCommitted`, and dispatches `popstate` (+ `hashchange` when
only the fragment differs); the script supplies `history.state`.
`javascript:` links → `ScriptContext::run_javascript_url`.

**Element state.** The page sets hover/active (`Document::set_hover`/
`set_active` from hit tests), focus (`set_focus`), `:target` (`set_target`
on fragment navigation) and `VISITED` (on `a[href]`/`area[href]` after
load and after insertion, via `EngineServices.visited`); script sets focus
through `focus()`/`blur()`. All of it is recorded in the change log, so a
hover only costs a restyle when some sheet uses `:hover` (the style engine
returns `StyleDamage::None` otherwise). Form-control rendering and text
editing remain out of scope (key events still reach script).

### 8.3 Contract changes (applied up front by P2-0)

All in `crates/common`; every consumer was adapted with minimal,
behaviour-preserving edits so the workspace builds, tests and lints clean.

| # | Change | Why |
|---|---|---|
| 1 | `dom`: mutation API that records into a bounded `ChangeLog` of coarse `DomChange`s (`Children`, `Attribute{name}`, `Text`, `State{changed}`, `Recycled`) — `set_change_tracking`, `take_changes`, `has_changes`, `set_attribute`, `remove_attribute`, `set_text`, `remove_children`; `append_child`/`insert_before`/`detach`/`append_text` record too; `MAX_TRACKED_CHANGES` = 4096 then `overflowed` | Script mutates the DOM; the page must know what to restyle/relayout and which subresources appeared. A coarse, bounded log costs nothing per node when idle (per-node dirty bits would cost on every document) and is off while parsing. |
| 2 | `dom`: `ElementState` (1 byte in `ElementData.state`: HOVER, ACTIVE, FOCUS, FOCUS_WITHIN, FOCUS_VISIBLE, VISITED, TARGET), `set_element_state`, designations `set_hover/set_active/set_focus/set_target` + getters; `detach` clears designations inside the removed subtree | Dynamic pseudo-classes need state the style engine can read; keeping the designations in the `Document` gives page and script one truth for focus/hover and keeps ancestor chains (`:hover`, `:focus-within`) consistent. |
| 3 | `dom`: `Document::recycle` + free list reused by `create_node` | SPAs churn nodes; an append-only arena would grow without bound. |
| 4 | `dom`: `element_by_id`, `is_connected` | Shared helpers for script, page and style. |
| 5 | `dom::HtmlParser`: `parse(…, scripting: bool)`, `parse_fragment(doc, context, html) -> Vec<NodeId>`, `serialize(doc, node, include_node)` | `<noscript>` depends on whether JS runs; `innerHTML`/`insertAdjacentHTML`/`document.write` need fragment parsing, getters need serialization, and only `lumen-html` knows HTML syntax. |
| 6 | `dom::VisitedLinks` + `EngineServices.visited` (+ `fakes::NoVisitedLinks`) | `:visited` needs the shell's global history from tab threads. |
| 7 | new `script` module: `ScriptService`, `ScriptContext`, `ScriptHost`, `ViewportInfo`, `EventTarget`, `DomEvent`, `EventDetail`, `MouseDetail`; `EngineServices.script: Option<Arc<dyn ScriptService>>` | The page drives JS without depending on the engine crate; `Option` is the JS on/off switch; the `Rc<RefCell<dyn ScriptHost>>` host lets native functions reach the DOM without `unsafe`. |
| 8 | `msg`: `InputEvent::{KeyDown, KeyUp, Text}` with `Key`/`NamedKey`/`KeyEvent`; `EngineCommand::{ScrollPosition, SetFocus, SetColorScheme, DialogReply}`; `EngineEvent::{HistoryUpdate, HistoryTraverse, KeyUnhandled, Console, Dialog}`; `Disposition::CurrentTabReplace`; `DialogKind/Request/Reply`, `ConsoleLevel/Message` | Keyboard to the page with shell default actions, scroll offset for `scrollY`/`scroll`/client rects, keyboard focus, OS dark preference, JS dialogs, console, `pushState`/`history.back`/`location.replace`. |
| 9 | `style`: `CalcLength {px, percent, min_px, max_px}` + `LengthPercentage(Auto)::Calc` | Mixed calc/min/max without the viewport-width approximation; `Copy`, 16 bytes; taffy's default `calc` feature can resolve it. |
| 10 | `style`: `CornerRadius {x, y}` (`border_radius: [CornerRadius; 4]`); `display::CornerRadii` on `Rect`/`Border` and new `radii` on `PushClip` | Elliptical radii, percentages against the real box, rounded clipping (`overflow` + radius, rounded images). |
| 11 | `style::TrackSize::{FitContent, AutoRepeat{fit, tracks}}` | `repeat(auto-fill/auto-fit)` depends on the container size (layout); named lines/areas are resolved to numbers by the style engine. |
| 12 | `style`: `PseudoElement`; `StyleMap::{pseudo, set_pseudo, remove_pseudo, remove, has_pseudo_styles}`; `Content`/`ContentItem`/`CounterChange`; `ComputedStyle::{content, counter_reset, counter_increment, counter_set}` | Generated content; a sparse map costs nothing on pages without it; counters and quotes need tree-order box building, so layout resolves them. |
| 13 | `style`: `border_collapse`, `border_spacing`, `caption_side`, `table_layout` (+ enums) | Real table layout; `colspan`/`rowspan` are read from attributes by layout. |
| 14 | `style`: `direction`, `unicode_bidi` (+ enums); `TextAlign::Start` is direction-aware | Bidi; `dir` maps to `direction` as a presentational hint. |
| 15 | `style`: `ColorScheme`, `MediaContext.color_scheme` (preference), `ComputedStyle.color_scheme` (used) | Dark preference, `prefers-color-scheme`, `light-dark()`, system colors, dark canvas default. |
| 16 | `style`: `Stylesheet::imports() -> Vec<StyleImport{url, media}>` (replaces `import_urls`); `parse_stylesheet(css, base, media: &[&str])` | `@import` media and `media` attributes evaluated in the cascade (so `Resize` toggles them); nested imports with combined conditions. |
| 17 | `style`: `StyleInput {document, author_sheets, media, text}`; `compute_styles(&StyleInput)` | `ch`/`ex` from real font metrics; mirrors `LayoutInput`. |
| 18 | `style::StyleEngine::restyle(input, &mut styles, &changes) -> StyleDamage` (default: full recompute → `Relayout`) | Incremental restyle after mutations/hover; `Repaint` avoids relayout for paint-only changes. |
| 19 | `style::StyleEngine::{select, matches, media_matches}` (defaults return `Error::Other`) + `Error::Syntax` | `querySelector(All)`/`matches`/`closest`/`matchMedia` reuse the css selector and media engines; script cannot depend on css. |
| 20 | `text::TextSystem::shape_with_direction` (required) + `shape` (provided, LTR); glyphs in visual order | RTL shaping; paragraph-level UAX #9 stays in layout. |
| 21 | `layout::TextFragment.bidi_level`; doc: root fragment covers the viewport, generated-content fragments carry the element and an empty `text_range` | Layout output carries bidi levels (selection later); hit testing below short content. |
| 22 | `net`: `Method::{Put, Delete, Patch, Options}`, `Credentials` + `Request.credentials`, `Fetcher::{document_cookies, set_document_cookie}` (defaults: no jar) | fetch/XHR methods, CORS without ambient cookies, `document.cookie`. |

Workspace: new member `crates/script` (`lumen-script`); new sanctioned
dependencies `rquickjs` 0.15.0 and `unicode-bidi` 0.3.18 (§2); `lumen-layout`
→ `unicode-bidi`, `lumen-page` → `encoding_rs`, `lumen-shell` →
`lumen-script`. Behaviour-preserving adaptations already made (owners
replace them): css ignores `media` lists and reports imports without media,
maps `CornerRadius` from its px radii; html honours `scripting` and stubs
`parse_fragment`/`serialize`; layout approximates `CalcLength` and maps new
track sizes to `auto`, emits `bidi_level: 0`; text shapes every direction
LTR; paint draws `radii.x` circularly and ignores clip radii; page passes
`script.is_some()` as scripting flag, `ColorScheme::Light`, ignores the new
commands and answers every `KeyDown` with `KeyUnhandled`; shell treats
`CurrentTabReplace` as `CurrentTab`, ignores the new events, and `main.rs`
passes `script: None` and `fakes::NoVisitedLinks`.

### 8.4 Work packages

Rules of §5 apply unchanged (exclusive ownership, contracts frozen again —
requests go to §7 "Phase 2", no cross-package dependencies, tests via
fakes, `cargo test -p` / `cargo clippy -p … --all-targets` clean, format
only your crate, update only your §6 row). All packages start now; none
needs another package's code to pass its own tests.

| WP | Owned paths (exclusive) | Implements | Depends on (contracts only) |
|---|---|---|---|
| P2-0 | `crates/common/`, root `Cargo.toml`, `Cargo.lock`, `PLAN.md` | contract revision (done) | — (Main afterwards) |
| P2-Script | `crates/script/` | `ScriptService`/`ScriptContext`: QuickJS runtime, DOM bindings, events, timers, fetch/XHR/CORS, modules, storage, cookies, history/location | `script`, `dom`, `msg`, `net`, `style` (`select`, `matches`, `media_matches`), `HtmlParser` (`parse_fragment`, `serialize`) |
| P2-Page | `crates/page/` | `ScriptHost`, script loading + event loop, rendering update, input/focus/hover/visited/target, scheme, dialogs, srcset/picture, CSS decoding + `@import` media | everything, via fakes |
| P2-HtmlNet | `crates/html/`, `crates/net/` | scripting flag, `parse_fragment`, `serialize`; cookies for script, `Credentials::Omit`, new methods | `dom`, `net` |
| P2-Style | `crates/css/` | all CSS gaps + `restyle`, `select`/`matches`/`media_matches`, pseudo styles, new properties | `dom`, `style`, `text` (`FixedWidthText`) |
| P2-Layout | `crates/layout/` | calc, pseudo boxes + counters/quotes, tables, bidi, inline positioning, vertical-align, floats, snapping, root ≥ viewport | `style`, `layout`, `text` (`FixedWidthText`) |
| P2-TextPaint | `crates/text/`, `crates/paint/` | RTL shaping; elliptical radii, rounded clips, dark canvas default | `text`, `display`, `layout`, `style` |
| P2-Shell | `crates/shell/` | key/focus/scroll/scheme plumbing, dialogs UI, console, history events, `VisitedLinks`, JS on, RAM | `msg` + entry types |

#### P2-Script — `crates/script/` (`lumen-script`)

* **Responsibilities:** `ScriptEngine: ScriptService` (entry type and
  `new()` fixed; `main.rs` will construct it). One rquickjs `Runtime` +
  `Context` per `create_context`, configured with memory limit 128 MiB, GC
  threshold 2 MiB, max stack 1 MiB and an interrupt handler (5 s per entry).
  Everything in §8.2 "DOM bindings", "Networking from script", "Storage",
  "Navigation and history", `document.write` buffering, module
  loading, timers (clamped ≥ 4 ms when nested > 5, ≥ 1 s while hidden),
  `requestAnimationFrame`, microtask draining after every entry point,
  uncaught errors → `Console` (with URL and line), console rate limit,
  wrapper identity + recycling of detached subtrees. All DOM mutation
  through `Document`'s recording methods; layout/style queries through
  `ScriptHost`; selectors/media through `services.style`; fragment
  parse/serialize through `services.html`; network through
  `services.fetcher`.
* **Inputs/outputs:** `ScriptContext` calls from the page; effects on the
  host's `Document` and via `ScriptHost::emit`/`dialog`.
* **Acceptance (isolated):** tests use a test-local `ScriptHost` over a
  `fakes::DocBuilder` document (+ `simple_styles` and a canned rect per
  node), `fakes::MapFetcher`, a test-local `StyleEngine` implementing
  `select`/`matches` for `tag`, `#id`, `.class`, and a test-local
  `HtmlParser` whose `parse_fragment` handles a tiny tag subset. Verify:
  `run_classic` creates/appends/removes elements and the change log shows
  it; `textContent`, `classList`, `setAttribute`, `style.color = …`
  rewrites the `style` attribute; `querySelectorAll` goes through
  `select`; `addEventListener` + `dispatch_event` with capture/bubble order,
  `stopPropagation`, `preventDefault` → `true`; inline `onclick` attribute
  runs; `setTimeout` ordering via `next_wakeup`/`run_pending` with a fake
  clock; promises/microtasks run before an entry returns; `fetch()` of a
  `MapFetcher` URL resolves after `run_pending`; cross-origin `fetch`
  without ACAO rejects and uses `Credentials::Omit`; `console.log` →
  `EngineEvent::Console`; uncaught exception → error console message with
  line; `alert` → `ScriptHost::dialog`; `location.href = …` → `OpenUrl`;
  `pushState` updates `document.url` + `HistoryUpdate`; module with a
  static import from `MapFetcher`; `localStorage` shared between two
  contexts of the same origin and quota error at 5 MiB; `while(true){}`
  aborted by the interrupt handler (shortened deadline in tests); heap
  limit throws instead of growing; a detached, unreferenced subtree is
  recycled after GC; dropping a context frees its memory
  (`heap_bytes()` before/after). Empty context + `heap_bytes()` ≤ 0.5 MB
  (recorded in a test comment).
* **Non-goals:** Web Workers, WebSockets, WebAssembly, IndexedDB,
  canvas/WebGL, Shadow DOM/custom elements, IntersectionObserver/
  ResizeObserver, Web Animations, service workers, import maps, `eval` of
  cross-origin sources beyond normal script rules, CSSOM
  (`document.styleSheets`), persistent storage, devtools protocol.
* **RAM budget:** §8.1 rows "Empty JS context", "JS heap per tab",
  `localStorage`, console; wrappers ≤ ~100 B per wrapped node.

#### P2-Page — `crates/page/` (`lumen-page`)

* **Responsibilities:** implement `ScriptHost` over an `Rc<RefCell<…>>`
  document state; lazy context creation (§8.2 "Roles"); the script loading
  steps 1–8 and the 200 ms first-frame rule; the event loop with
  `recv_timeout` deadlines, animation frames (≤ 60 Hz, visible only), hidden
  throttling (`set_visible`, `collect_garbage` on hide); the rendering
  update (change log → side effects → `restyle` → damage → relayout/repaint
  → coalesced `FrameReady`; `TitleChanged` when the title changes);
  script-inserted scripts/styles/links/images; trusted event synthesis and
  default actions (§8.2 "Events"), hit-test-driven `set_hover`/
  `set_active`, focus and Tab navigation, `KeyUnhandled` for unconsumed
  keys; `ScrollPosition`/`SetFocus`/`SetColorScheme` (→
  `MediaContext.color_scheme` → restyle) handling; blocking `dialog()`
  with command queueing; same-document traversal for pushed URLs +
  `popstate`/`hashchange`; `javascript:` links; `:visited` marking via
  `EngineServices.visited` and `:target` via `set_target`; enable change
  tracking after the first style. Non-JS gaps: decode CSS per CSS Syntax
  (BOM → `Content-Type` charset → `@charset` → referring document's
  encoding, `encoding_rs`) instead of lossy UTF-8, keep media conditions
  via `parse_stylesheet(…, media)` instead of `@media` wrapping (so
  `@import` inside media-conditioned sheets works, nested imports ≤ 4 deep
  with cycle detection), `srcset` (`w`/`x` descriptors with `sizes`,
  picking by viewport width × scale) and `<picture>`/`<source>`
  (`media`/`type`), refetching when the choice changes on `Resize`.
* **Inputs/outputs:** `EngineCommand`s in; `EngineEvent`s out (incl.
  `Console`, `Dialog`, `HistoryUpdate`, `HistoryTraverse`, `KeyUnhandled`).
* **Acceptance (isolated):** existing tests stay green; new tests with a
  test-local recording `ScriptService` (contexts that log calls and run a
  tiny command language against the host, e.g. `append body p`,
  `set-attr #x class y`, `timeout 10 …`, `alert hi`) plus the existing
  fakes: scripts run in steps-4/5/7 order with external ones fetched in
  parallel; no context is created for a script-free page; inline `onclick`
  creates one lazily; DOM mutation from a script produces exactly one
  extra `FrameReady` (coalesced); `restyle` gets the change log;
  hover over an element sets `HOVER` and calls `restyle`; a `KeyDown` not
  prevented yields `KeyUnhandled`, a prevented one does not; `Dialog` blocks
  until `DialogReply` while a queued `Resize` is applied afterwards;
  `Shutdown` during a dialog exits; hidden tab gets `set_visible(false)` and
  emits no frames; `Navigate` to a pushed URL emits `NavigationCommitted`
  without a fetch and dispatches `popstate`; `windows-1252` CSS decoded
  correctly; `@import` inside `<link media=…>` fetched and passed with both
  conditions; `srcset` picks the 2× candidate at scale 2; `<picture>`
  source by type; JS disabled (`script: None`) parses with scripting off.
* **Non-goals:** incremental layout, form submission and control
  editing/rendering, iframes, BFCache, preload scanner, service workers.
* **RAM budget:** no extra copies of the document or styles; change log
  bounded (§8.1); per-tab queues bounded (≤ 6 fetch helpers); the whole JS
  runtime dropped with the document.

#### P2-HtmlNet — `crates/html/` (`lumen-html`) and `crates/net/` (`lumen-net`)

* **Responsibilities (html):** honour the `scripting` flag (already wired);
  `parse_fragment` per the HTML fragment parsing algorithm with the context
  element (html5ever `parse_fragment` into the existing arena sink, nodes
  created unattached in the caller's `Document`, quirks mode inherited,
  scripting on); `serialize` per the HTML fragment serialization algorithm
  (escaping, void elements, raw-text elements, `<template>` children,
  namespaced attribute names).
* **Responsibilities (net):** `document_cookies`/`set_document_cookie` over
  the agent's cookie store (non-`HttpOnly` only, path/domain/secure
  matching, `HttpOnly` writes refused, `Max-Age`/`Expires`); honour
  `Request.credentials == Omit` (no `Cookie` header, ignore `Set-Cookie`);
  `Put/Delete/Patch/Options` already mapped — keep cache invalidation for
  unsafe methods.
* **Acceptance:** html — fragment tests (`<td>` in a `<tr>` context, `<li>`
  list, text with entities, `<script>` element created but no execution,
  table-context foster cases), round trip `serialize(parse_fragment(x))`
  for a set of snippets, escaping of `&`, `<`, `"` in attributes, void
  elements without end tags, `include_node` on/off; net — in-test server:
  cookie set by `Set-Cookie` visible in `document_cookies` unless
  `HttpOnly`, `set_document_cookie` sent on the next request, `Omit` sends
  no cookie and stores none, `PUT` with body reaches the server.
* **Non-goals:** streaming parsing, `document.write` token injection,
  persistent cookies on disk, HTTP/2.
* **RAM budget:** no new caches.

#### P2-Style — `crates/css/` (`lumen-css`)

* **Responsibilities:** dynamic pseudo-classes from `ElementState`
  (`:hover :active :focus :focus-within :focus-visible :target :visited`,
  `:link` excluding visited; `:visited` privacy: only color properties
  apply); `restyle` with invalidation (element, siblings for `+`/`~`,
  descendants, `:has()` ancestors; fast `None` when no rule depends on the
  changed state/attribute) and `StyleDamage` classification; `select`/
  `matches`/`media_matches` with a bounded parsed-selector cache (≤ 256
  entries); pseudo-elements `::before ::after ::marker ::first-line
  ::first-letter` (+ legacy single colon) with `content` (strings, `attr()`,
  `counter(s)()`, quotes; `url()` dropped), `counter-reset/increment/set`
  into `StyleMap::set_pseudo` per the invariant; `:has()`; CSS nesting
  (`&`, nested style and conditional rules); sheet-level `media` lists and
  `@import` media (`StyleImport.media`); grid: named lines and
  `grid-template-areas` resolved to numbers, `repeat(auto-fill|auto-fit)` →
  `TrackSize::AutoRepeat`, `fit-content()`; mixed `calc()`/`min()`/`max()`/
  `clamp()` → `CalcLength` (no viewport approximation); `ch`/`ex` from
  `StyleInput.text` (x-height, advance of "0"; cached per font);
  `border-radius` with `/` (elliptical) and percentages kept as
  `CornerRadius`; `color-scheme`, `prefers-color-scheme` from
  `MediaContext`, `light-dark()`, system colors (light and dark), the used
  `color_scheme`, dark UA defaults (canvas/text/link colors) when used
  scheme is dark; table properties (`border-collapse`, `border-spacing` +
  `cellspacing` hint, `caption-side`, `table-layout`); `direction`/
  `unicode-bidi` + `dir` hint (`auto` from the first strong character).
* **Acceptance (isolated):** `DocBuilder` documents + `FixedWidthText`:
  ≥ 20 new selector cases (state pseudo-classes, `:has()`, nesting);
  `restyle` after `set_hover` changes only the expected styles and returns
  `Repaint` for a color-only `:hover` rule, `Relayout` for a width change,
  `None` without `:hover` rules; `restyle` equals a fresh `compute_styles`
  for a randomized mutation sequence (property test over 200 seeds);
  `select`/`matches` incl. `Error::Syntax`; `::before { content: "x"
  attr(title) counter(c) }` produces a pseudo style and none for
  `content: none`; `width: calc(100% - 20px)` → `Calc{px: -20, percent:
  1}`, `min(100%, 600px)` → `max_px: 600`; `1ch` = shaped "0" width;
  `border-radius: 10px / 20%` → elliptical; `light-dark(red, blue)` flips
  with `MediaContext.color_scheme`; `@import url(x) print` reported with
  media; a sheet parsed with `media = ["(max-width: 600px)"]` toggles with
  the viewport; `repeat(auto-fill, minmax(100px, 1fr))`; `dir=rtl` →
  `direction: rtl`. 5,000 elements × 2,000 rules still < 100 ms; a hover
  restyle on that document < 5 ms (`#[ignore]` benches).
* **Non-goals:** animations/transitions, transforms, filters, container
  queries, `@font-face`, CSSOM, `@layer` ordering, `@scope`.
* **RAM budget:** restyle in place (no second `StyleMap`), selector cache ≤
  256 entries / 256 KiB, pseudo styles only where generated, invalidation
  maps built once per sheet.

#### P2-Layout — `crates/layout/` (`lumen-layout`)

* **Responsibilities:** exact `CalcLength` (taffy `calc` feature, enabled
  by default: `CompactLength::calc` + `resolve_calc_value`, or own
  resolution where layout is ours); pseudo-element boxes from
  `StyleMap::pseudo` (`::before`/`::after` as first/last children,
  `::marker` replacing the default marker, `::first-line`/`::first-letter`
  styling of the first line/letter), counters (`list-item` implicit) and
  quotes resolved in tree order; real table layout (column grid with
  `colspan`/`rowspan` from attributes, auto and fixed `table-layout`
  column widths, row heights, cell `vertical-align`
  top/middle/bottom/baseline, `border-spacing`, collapsed borders, captions
  by `caption-side`, anonymous table objects); bidi: UAX #9 per paragraph
  with `unicode-bidi` (levels from `direction`/`unicode-bidi`), level runs
  shaped with `shape_with_direction`, lines broken in logical order and
  reordered visually, `bidi_level` on fragments, `text-align: start/end` by
  direction; `position: relative` offsets for inline boxes and inline
  containing blocks for absolutely positioned descendants; correct
  `vertical-align: top/bottom` (line-box relative) for plain inlines; floats
  placed at their position in the running text (current line if they fit,
  otherwise below); pixel snapping of box edges and baselines to whole CSS
  px (`LayoutInput` carries no device scale; at 100 % this is device-exact);
  root/`html` fragment height ≥ viewport so `hit_test` works below
  content; `TrackSize::FitContent`/`AutoRepeat` mapped to taffy repeat.
* **Acceptance (isolated):** `DocBuilder` + `simple_styles` (+ manual
  `set_pseudo`) + `FixedWidthText` (whose RTL shaping reverses glyphs):
  `calc(100% - 20px)` width inside 300 px = 280; `::before` text fragment
  precedes the element's text with the element as `node`; `counter()`
  numbering of three siblings; 3×3 table with a `colspan=2` cell aligns
  columns across rows and a `rowspan=2` cell spans two row heights;
  `vertical-align: middle` cell centred; `border-spacing` gaps;
  `table-layout: fixed` widths from the first row; Hebrew/Arabic text in an
  LTR paragraph appears reversed in visual order with odd `bidi_level`;
  `direction: rtl` paragraph right-aligned; relative inline span offset by
  `top: 5px`; abs-pos child of a relative inline positioned against it;
  float in the middle of a paragraph lands on the line where it occurs;
  fragment coordinates are integers at scale 1; `hit_test` below a short
  document returns the `html` element. 5,000 paragraphs still < 300 ms;
  a 200×10 table < 50 ms (`#[ignore]`).
* **Non-goals:** incremental relayout, vertical writing modes,
  multi-column, fragmentation, `position: sticky`, transforms, subgrid.
* **RAM budget:** layout stays stateless; bidi and table scratch buffers
  live only during `layout()`.

#### P2-TextPaint — `crates/text/` (`lumen-text`) and `crates/paint/` (`lumen-paint`)

* **Responsibilities (text):** `shape_with_direction`: RTL runs shaped
  right-to-left with harfrust (direction + script per run), glyphs returned
  in visual order with descending clusters, per-character fallback still
  per glyph, mirrored brackets via shaping; shape-cache key includes the
  direction; break opportunities unchanged (logical).
* **Responsibilities (paint):** elliptical corners from `CornerRadius`
  resolved against the fragment's border box with the CSS overlap reduction
  (`CornerRadii` items); rasterizer draws elliptical rounded rects and
  borders; `PushClip` with radii → anti-aliased rounded clip (reuse the
  existing mask buffer); builder emits rounded clips for `overflow != visible`
  with radii and for `<img>` with `border-radius`; default canvas
  background follows the root's used `color_scheme` (dark: `#121212`)
  when no background propagates.
* **Acceptance:** text — Hebrew "שלום" shaped RTL has descending clusters
  and the same total width as LTR shaping, Arabic joins (glyph count <
  char count for a joined word), mixed-script run falls back per glyph,
  cache distinguishes directions (tests skip gracefully when fonts are
  missing); paint — `border-radius: 20px / 10px` leaves corner pixels
  unpainted on an elliptical curve, percentage radii on a 100×50 box,
  rounded clip clips an image's corners, nested rounded + rectangular
  clips, dark canvas default when the root's scheme is dark. 1080p text
  frame still < 30 ms.
* **Non-goals:** vertical text, OpenType feature control, hyphenation, box
  shadows, gradients, background images.
* **RAM budget:** shape cache stays ≤ 2 MiB, glyph cache ≤ 4 MiB; clip
  masks reuse the existing scratch mask (one per rasterizer).

#### P2-Shell — `crates/shell/` (`lumen-shell`, binary `lumen`)

* **Responsibilities:** `main.rs`: `script: Some(Arc::new(ScriptEngine::
  new()))` unless `--disable-javascript`, and a global-history-backed
  `VisitedLinks` (shared `RwLock<HashSet<u64>>` of URL hashes, fed at
  startup and on every visit). Forward `KeyDown`/`KeyUp`/`Text` to the
  active engine while the page area has keyboard focus and the key is not a
  shell shortcut; on `KeyUnhandled` run the existing scrolling defaults
  (scroll keys no longer act locally first). `SetFocus` on omnibox
  focus/blur and window focus changes; `ScrollPosition` when a tab's scroll
  offset changes (≤ once per frame); `SetColorScheme` from winit's theme at
  spawn and on `ThemeChanged`. Tab-modal dialog UI for `Dialog`
  (message, OK/Cancel, prompt field reusing the omnibox editing model,
  Enter/Escape; shown while that tab is active, pending otherwise; closing
  the tab answers cancel) → `DialogReply`. `Console` → stderr
  (`[tab N] level: text (url:line)`). `HistoryUpdate` → push/replace a
  session entry without loading; `HistoryTraverse(n)` → back/forward/go;
  `CurrentTabReplace` → navigate replacing the current entry. Re-measure
  §1.5 with JS on (plus one JS-heavy SPA) and update `MEMORY.md`, including
  per-tab JS heap where visible.
* **Acceptance:** unit tests without a window: key routing (shortcut vs
  forwarded), `KeyUnhandled` → scroll, session history for
  `HistoryUpdate` push/replace and `HistoryTraverse`, `CurrentTabReplace`
  replaces the entry, dialog state machine (queued per tab, reply on
  Enter/Escape, cancel on tab close), visited-set lookups; the fake
  `TabSpawner` drives a dialog round trip. Manual: `lumen` on a scripted
  page (e.g. a todo-list demo) works; §1.5 targets hold with JS on.
* **Non-goals:** devtools, a console panel, form autofill, per-site JS
  settings UI.
* **RAM budget:** visited set ≤ 5,000 × 8 B; no per-tab console history;
  dialog UI drawn into the existing chrome display list.

---

## 9. Phase 3 — forms and typing into inputs

Phase 3 makes form controls real: they render as controls, take focus,
caret and typed text, select/copy/paste, validate, and submit with GET and
POST — with and without JavaScript (DuckDuckGo's HTML search, login forms
and comment boxes must work with `--disable-javascript`). Low RAM stays the
defining goal: per-control state exists only for controls the user or a
script actually touched, and caret blinking costs the engine nothing.

### 9.1 Scope

**In:**

* `<input>`: `text search email url tel password` (masked with `•`),
  `number` (text field accepting `0-9 + - . e E`, ↑/↓ step, `badInput`),
  `checkbox`, `radio` (groups by `name` within the form owner / document),
  `submit`, `reset`, `button`, `image` (submits `name.x`/`name.y`),
  `hidden`, `range` (basic: track + thumb, click/drag/arrow keys, `min max
  step`). `date month week time datetime-local color` render and edit as
  plain text fields (no pickers, no type-specific sanitization). `file`
  renders as a "Choose file" button plus "No file chosen"; clicking it does
  nothing but log a console note; it submits an empty part in multipart.
* `<textarea>` (multi-line, soft wrap, `rows`/`cols`, `wrap=hard` adds
  line breaks on submit), `<select>` single (drop-down popup, §9.2
  "Select") and `multiple`/`size > 1` (inline list box: click, Ctrl/Shift
  click, arrows), `<option>`/`<optgroup>` (labels, `disabled`), `<button>`
  (`submit`/`reset`/`button`), `<label>` activation (`for` or first
  labelable descendant), `<fieldset disabled>` (except inside its first
  `<legend>`), `<form>` (`action method enctype target novalidate
  accept-charset`(ignored)), `form=` owner attribute, parser form
  association for misnested markup.
* Submission: GET (query replaced) and POST with
  `application/x-www-form-urlencoded`, `multipart/form-data` (no file
  contents) and `text/plain`; submitter overrides `formaction formmethod
  formenctype formtarget formnovalidate`; `target`/`formtarget` `_blank` or
  a name → new foreground tab, `_self/_parent/_top`/empty → current tab;
  implicit submission on Enter; reset; `method=dialog` and `mailto:`
  actions are ignored with a console note; `javascript:` actions run.
  Charset is always UTF-8 (`_charset_` → `UTF-8`).
* `autofocus`, `placeholder` (`::placeholder`), `maxlength`/`minlength`,
  `readonly`, `disabled`, `required`, `pattern` (only when the page already
  has a JS context — §9.2 "Validation"), `min`/`max`/`step`, `type=email`/
  `url` type mismatch, `setCustomValidity`.
* Constraint validation: interactive validation blocks submission, focuses
  the first invalid control and shows a **shell-drawn validation bubble**
  (plus a console info line); `checkValidity`/`reportValidity`, `invalid`
  events, `:valid`/`:invalid` (always, not "user-invalid" timing).
* Editing: caret by grapheme, word (Ctrl+←/→), line start/end (Home/End),
  document start/end (Ctrl+Home/End), ↑/↓ and PageUp/PageDown between lines
  in textareas, selection with Shift, mouse click/drag (auto-scrolling the
  field), double-click word, triple-click all (input) / paragraph
  (textarea), Ctrl+A/C/X/V/Z/Y and Ctrl+Shift+Z, Backspace/Delete
  (+Ctrl for words), Enter (textarea newline / input implicit submission),
  Tab leaves the field. Undo depth ≤ 100 steps per focused control.
* **IME: in, minimal.** winit `Ime` events on Windows: IME enabled while a
  non-password text control is focused, candidate window placed at the
  caret, the preedit string drawn by the shell in a small overlay at the
  caret (not inside the field), commits split into `InputEvent::Text`
  chars. No `composition*` events.
* Style: UA stylesheet for controls (light and dark), `appearance`
  (`auto`/`none`), `accent-color`, `caret-color`, pseudo-classes `:checked
  :disabled :enabled :read-only :read-write :placeholder-shown :valid
  :invalid :required :optional :default :indeterminate`, `::placeholder`,
  `::selection` (inside text controls).
* Script: §9.2 "Script API".

**Out (non-goals of phase 3):** `contenteditable`/`designMode` editing
(keys are still consumed so pages don't scroll), document text selection
and copying page text, IME composition events and inline preedit
rendering, spellcheck, autocomplete/autofill/`<datalist>` suggestions,
date/time/color pickers, real file upload, `<meter>`/`<progress>` widgets
beyond UA box styling, `:user-invalid`/`:in-range`/`:out-of-range`,
`:autofill`, `field-sizing`, textarea resize handle, wheel scrolling inside
textareas and list boxes (keyboard/caret scrolling works), drag and drop of
text, context menus (cut/copy/paste menu), `formdata` event, `accept-charset`
/ legacy encodings for submission, `<dialog>` forms, `execCommand`, form
restoration on back/forward (values are not kept across navigations),
password managers.

### 9.2 Design

**Who owns form semantics: the page.** `lumen-page` implements HTML's form
rules once: value sanitization and modes, checkedness and radio groups,
option selectedness and the select's default-selection rules, disabledness
(incl. fieldsets), form owner, listed/submittable elements, constraint
validation, the entry list and its encodings, reset, activation
behaviours, editing. This has to live in the page because forms must work
with JavaScript disabled. Everyone else consumes results:

* **Element state flags** (`ElementState` widened to `u16`, still inside
  `ElementData`'s padding): `CHECKED INDETERMINATE DISABLED READ_WRITE
  PLACEHOLDER_SHOWN DEFAULT VALID INVALID`. The page sets them before the
  first style (after the parse), on its own mutations, and in every
  rendering update for DOM changes that matter (attributes `checked
  selected value disabled readonly required placeholder type multiple
  min max step pattern minlength maxlength form name`, `Children` changes
  under forms/fieldsets/selects/optgroups/datalists, `Text` under textareas
  and options); mid-task via `ScriptHost::form_sync` (it peeks the pending
  log with `Document::pending_changes`). Exceptions: a checkbox's
  `INDETERMINATE` is script-owned (IDL), the page only clears it on
  activation. The style engine maps pseudo-classes to flags (plus
  `:required`/`:optional` from the attribute on `input select textarea`);
  state changes are recorded `DomChange::State`, so restyle invalidation
  works as for `:hover`.
* **`ControlState`** (`lumen_common::forms`), a sparse
  `HashMap<NodeId, ControlState>` inside `Document` (`control`,
  `control_mut`, `remove_control`, `controls`; recycled nodes drop theirs):
  current value when it differs from the raw default, value dirty flag,
  checkedness/selectedness dirty flag, `TextSelection` (UTF-8 byte offsets,
  direction), scroll offset, custom validity message, parser-associated
  form. Created lazily on first edit, focus, script write or parser
  association — untouched controls have none. Not recorded in the change
  log: only the page writes it (plus the parser sink for `parser_form`),
  and it schedules its own relayout/repaint.
* **Page-private state** (in `lumen-page`, never in `Document`): undo/redo
  history and "value at focus" (for `change`) of the **focused** control
  only, the open select popup, the drag-selection anchor, the pending
  paste, interactive-validation bubble anchor.

**Editing model (page).** Text controls are `<textarea>` and text-entry
`<input>`s (`InputType::is_text_entry`). Values are `String`s; offsets are
byte offsets on `char` boundaries; grapheme and word boundaries come from
`unicode-segmentation` (UAX #29); caret stops for ←/→ and pointer hits come
from layout's `TextControlGeometry` (cluster boundaries of the shaped text,
so ligatures and RTL runs behave). Backspace deletes one code point (as
Chrome), Delete one grapheme. `<input>` values never contain CR/LF (paste
replaces line breaks with spaces); textarea values use LF (CRLF/CR
normalized on paste and on submit become CRLF). `maxlength` counts UTF-16
code units and truncates user insertions only; `readonly` allows caret,
selection and copy but no edits. Undo groups consecutive typing into word
runs; any script `value =` clears the history. Password fields refuse copy
and cut.

**Keyboard flow.** `KeyDown` → `keydown` (cancelable; canceled ⇒ the
following `Text` is ignored) → editing command for named keys/shortcuts →
`KeyUnhandled` only when nothing consumed it (a focused text control
consumes every key except Tab off the end and the shell's own shortcuts).
`Text(ch)` → `keypress` → `beforeinput{InsertText, ch}` (cancelable) →
insertion → `input{InsertText, ch}` → relayout → `FrameReady` +
`TextInput`. Deletions/undo/paste/cut use the corresponding `InputKind`.
Enter: textarea → `InsertLineBreak`; input → implicit submission (fire
`change` first if the value changed since focus, then a `click` on the
form's default button, or submit directly when there is no submit button
and at most one field blocks implicit submission). Space/Enter on buttons,
Space on checkbox/radio → synthetic `click`. `change` for text controls
fires on blur when the value changed since focus (user edits only).

**Pointer flow.** `mousedown` (not canceled) on a text control focuses it
and places the caret at the nearest stop (Shift extends); while the button
is held, `MouseMove`s extend the selection (layout keeps the focus end in
view, which scrolls the field); click count 2 selects a word, 3 the whole
value (input) or paragraph (textarea). `select` fires (bubbling) when a
user selection change ends non-collapsed. Disabled controls receive no
`click` and no focus.

**Activation (moves from script to page).** After an uncanceled trusted
`click`, the page runs activation behaviour: checkbox toggles / radio
checks **before** dispatching `click` (legacy pre-activation) and reverts if
canceled, else fires `input` then `change`; submit/image buttons submit
their form; reset buttons reset it; `<label>` forwards a synthetic click to
its control (or focuses a text control/select) unless the click was on
interactive content inside the label; `<select>` opens its popup on
mousedown. Script's `dispatchTrusted` stops calling `I.activate` for trusted
clicks; script keeps activation only for `el.click()` (synthetic), going
through `ScriptHost` (`set_checked`, `requestSubmit`, `reset`).

**Submission (page).** User-initiated (button, implicit) and
`requestSubmit()` share the algorithm: unless `novalidate`/
`formnovalidate`, interactive validation fires `invalid` (cancelable, not
bubbling) at each invalid candidate; the first whose event was not
canceled is focused, scrolled into view and gets `ValidationMessage`; the
submission stops. Otherwise `submit` (bubbles, cancelable, `EventDetail::
Submit{submitter}`) and, if not canceled, the entry list (tree order of
the form's listed elements, submitter included, disabled/unnamed/unchecked
skipped, `name.x/.y` for image buttons) is encoded: GET replaces the
action URL's query (fragment kept); POST builds `PostData{content_type,
body, referrer}` (`url::form_urlencoded` serialization;
multipart boundary `----LumenFormBoundary` + 16 hex digits from a counter
and the clock, names escaped `"`→`%22` CR→`%0D` LF→`%0A`, values CRLF-
normalized; `text/plain` as `name=value\r\n`), then `OpenUrl{url,
disposition, post}`. `form.submit()` and the step after a script-dispatched
`submit` go through `ScriptHost::submit_form` (no events, no validation).
A form is not submitted again while its `submit` event is being
dispatched.

**POST navigation and history.** Engine: `Navigate{post: Some}` fetches
with `Method::Post`, the body, `Content-Type`, `Referer`/`Origin` from
`PostData.referrer`, `CacheMode::NoStore`; never a same-document
navigation. Net already turns 301/302 (POST) and 303 into GET without a
body and invalidates cached entries for unsafe methods. Shell: the
session-history entry created by a POST navigation keeps the
`Arc<PostData>` when the body is ≤ 64 KiB (else none). Reload of, or
back/forward onto, an entry with a kept body asks first with the existing
tab-modal confirm dialog ("Resend form data?"): OK → `Navigate` with the
body, Cancel → stay. Entries whose body was not kept, and discarded tabs
being respawned, load with GET (never an unconfirmed re-POST). `pushState`
entries never carry bodies.

**Rendering.** Layout turns `<input>` (except `hidden`), `<textarea>` and
`<select>` into atomic inline-level boxes (replaced-like: intrinsic size
from `size`/`cols`/`rows`/font metrics/widest option label, overridden by
CSS `width`/`height`) emitted as `FragmentKind::Control(Widget)`; paint
clips their children to the padding box. Inside: anonymous selection
highlight boxes (`::selection` style or UA highlight colors for the used
scheme) and the inner text — value, `::placeholder` when
`PLACEHOLDER_SHOWN`, `•` per grapheme for passwords, the button label
(`value` or "Submit"/"Reset"/"Choose file"), the selected option's label —
shaped with the control's style, `white-space: pre` (input) or `pre-wrap`
(textarea), offset by `ControlState::scroll`. Inner text fragments carry the
control element as `node` and value byte ranges. `<button>` stays an
ordinary box (its content is DOM). List boxes render `size` option rows
(option elements as boxes, `CHECKED` ones highlighted) scrolled by
`ControlState::scroll.y`. Widgets (only with `appearance: auto`):
`Checkbox{checked, indeterminate}`, `Radio{checked}`, `Dropdown`,
`Range{fraction}`; paint draws them with the accent color (`accent-color`
or `#0075FF` light / `#99C8FF` dark) using `Rect`/`Border` items with radii
plus `DisplayItem::Icon{Check|Dash|ChevronDown}`. For the **focused** text
control layout also emits `LayoutTree::text_control` (`TextControlGeometry`:
clip, used scroll — adjusted so the selection focus is visible — and caret
stops per visual line); the page writes the used scroll back. UA
stylesheet: light controls `Field`/`FieldText` with `#767676` borders,
radius 2 px; dark ones `#3B3B3B` / `#FFFFFF`; focus shows a 2 px accent
border (`:focus-visible`), disabled ones `GrayText`.

**Caret and blinking (shell).** The page never repaints for blinking.
With a focused text control it emits `TextInput(Some{caret, color, clip,
show_caret, password})` whenever the caret rect/clip/visibility changes
(and `None` when focus leaves text controls). The shell draws the caret as
an overlay after rasterizing the page (saving the few pixels under it and
restoring them to hide it; presenting only that damage rect), blinking 530
ms on/off while the window, the page area and the tab are focused and no
popup/dialog is open; every `TextInput` restarts the "on" phase. Caret moves
that need no relayout (arrows within the visible area) cost only a
`TextInput` event; edits and selection changes relayout (the full,
non-incremental layout; coalesced to ≤ 1 frame per 16 ms).

**Select popup (shell-drawn).** `SelectPopup(Some{anchor, items, selected,
font_size})` on mousedown or Alt+↓/F4/Space on a focused drop-down select;
the shell draws a list below the anchor (above when there is no room; ≤ 20
visible rows, scrolls), handles hover, click, ↑/↓/Home/End/PageUp/PageDown,
type-ahead, Enter/Tab (choose), Escape/click outside/scroll/tab switch/
window deactivation (dismiss) and answers `SelectPopupReply(Option<usize>)`.
Page input is blocked while it is open. The page maps the index back to the
option (ignoring stale replies: select gone or option count changed), sets
selectedness (dirty) and fires `input` + `change` if it changed; it closes
the popup with `SelectPopup(None)` on blur/removal/navigation. A closed
focused select changes on ↑/↓/Home/End/type-ahead directly (`input` +
`change` each, as on Windows).

**Validation bubble (shell-drawn).** `ValidationMessage(Some{anchor,
text})` → a small chrome-styled bubble below the anchor with a warning mark
and the message (≤ 2 lines); hidden by `ValidationMessage(None)`, after 5 s,
on the next key/mouse input to the page, on scroll, navigation or tab
switch. Messages (English): "Please fill out this field.", "Please select
one of these options.", "Please enter an email address.", "Please enter a
URL.", "Please match the requested format.", "Please shorten this text to
N characters or less.", "Please lengthen this text to N characters or more.",
"Value must be less than or equal to N.", "Value must be greater than or
equal to N.", "Please enter a valid value.", "Please enter a number.", or
the custom message.

**Validation (page).** Candidates: submittable elements (`input` other
than `hidden`/`reset`/`button`, `select`, `textarea`, submit buttons) that
are not disabled, not `readonly` and not in a `<datalist>`. Flags: `valueMissing` (required +
empty / unchecked / no selected non-placeholder option / radio group
without checked), `typeMismatch` (email/url), `patternMismatch` (via
`ScriptContext::pattern_matches` when a context exists; otherwise the
constraint is skipped — never create a JS realm just for this),
`tooLong`/`tooShort` (dirty values only), `rangeUnderflow/Overflow`,
`stepMismatch`, `badInput` (number), `customError`. `VALID`/`INVALID` on
candidates and on forms/fieldsets containing invalid candidates.

**Clipboard.** Copy (Ctrl+C/Insert): `copy` event (cancelable,
`EventDetail::Clipboard`) → `SetClipboard(selected text)` unless canceled,
empty or a password. Cut: `cut` → `SetClipboard` + `beforeinput/input
{DeleteByCut}`. Paste (Ctrl+V/Shift+Insert, keydown not canceled):
`RequestPaste` → the shell reads the clipboard on a helper thread
(PowerShell, as for the omnibox) → `EngineCommand::Paste(text)` → `paste`
event (cancelable; `ScriptHost::clipboard_text` returns the text during the
paste, `beforeinput` and `input` dispatches) → `beforeinput/input
{InsertFromPaste}`. A `Paste` arriving after focus moved away is dropped.
`navigator.clipboard.writeText` during user activation emits
`SetClipboard`; `readText` rejects.

**Focus details.** `autofocus`: after `DOMContentLoaded` (first frame for
JS-off pages) the first connected focusable `[autofocus]` element gets
focus if nothing has focus and the URL has no fragment target. Focusing a
control by keyboard or autofocus scrolls it into view (`ScrollTo`) when it
is outside the viewport. Focus places the caret at the end of the value
unless a selection was set before (script `setSelectionRange`, earlier
focus).

**Script API (`lumen-script`, through `ScriptHost`).** JS-side control
state (`controlState` on wrappers for value/checked/selected/
indeterminate) is removed; everything reads the host or flags:
`value`/`defaultValue` (textarea: text content), `checked`/`defaultChecked`
(`CHECKED` after `form_sync`; setter `set_checked`), `indeterminate`
(`INDETERMINATE` flag, written directly), `selected`/`defaultSelected`,
`selectedIndex`, `selectedOptions`, `options` (+ `add`/`remove`),
`select.value`/`type`/`length`, `selectionStart/End/Direction` (UTF-16 ↔
byte conversion), `setSelectionRange`, `setRangeText`, `select()` (+
`select` event), `focus()`/`blur()` (existing), `form`, `labels`,
`form.elements` (+ named access returning `RadioNodeList`-like lists),
`form[name]`/`document.forms`, `form.length`, `submit()`, `requestSubmit()`
(validation + `invalid` + `submit` events in script, then
`submit_form`), `reset()` (`reset` event then `reset_form`), `FormData(form,
submitter)` (`form_entries`), `validity` (`ValidityState`),
`willValidate`, `validationMessage`, `checkValidity()`/`reportValidity()`
(`invalid` events; `show_validation_message`), `setCustomValidity`,
`valueAsNumber`, `stepUp/stepDown`, `InputEvent.inputType/data`,
`SubmitEvent.submitter`, `ClipboardEvent.clipboardData.getData`,
`ScriptContext::pattern_matches`. Selector APIs call `form_sync` first.

### 9.3 Contract changes (applied up front by F3-0)

All in `crates/common`; every consumer was adapted with minimal,
behaviour-preserving edits so the workspace builds, tests and lints clean.

| # | Change | Why |
|---|---|---|
| 1 | new module `forms`: `InputType` (+ `parse`, `of`, `as_str`, `is_text_entry`, `is_checkable`, `is_button`), `ControlState`, `TextSelection`, `Validity`, `ValidityFlags` | One vocabulary for page, script, css, layout; `type` parsing in one place. |
| 2 | `dom::ElementState` widened to `u16` (`bits() -> u16`) with `CHECKED INDETERMINATE DISABLED READ_WRITE PLACEHOLDER_SHOWN DEFAULT VALID INVALID` | Form pseudo-classes read by css and widget state by layout without knowing form rules; fits `ElementData` padding (still 56 B, asserted by a test). |
| 3 | `dom::Document` sparse control table: `control`, `control_mut`, `remove_control`, `controls` (dropped on `recycle`); `pending_changes` (peek the log) | Values/selection/scroll for touched controls only, readable by layout and script; `form_sync` mid-task. |
| 4 | `msg::PostData {content_type, body, referrer}`; `post: Option<Arc<PostData>>` on `EngineCommand::Navigate` and `EngineEvent::OpenUrl` | POST submission through the shell's navigation policy; `Arc` keeps messages small and lets history keep bodies without copies. |
| 5 | `msg::EngineEvent::{TextInput(Option<TextInputState>), SelectPopup(Option<SelectPopup>), ValidationMessage(Option<ValidationMessage>), SetClipboard(String), RequestPaste}`; `EngineCommand::{Paste(String), SelectPopupReply(Option<usize>)}` (+ `SelectPopupItem`) | Shell-drawn caret (blink without engine work) and IME position, popup and bubble outside the page's display list, clipboard owned by the shell. |
| 6 | `script::ScriptHost` form methods with defaults: `form_sync`, `control_value`, `set_control_value`, `set_checked`, `selection`, `set_selection`, `validity`, `set_custom_validity`, `show_validation_message`, `form_owner`, `form_elements`, `form_entries`, `submit_form`, `reset_form`, `clipboard_text` | Page owns semantics, script binds them; no events from host calls (no re-entrancy). |
| 7 | `script::EventDetail::Input{kind: InputKind, data}`, `EventDetail::Submit{submitter}`, `EventDetail::Clipboard`; `InputKind` (+ `as_str`) | `inputType`, `SubmitEvent.submitter`, `ClipboardEvent`. |
| 8 | `script::ScriptContext::pattern_matches` (default `None`) | `pattern` needs a JS regex engine; no regex crate. |
| 9 | `style::Appearance`; `ComputedStyle::{appearance, accent_color, caret_color}` (the last two inherited); `PseudoElement::{Placeholder, Selection}` (+ `StyleMap` invariant) | Custom (`appearance: none`) controls, accent/caret colors, placeholder and selection styling. |
| 10 | `layout::FragmentKind::Control(Widget)`, `Widget`; `LayoutTree::text_control: Option<Box<TextControlGeometry>>`, `CaretLine`; `TextFragment.text_range` documented for control text | Controls as clipped boxes with native parts; caret/hit geometry from the one place that shapes and wraps the text. |
| 11 | `display::DisplayItem::Icon{rect, icon, color}`, `Icon::{Check, Dash, ChevronDown}` | Anti-aliased widget glyphs without font dependence. |
| 12 | `fakes::MapFetcher` records full `Request`s (`request_log()`; `requests()` unchanged) | POST tests can assert method, headers and body. |

Workspace: `unicode-segmentation` 1.13.3 sanctioned (§2; already in the
lock file through cosmic-text; F3-Page adds it to its own `Cargo.toml`).
Behaviour-preserving adaptations made (owners replace them): page loads
`Navigate{post}` as GET and ignores `Paste`/`SelectPopupReply`; page/script
emit `post: None`; shell drops `post` (GET) and ignores the new events;
css never computes `Placeholder`/`Selection`; paint skips `Icon`; script
maps `Submit`/`Clipboard` details to plain events. css still indexes state
invalidation by bits `0..8` (F3-Style widens it to 16).

### 9.4 RAM budget

§1.5 targets are unchanged. Costs:

| Item | Budget | Mechanism |
|---|---|---|
| Untouched control | +0 B | flags in existing `ElementData` padding; no `ControlState` |
| Document | +48 B | empty `HashMap` for the control table |
| Touched control | ≤ ~100 B + value bytes | one `ControlState` entry |
| Focused text control | geometry ≈ 8 B per caret stop + 48 B per line; undo ≤ 100 steps and ≤ 64 KiB; "value at focus" copy | all dropped on blur |
| Control rendering | as ordinary text fragments; one highlight box per selected line | layout output only |
| Caret | 0 engine work per blink; shell saves ≤ one caret rect of pixels | shell overlay |
| Select popup | items only while open (shell), nothing kept by the page | transient |
| POST bodies in session history | ≤ 64 KiB per entry, larger not kept; freed with the tab | `Arc<PostData>` shared with the message |
| Script | per-wrapper JS control state removed (saving); pattern cache ≤ 16 compiled regexps | `lumen-script` |
| Heavy form page | a 1,000-control test page ≤ +2 MB over the same markup with `<span>`s instead of controls; typing 100 chars into one field afterwards grows private bytes by < 0.5 MB | measured by F3-Shell, recorded in `crates/shell/MEMORY.md` |
| Typing latency | ≤ 30 ms per keystroke (release) on the Wikipedia "Rust" article search field | full relayout + display list per edit, coalesced |

### 9.5 Work packages

Rules of §5 apply unchanged (exclusive ownership, contracts frozen again —
requests go to §7 "Phase 3", no cross-package dependencies, tests via
fakes/test-local doubles, `cargo test -p` / `cargo clippy -p …
--all-targets` clean, format only your crate, update only your §6 row).
All packages start now; none needs another package's code to pass its own
tests.

| WP | Owned paths (exclusive) | Implements | Depends on (contracts only) |
|---|---|---|---|
| F3-0 | `crates/common/`, root `Cargo.toml`, `Cargo.lock`, `PLAN.md` | contract revision (done) | — (Main afterwards) |
| F3-Page | `crates/page/` | form semantics, flags sync, editing, events, activation, validation, submission + POST loads, popup/clipboard/caret protocol, `ScriptHost` form methods | everything, via fakes |
| F3-Script | `crates/script/` | DOM form APIs over `ScriptHost`, events, `pattern_matches` | `script`, `forms`, `dom`, `msg` |
| F3-Style | `crates/css/` | UA control sheet, new properties, form pseudo-classes/elements | `dom`, `style`, `forms` |
| F3-Layout | `crates/layout/` | control boxes, inner text, highlight, widgets, `TextControlGeometry` | `dom`, `style`, `layout`, `forms`, `text` (`FixedWidthText`) |
| F3-Paint | `crates/paint/` | control clipping, widgets, `Icon` raster | `layout`, `display`, `style` |
| F3-HtmlNet | `crates/html/`, `crates/net/` | parser form association; POST navigation request checks | `dom`, `forms`, `net` |
| F3-Shell | `crates/shell/` | caret overlay + IME, popup, bubble, clipboard, POST history, e2e + RAM | `msg` + entry types |

#### F3-Page — `crates/page/` (`lumen-page`)

* **Responsibilities:** everything in §9.2 owned by the page: initial and
  incremental sync of the form flags (`form_sync` via
  `Document::pending_changes`); `ControlState` lifecycle; editing model
  (keyboard, pointer, undo, maxlength, number filter, password rules) with
  `unicode-segmentation`; events (`keydown/keypress/beforeinput/input/
  change/select/copy/cut/paste/invalid/submit/reset`, focus) and their
  cancelation semantics; activation behaviours (checkbox/radio
  pre-activation, buttons, labels, select, range); implicit submission;
  validation (+ `pattern_matches` only when a context exists) and
  `ValidationMessage`; entry list + urlencoded/multipart/text-plain
  encoding; `OpenUrl{post}` with dispositions from `target`/`formtarget`;
  loading `Navigate{post}` as a POST (`NoStore`, `Content-Type`, `Referer`,
  `Origin`); `TextInput` events (caret rect from `text_control` geometry,
  write-back of the used scroll); `SelectPopup`/`SelectPopupReply`;
  `RequestPaste`/`Paste`/`SetClipboard`; autofocus and focus scrolling;
  all `ScriptHost` form methods; Recycled/navigation cleanup of
  page-private state.
* **Acceptance (isolated):** existing tests stay green; new tests with the
  existing fake services (`MapFetcher` with `request_log`, a test-local
  layout that emits `TextControlGeometry` with fixed 10 px stops, the
  recording `ScriptService`) and JS off unless stated: typing "héllo" +
  Backspace + ←/Shift+← + Ctrl+Z gives the expected value/selection; a
  `keydown` canceled by script suppresses insertion; `beforeinput` canceled
  suppresses it; `input`/`change` order and counts; `maxlength=3` truncates
  a paste; number field rejects letters; password copy emits no
  `SetClipboard`; checkbox click toggles `CHECKED` and fires
  `input`+`change`, a canceled click restores it; radio group exclusivity
  across a form; `<label for>` and wrapping label activation; `<fieldset
  disabled>` disables descendants except the first legend's; required
  empty field blocks submit, emits `ValidationMessage`, focuses it;
  GET submit of `q=a b&x=é` emits `OpenUrl` with `?q=a+b&x=%C3%A9`; POST
  urlencoded and multipart bodies byte-exact (fixed boundary seed in
  tests); `Navigate{post}` reaches `MapFetcher` as POST with body and
  `Content-Type`; Enter in a single-field form submits; `formaction`/
  `formmethod`/`formtarget=_blank` override; reset restores defaults and
  drops `ControlState`; select popup round trip incl. stale reply ignored;
  paste round trip; `autofocus` focuses and emits `TextInput`; flags after
  a script `setAttribute('checked')` are visible to `form_sync`; untouched
  controls create no `ControlState` (assert `controls().count() == 0` after
  load of a 100-field form).
* **Non-goals:** §9.1 "Out"; incremental layout (an optional fast path is
  allowed if measured necessary for §9.4 typing latency, but not required).
* **RAM budget:** §9.4 rows "Touched control", "Focused text control".

#### F3-Script — `crates/script/` (`lumen-script`)

* **Responsibilities:** §9.2 "Script API": replace the JS-side
  `controlState` for value/checked/selected/indeterminate with `ScriptHost`
  calls and flags; stop running activation for trusted clicks
  (`dispatchTrusted`), keep it for `el.click()` via the host (checkbox/radio
  pre-activation with revert on cancel, `requestSubmit`, `reset`, label
  forwarding); `requestSubmit`/`reportValidity`/`checkValidity` fire
  `invalid`/`submit` themselves; `form.submit()` → `submit_form` (POST
  now works); `FormData(form, submitter)` from `form_entries`;
  `document.forms`, `form.elements` with named access, `form[name]`;
  UTF-16 ↔ byte offset conversion for selection APIs; `InputEvent.inputType`,
  `SubmitEvent.submitter`, `ClipboardEvent.clipboardData` (`clipboard_text`);
  `form_sync` before `querySelector*`/`matches`/`closest`;
  `navigator.clipboard.writeText` → `SetClipboard` during user activation;
  `ScriptContext::pattern_matches` (QuickJS RegExp, `v` flag, ≤ 16 cached).
* **Acceptance (isolated):** a test-local `ScriptHost` implementing the
  form methods over a small in-test model records calls: `input.value =
  'x'` → `set_control_value`; `checked` reads `CHECKED` after `form_sync`;
  `selectionStart` on "😀a" converts byte 5 → UTF-16 3; `el.click()` on a
  checkbox calls `set_checked` and fires `input`/`change`, canceled click
  reverts; a trusted `click` dispatch performs **no** activation;
  `requestSubmit()` with an invalid control fires `invalid` and does not
  call `submit_form`, valid → `submit` event (with `submitter`) then
  `submit_form`; `reset()` canceled → no `reset_form`; `new
  FormData(form)` iterates `form_entries`; `document.forms[0].q.value`;
  `pattern_matches("[a-z]+", "abc") == Some(true)`, invalid pattern →
  `None`; `beforeinput` dispatched with `InputKind::DeleteByCut` exposes
  `inputType === 'deleteByCut'`.
* **Non-goals:** `formdata` event, Constraint Validation for custom
  elements, `showPicker`, `execCommand`.
* **RAM budget:** less than before (no per-wrapper control state); pattern
  cache ≤ 16.

#### F3-Style — `crates/css/` (`lumen-css`)

* **Responsibilities:** UA stylesheet for controls in light and dark
  (`appearance: auto` on `input select textarea button`; sizes/padding/
  borders/radius as §9.2 "Rendering"; `::placeholder` default color; focus
  border via `:focus-visible`; disabled colors; `cursor: text` on text
  controls; `select option, optgroup { display: none }` only for
  drop-down selects, block rows in list boxes); properties `appearance`/
  `-webkit-appearance`, `accent-color`, `caret-color` (`auto` → `None`);
  pseudo-classes `:checked :indeterminate :disabled :enabled :read-only
  :read-write :placeholder-shown :default :valid :invalid` from flags (no
  attribute guessing), `:required :optional` from the attribute;
  `::placeholder` (also `::-webkit-input-placeholder`) and `::selection`
  pseudo styles per the `StyleMap` invariant; state invalidation maps
  widened to 16 bits.
* **Acceptance (isolated):** `DocBuilder` docs with flags set by hand:
  `input:checked` matches only with `CHECKED`; `:enabled` false for
  `DISABLED` and for a `<div>`; `:read-only` true for a checkbox and a
  `readonly` input; `restyle` after toggling `CHECKED` returns `Repaint`
  for a color-only rule and `None` without `:checked` rules;
  `appearance: none` / `-webkit-appearance: none` parse; `accent-color:
  red` inherits; `input::placeholder { color: red }` yields a pseudo style
  only when the placeholder attribute is non-empty; `::selection` style only
  with an author rule; dark UA control colors under `color-scheme: dark`.
  Existing benches unchanged.
* **Non-goals:** §9.1 "Out" pseudo-classes, `field-sizing`, `resize`.
* **RAM budget:** pseudo styles only where the invariant says; no new caches.

#### F3-Layout — `crates/layout/` (`lumen-layout`)

* **Responsibilities:** §9.2 "Rendering": controls as atomic inline-level
  `Control(Widget)` fragments with intrinsic sizes (`size` × average char
  width for inputs, `cols`/`rows` for textareas, widest option label +
  arrow area for selects, label width for buttons, 13 px squares for
  checkbox/radio, 129×16 range) overridable by CSS; inner text from the
  value/default (`Document::control` or the DOM default), placeholder with
  the `::placeholder` style, password bullets, button and select labels;
  `white-space` pre/pre-wrap, scroll offsets applied; selection highlight
  boxes + selected-text color for the focused control; list boxes;
  `TextControlGeometry` for the focused text control with the used scroll
  keeping the selection focus visible; `appearance: none` → `Plain` (and
  checkbox/radio without native parts).
* **Acceptance (isolated):** `DocBuilder` + `simple_styles` (+ manual
  `ControlState`/flags) + `FixedWidthText`: `<input size=20>` width =
  20 × advance + padding/border; CSS `width: 300px` wins; value "abc"
  yields one inner text fragment with node = the input and range 0..3;
  empty value with placeholder yields placeholder text in the pseudo style;
  password shows `•`×n with value ranges; textarea wraps at its width and
  geometry has one `CaretLine` per visual line with ascending stops; a long
  value with the caret at its end gets a used scroll > 0 and stops inside
  the clip; selection 1..3 produces one highlight box spanning those stops;
  checkbox with `CHECKED` → `Widget::Checkbox{checked: true, ..}`;
  `appearance: none` → `Plain`; select shows the `CHECKED` option's label;
  `<button>` stays `Box`; no `text_control` when nothing is focused.
  5,000 paragraphs + 1,000 inputs < 350 ms release (`#[ignore]`).
* **Non-goals:** incremental relayout, `field-sizing`, vertical text in
  controls.
* **RAM budget:** geometry for the focused control only; layout stays
  stateless.

#### F3-Paint — `crates/paint/` (`lumen-paint`)

* **Responsibilities:** `FragmentKind::Control`: paint like `Box`, then the
  widget (checkbox fill + `Icon::Check`/`Dash`, radio ring + dot as
  rounded `Rect`s, `Icon::ChevronDown` at the inline end of drop-downs,
  range track + filled part + thumb) in the accent color (`accent_color` or
  `#0075FF`/`#99C8FF` by the used scheme) and gray when the fragment's style
  is the disabled one (UA sheet sets `color: GrayText`); children clipped
  to the padding box (rounded when radii); rasterize `DisplayItem::Icon`
  anti-aliased with tiny-skia paths, scaled to the rect.
* **Acceptance (isolated):** hand-built `LayoutTree`s: a checked checkbox
  emits background + border + `Icon::Check`; unchecked emits no icon;
  indeterminate emits `Dash`; a Control's text child is preceded by a
  `PushClip` of the padding box and followed by `PopClip`; `Range{0.5}`
  thumb centred; raster: a `Check` icon in a 13 px box at scale 2 has
  colored pixels on the diagonal and none in the top-left corner. 1080p
  text frame still < 30 ms.
* **Non-goals:** focus rings beyond CSS borders (no `outline` property yet),
  native Windows themes.
* **RAM budget:** no new caches.

#### F3-HtmlNet — `crates/html/` (`lumen-html`) and `crates/net/` (`lumen-net`)

* **Responsibilities (html):** implement html5ever's
  `TreeSink::associate_with_form`: record `ControlState::parser_form` for
  form-associated elements whose form is not an ancestor at the end of the
  parse (drop entries that would be redundant, so ordinary forms create no
  state); only full-document parses record (controls inserted by fragment
  parsing find their form by ancestry or `form=`).
* **Responsibilities (net):** verify and fix POST navigation semantics:
  `Request.referrer` → `Referer`, caller-supplied `Content-Type`/`Origin`
  passed through, POST responses never cached and invalidating the cached
  GET of that URL, 307/308 keep method and body, 301/302/303 → GET without
  body or `Content-Type`; `file:`/`data:`/`about:` POSTs behave as GET.
* **Acceptance:** html — `<table><form id=f><tr><td><input name=a></td></tr></form></table>`
  leaves the input outside the form in the tree with `parser_form ==
  Some(f)`, a normal `<form><input></form>` creates no `ControlState`;
  net — in-test server: POST body + headers arrive byte-exact, 303 after
  POST becomes a body-less GET, 307 re-POSTs the body, a POST response is
  not served from cache for a following GET, `Referer` present.
* **Non-goals:** legacy-charset form encoding, HTTP/2.
* **RAM budget:** no new caches; parser state freed with the sink.

#### F3-Shell — `crates/shell/` (`lumen-shell`, binary `lumen`)

* **Responsibilities:** caret overlay and blinking from `TextInput` (§9.2
  "Caret"; damage-only present); IME (`set_ime_allowed`, cursor area from
  the caret, `Ime::Commit` → `Text` chars, preedit overlay, disabled for
  passwords); make sure Ctrl+A/C/V/X/Z/Y/Shift+Z, Shift+Insert/Ctrl+Insert,
  Backspace, Home/End reach the page when it has focus (shell shortcuts
  only for its own keys); `SetClipboard` → `clipboard::copy`;
  `RequestPaste` → helper-thread `clipboard::paste` → `Paste` to the
  requesting tab (dropped if the tab is gone); select popup UI and
  `SelectPopupReply` (§9.2 "Select popup"), closing it on tab switch,
  scroll, window deactivation, navigation; validation bubble UI;
  `OpenUrl{post}` → `Navigate{post}` for every disposition; session entries
  keep `Arc<PostData>` ≤ 64 KiB; resubmission confirm on reload/back/
  forward; respawned discarded tabs load POST entries as GET; end-to-end
  verification of §9.1 on real pages and local fixtures with JS on and off
  (`PrintWindow` captures of lumen's own window only, never synthetic
  desktop input — drive input in-process); re-measure §1.5 and §9.4 into
  `MEMORY.md`.
* **Acceptance:** unit tests without a window: caret blink state machine
  (on/off timing, restart on `TextInput`, hidden when unfocused or
  `show_caret: false`), popup state machine (keys, type-ahead, reply,
  dismiss on tab switch), bubble timeout/dismiss, `OpenUrl{post}` →
  `Navigate{post}` in the fake `TabSpawner`, reload of a POST entry asks
  and re-posts on OK / does nothing on Cancel, body > 64 KiB not kept,
  paste round trip with a fake clipboard. Manual/e2e: typing into
  DuckDuckGo HTML search and submitting (JS off and on), a local POST form
  echoed by an in-test HTTP server, checkbox/radio/select/textarea on a
  local fixture, Wikipedia search box; RAM per §9.4.
* **Non-goals:** form autofill, password manager, context menus, native
  OS popup windows.
* **RAM budget:** §9.4 rows "Caret", "Select popup", "POST bodies".

---

## 10. Phase 4 — frameless window, themes, settings, optimizations

Phase 4 makes Lumen look and behave like a finished browser and makes it
leaner: (1) **no native title bar** — the tab strip is the window's top
row, Lumen draws minimize/maximize/close at its right end (user screenshot,
2026-11-30: the dark-grey Windows caption band with the icon and
"about:blank - Lumen" above Lumen's light-grey tab strip must disappear;
nothing may sit above the tabs); (2) **themes** (light, dark, follow-system
and four colored ones) for all chrome and the new-tab page; (3) a real
**settings** UI persisted to disk and applied live; (4) **measured
optimizations** in every crate. §1.5 targets stay; §10.7 adds phase-4 ones.

### 10.1 Profiling baseline (P4-0, 2026-11-30)

Release build (thin LTO), this machine, fresh `%APPDATA%`, no input sent to
any window. In-process numbers come from `crates/shell/examples/probe.rs`
(real services wrapped in timing decorators, 1920×1004 viewport, no
window; times are wall clock per call; `cargo run --release -p lumen-shell
--example probe -- [js|nojs] [url]`); "real" numbers from `lumen.exe
--size=1920x1080` via `Get-Process` (`crates\shell\examples\measure.ps1`). Wikipedia =
"Rust (programming language)". Ranges are 2–4 runs.

| Area | Finding |
|---|---|
| Binary | `lumen.exe` 16.98 MB on disk: `.text` 9.21 MB, `.rdata` 2.22 MB, `.pdata`+`.xdata` 0.51 MB, and ≈ 4.9 MB COFF symbol table (38,624 symbols; `strip = "debuginfo"` keeps symbols). Code by origin: QuickJS C 0.94 MB, `core` 0.80, other C 0.50, lumen-css 0.40, rustls 0.39, read-fonts+skrifa 0.66, lumen-page 0.32, taffy 0.31, harfrust 0.29, lumen-layout 0.29, usvg 0.22, tiny-skia 0.20, zeno 0.20, image-webp 0.18. The symbol table is not mapped, so it costs disk, not RAM. |
| Startup | Window handle 39–85 ms after process start; private 18.8 MB, 9–10 threads. In-process: `CosmicTextSystem::new` 13–26 ms (font scan, on the UI thread before the window exists), `CssEngine::new` 0.8 ms, all other services < 0.1 ms; `about:newtab` first engine frame 20–24 ms after spawn (layout 1.3–1.6 ms). |
| Per-tab baseline | One `about:blank` engine: +0.18–0.28 MB private. |
| Window buffers | softbuffer 7.9 MB + `Painter` scratch pixmap 7.7 MB at 1080p (first raster of a 1920×1004 page: +15 MB in the probe incl. its own buffer). |
| Wikipedia load, JS on | First frame 734–774 ms, `LoadFinished` 1.15–1.21 s. Until `LoadFinished`: `compute_styles` 142–184 ms ×1, `restyle` 255–318 ms ×2, full `layout` 230–240 ms ×5, display list 18–22 ms ×5, CSS parse 9 ms; 34–35 fetches, 1.55 MB bodies (document 1.08 MB `private, max-age=0`; 2 sheets 228 KB; 1 script 71 KB; 31 images 239 KB). Next 8 s (scripts settling): 3 more full `compute_styles` (439–523 ms), 6–7 restyles (405–668 ms), 6–7 full layouts (255–363 ms), 977 `select` calls (30–36 ms). **Style is 1.3–1.9 s of ≈ 2.5–2.9 s engine time in the first 9 s.** JS off: `compute_styles` 125 ms ×1, no restyles. |
| Wikipedia RAM | In-process +35.5–38.0 MB at `LoadFinished`, +56.3–57.9 MB settled (JS off +36.1 / +38.6): JS costs ≈ +19 MB. Real exe: 74.7–76.0 MB settled at 25 s (target 80). |
| Search-box click, JS on | 410–564 ms from click to `TextInput` (Codex typeahead loads): 21–23 restyles (432–611 ms), 8–9 full layouts (335–393 ms), 2 full `compute_styles` (290–348 ms), 5–6 fetches. |
| Typing, JS on | 25 chars 450 ms apart, engine only: `TextInput` p50 7.5–8.6 ms, p90 11.2–15.2, max 11.6–23.6; `FrameReady` p50 10.5–12.3, p90 14.5–21.6. Per key: restyle p50 6.8–7.1 / p90 11.5–14.1 ms; **display list rebuilt whole (≈ 9,800 items) 6.2–6.5 / 7.8–7.9 ms**; `relayout_subtrees` 0.6–0.8 / 1.1–1.4 ms; `relayout_controls` 0.1 ms; 1 key in 25 fell back to a 46–50 ms full layout. JS off: `TextInput` p50 6.0 / p90 8.2, display 4.1 / 5.4. The shell-measured end-to-end p90 of 28–43 ms therefore spends ≈ 15–25 ms in the shell: full chrome rebuild + full-window raster (page 4.5–6 ms warm) + full-window present per frame. |
| Typing RAM, JS on | 25 chars: **+10.7–12.6 MB private** (61–85 fetches, 3.2–3.4 MB: suggestion JSON + thumbnails), 80.4–80.5 MB in-process — the real exe would exceed 80 MB after a search [INFERENCE: not measured in the exe]. |
| Tab close residue | Shutting the Wikipedia tab frees 23.6–38.8 MB; 40–44 MB stay over the `about:newtab` baseline (JS off: 33 MB): 15.4 MB raster buffers + HTTP cache 0.6–2.3 MB + shape cache 2.1 MB + glyph cache 0.2 MB ⇒ **≈ 15–22 MB held by the allocator / unknown**. `HeapCompact` on all 3 process heaps returns 0.02 MB. Segment heap via an external `lumen.exe.manifest`: 74.7 / 75.2 vs 76.0 MB (inconclusive; activation not verified). |
| Caches | HTTP cache 1.57–2.33 MB (51–79 entries) of 8 MiB after Wikipedia + typing — not a lever. Shape cache 2.08 MB = at its 2 MiB budget (2,346 runs); glyph cache 0.18 MB (825 glyphs). |
| Raster | 1920×1004 Wikipedia viewport: 21–28 ms cold (glyph cache empty), 4.5–6.0 ms warm (9,800 items). |
| Idle | Blank tab, and Wikipedia + a hidden live example.com: **0 ms CPU over 20 s** (real exe); in-process 0 events in 10 s visible and hidden. Idle wakeups are not a problem; keep it that way. |

Consequences, in priority order: style work on script-heavy pages (CSS),
the window-sized paint scratch (paint, −7.4 MB everywhere), JS-on RAM
growth while typing (script/page), the shell's per-frame full redraw
(shell), whole-list display rebuilds per key (paint/page), allocator
residue (shell), text start-up on the UI thread (text), symbol table (root
profile).

### 10.2 Frameless window (P4-Frame)

Goal: the window has no native caption. Its top row is the tab strip
(`theme.frame` color, tabs start 6 px below the top edge); the empty strip
area moves the window; minimize / maximize-restore / close are drawn by
Lumen at the right end of the strip, full strip height, 46 px wide each,
colored by the theme (close turns `caption_close_hover` red on hover).
Window outline: Windows 11 rounded corners and the DWM shadow, no
1-px colored border beyond what DWM draws.

* **winit (no unsafe):** `Window::default_attributes().with_decorations(false)`
  plus `WindowAttributesExtWindows::with_undecorated_shadow(true)` (winit
  extends the DWM frame by 1 px for the shadow and, on Windows 11, rounded
  corners) and `with_corner_preference(CornerPreference::Round)`; maximize/
  minimize/restore via `set_maximized`, `set_minimized`, `is_maximized`;
  fallback move/resize via `drag_window()` / `drag_resize_window(dir)`;
  `WindowExtWindows::set_border_color` only if DWM's default border looks
  wrong on a theme. winit's own `WM_NCCALCSIZE` for undecorated windows
  makes client = window and clamps a maximized window to the monitor work
  area (`rcWork`, checked in winit 0.30.13's event loop) — verify (no part
  of the strip may be cut off when maximized; no gap). winit has **no**
  `WM_NCHITTEST` handling, so edge/corner resizing of an undecorated window
  is ours (subclass below; `drag_resize_window` is the fallback).
* **Win32 subclass (`sys`, the shell's only `unsafe`):** Snap Layouts appear
  only when `WM_NCHITTEST` answers `HTMAXBUTTON`, which winit cannot do.
  Decision: subclass the winit window with `SetWindowLongPtrW(GWLP_WNDPROC)`
  + `CallWindowProcW` (classic subclassing; `SetWindowSubclass` needs
  comctl32 v6 and therefore an activation-context manifest). The procedure
  handles only: `WM_NCHITTEST` (call the original first; if it says
  `HTCLIENT`, map the point with the current `frame::HitRegions` (device px):
  resize band (top 5 px / sides / bottom / corners, `GetSystemMetricsForDpi`
  border width, none while maximized) → `HTTOP…HTBOTTOMRIGHT`; maximize
  button → `HTMAXBUTTON`; strip space outside tabs/new-tab/caption buttons →
  `HTCAPTION` (native drag, Aero Snap, double-click maximize, right-click
  system menu); everything else `HTCLIENT`); `WM_NCLBUTTONDOWN/UP`,
  `WM_NCMOUSEMOVE`, `WM_NCMOUSELEAVE` for `HTMAXBUTTON` (swallowed; reported
  through `frame::install`'s `notify` → `UserEvent::Frame(FrameEvent::…)`
  so the app draws hover/pressed and toggles maximize on click; register
  `TrackMouseEvent(TME_NONCLIENT | TME_LEAVE)`). Regions live in a
  thread-local `RefCell` (the window procedure runs on the UI thread),
  updated by `frame::set_regions` (already called by `app.rs` when the
  layout changes). Minimize/close stay client area (winit mouse events →
  `Hit::Caption` → `caption_click`). Every `unsafe` block has a `SAFETY:`
  comment; nothing outside `sys.rs` uses `unsafe` (`lib.rs` is
  `deny(unsafe_code)`, `sys` alone `allow`s it — same model as §2.1).
* **DWM:** `DWMWA_USE_IMMERSIVE_DARK_MODE` = theme is dark (border and
  system menu colors), set on start and in `frame_theme_changed`;
  `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND` if winit's attribute is
  not enough.
* **HiDPI:** all frame geometry is CSS px × `scale_factor`; regions are
  re-sent on `ScaleFactorChanged`; the resize band uses the DPI-aware
  system metric.
* **Maximized:** `app.maximized` follows `Resized`/`is_maximized()`; the
  maximize glyph becomes "restore"; no resize band; tabs keep their 6 px
  top margin (the strip never extends off-screen).
* **Inactive window:** `theme.frame_inactive` strip and
  `caption_icon_inactive` glyphs (`CaptionState::active`).
* Keyboard: Alt+F4 (winit), Alt+Space (system menu via `HTCAPTION`/
  `WS_SYSMENU`), Win+↑/↓/←/→ (Aero Snap; needs the thick-frame style
  winit keeps for resizable windows) must keep working.
* Window title: `set_title` stays (taskbar, Alt+Tab) though not drawn.

### 10.3 Themes (P4-Themes)

* `theme::Theme` (landed, ≈ 40 named colors: strip/frame, tabs, caption
  buttons, toolbar, icons, omnibox, accent/selection, bookmarks bar,
  surfaces for dialogs/select lists/bubbles/notices, highlight, status
  bubble, warning, new-tab page) + `scheme: ColorScheme`. `ThemeId` =
  `System` (default), `Light`, `Dark`, `Ocean` (light base, blue frame),
  `Forest` (dark, green), `Rose` (light, warm rose), `Midnight` (dark,
  purple). `theme::resolve(id, os_scheme)` → palette; `System` picks
  Light/Dark from the OS app theme (`WindowEvent::ThemeChanged`, live).
* The light/dark base is the page preference: `App::apply_theme` (landed)
  sends `SetColorScheme(theme.scheme)` to every engine, paints frameless
  tabs' canvas white/`DARK_CANVAS`, hands the theme to `Pages` (themed
  `about:newtab`, settings page CSS) and reloads open new-tab pages, and
  calls `frame_theme_changed` (DWM dark mode). Switching is live and costs
  one chrome redraw plus restyles of pages whose CSS uses
  `prefers-color-scheme`.
* Every chrome builder takes `&Theme` (landed signatures); `chrome.rs`
  constants become theme fields. `newtab::html(&Theme)` (landed stub, falls
  back to lumen-net's page) returns a ≈ 2 KB generated page: centered
  search form (`action` = the configured search engine, from `Pages`'
  settings), theme colors inline, no script, no images.
* Bookmarks bar (Appearance setting): P4-Themes lays it out
  (`ChromeLayout::bookmarks`, `height` grows by 28 px) and draws
  `ChromeView::bookmarks`; `app.rs` already routes `Hit::Bookmark(i)`
  (left: navigate, middle/Ctrl: background tab) and re-lays out on toggle.
* RAM: one `Theme` value in `App` and one in `Pages`; no per-tab state.

### 10.4 Settings model (P4-Settings)

`settings::Settings` (landed with defaults = phase-3 behavior), persisted
as `%APPDATA%\Lumen\settings.tsv`: `key\tvalue` lines, first `version\t1`,
list values repeat the key, unknown keys kept and written back, a bad
value resets only its key, atomic temp-file + rename (same family as
`history.tsv`/`bookmarks.tsv`/`cookies.tsv`). Written only when a setting
changes (and the session at exit).

| Setting | Default | Applied by | Live? |
|---|---|---|---|
| `theme` | `system` | `App::apply_theme` → chrome, engines' color scheme, new-tab page, DWM | immediately |
| `page_zoom` (%) | 100 | `App::set_page_zoom` (P4-Shell: page viewport = device px / (scale × zoom), input/caret/popup/bubble coordinates, raster scale) | immediately, all tabs |
| `show_bookmarks_bar` | off | chrome layout height → viewport resize | immediately |
| `startup` (`newtab`/`continue`/`pages`), `startup_page`* | `newtab` | `App::startup_urls` at start; `save_state` writes `session.tsv` (tab URLs + active index) at exit; restored tabs load lazily (only the active one) | next start |
| `search` (`ddg_html`/`ddg`/`google`/`bing`/`wikipedia`/`custom`), `search_custom` (`%s` template) | `ddg_html` | `Omnibox::classify` / `target`; new-tab search form | immediately |
| `javascript` | on | `EnginePrefs::javascript`, read by lumen-page when a navigation starts (a document keeps its mode; the settings page says "applies to pages loaded from now on") | next navigation |
| `block_third_party_cookies` | off | `EnginePrefs` → lumen-net per request via `Request::top_level` | next request |
| `do_not_track`, `global_privacy_control` | off | `EnginePrefs` → lumen-net `DNT: 1` / `Sec-GPC: 1` (landed); lumen-script `navigator.doNotTrack` / `globalPrivacyControl` | next request / document |
| `max_live_tabs` (1–16), `discard_after_minutes` (0 = never) | 3, 10 | `TabManager::set_discard_policy` (landed) | next tick (apply also ticks once) |
| `throttle_background` | on | `EnginePrefs::throttle_background` → lumen-page on `SetVisible(false)` | immediately for newly hidden tabs |
| actions: clear history / cookies / cache | — | `GlobalHistory::clear` (+ `:visited` set) via `TabManager::history_mut`; `NetFetcher::clear_cookies` / `clear_cache` (landed) | immediately |
| About | — | version (`CARGO_PKG_VERSION`), `sys::process_private_bytes` (landed), per-tab `TabMemory` (`EngineCommand::ReportMemory` → `EngineEvent::Memory`, landed; requested when the settings page opens, shown on the next render/refresh) | on view |

Downloads do not exist in Lumen, so there is no downloads section.
`--disable-javascript` stays authoritative (no script engine; the setting
cannot turn JS on). Engine-affecting settings flow through one
`Arc<EnginePrefs>` (`EngineServices::prefs`, also `NetFetcher::with_prefs`):
one atomic byte, read lock-free on every navigation/request.

### 10.5 Settings UI and the privileged bridge (P4-Settings)

**Decision: `about:settings` stays an HTML page rendered by the engine**,
not shell-drawn. Phase 3 gave the engine forms (text fields, checkboxes,
radios, selects, buttons, GET submission) and phase 2 CSS, so the UI costs
no new shell widgets (a shell-drawn settings UI would need text fields,
lists and scrolling — the second UI toolkit §2 rejects), gets keyboard
navigation/IME/clipboard for free, is themed by generated CSS, and its RAM
(≈ 1–2 MB while open) is freed with the tab.

Security — page content must never reach privileged settings APIs:

1. **Rendering never changes state.** `Pages::fetch` only renders (also
   for `about:settings?…` typed into the omnibox or reloaded).
2. **One bridge, GET submissions.** Each section is a
   `<form method=get action="about:settings">` with a hidden
   `section=<name>` (so unchecked checkboxes mean "off") and a Save
   button; theme choices are links (`about:settings?theme=dark`), actions
   are `about:settings?action=clear&what=history,cookies,cache`. The page
   emits `OpenUrl`; `App::settings_request(tab, epoch, url)` (landed hook,
   runs before every other `OpenUrl` handling) applies it **only if
   `TabManager::is_internal(tab, epoch)`** (landed: the tab's current
   engine committed an `about:` URL; decided at commit, `pushState` cannot
   change it, and events of a document are ordered before the next
   document's commit). Then it saves, applies live, and replaces the
   settings entry (`about:settings`, no history growth).
3. **Web content cannot reach `about:` pages with parameters.** `OpenUrl`s
   to `about:settings?…`/`about:import?…` from non-internal tabs are
   dropped (consumed by `settings_request`); `about:import` interception
   already uses `is_internal` (landed, replaces the old "active tab is an
   `about:` page" check). lumen-net refuses redirects to non-HTTP(S)
   schemes (P4-NetText). Internal documents (`about:settings`,
   `about:bookmarks`, `about:newtab`) get no JS context (P4-ScriptPage) and
   contain no `<script>`/`on*` attributes; every interpolated string is
   escaped (`esc`).
4. Values are validated by `Settings` parsing (ranges clamped, unknown
   enum values ignored); a forged submission from an internal page can at
   worst set a valid setting.

### 10.6 Contract changes and shell scaffolding (applied by P4-0)

Applied up front; every consumer adapted behavior-preservingly;
`cargo check/test/clippy --workspace --all-targets` green (692 tests).

| # | Change | Why / consumer |
|---|---|---|
| 1 | `common::prefs::{Prefs, EnginePrefs}` (one `AtomicU8`: `javascript`, `block_third_party_cookies`, `do_not_track`, `global_privacy_control`, `throttle_background`); `EngineServices::prefs: Arc<EnginePrefs>` | Live engine settings without restarting engines; `Arc::default()` in tests. |
| 2 | `net::Request::top_level: Option<Url>` (lumen-script's fetch/XHR already fill it with the document URL) | Third-party cookie blocking needs the top-level site; page subresources: P4-ScriptPage. |
| 3 | `msg::EngineCommand::ReportMemory`, `msg::EngineEvent::Memory(TabMemory)`, `msg::TabMemory` (+ `total`) | Per-tab memory on the About section; page ignores it until P4-ScriptPage; shell stores it (`Tab::memory`). |
| 4 | `style::StyleEngine::restyle_sheets` (default = `compute_styles`) | Sheet-set changes (inserted `<style>`/`<link>`) without a full recompute (P4-Style implements, P4-ScriptPage calls). |
| 5 | `display::DisplayListBuilder::patch(tree, &mut list, roots) -> bool` (default `false`) | Typing rebuilt ≈ 9,800 items per key (P4-LayoutPaint implements, P4-ScriptPage calls). |
| 6 | Workspace deps: `windows-sys` 0.61.2 (shell only, features listed in `Cargo.toml`) and `bytemuck` 1.25.2 (paint) — both already in the lock file | Frame subclass/DWM/process memory; raster straight into the window buffer. |
| 7 | lumen-net: `NetFetcher::with_prefs`, `clear_cache`, `cache_bytes`, `clear_cookies`; `DNT`/`Sec-GPC` headers from prefs | Settings actions and privacy headers. |
| 8 | Shell: `#![deny(unsafe_code)]` + `sys` (allowed; `process_private_bytes`); new modules `frame`, `theme`, `settings`, `newtab`, `app_frame`, `app_settings` (child modules of `app` adding `impl App` blocks); `ShellDeps::settings`; `main` loads settings and builds `EnginePrefs`; `Pages::{set_settings, settings_snapshot, set_theme, bar_items}` + `about:newtab` interception; `TabManager::{is_internal, set_discard_policy, request_memory, history_mut}`, `Tab::memory`; `ChromeLayout::new(width, tabs, &LayoutOptions)` with `caption`, `bookmarks`, `height`; `Hit::{Caption, Drag, Bookmark}`; `ChromeView::{theme, caption, bookmarks}`; builders take `&Theme`; `UserEvent::Frame`; `App::{apply_theme, set_page_zoom, open_bookmark}` and hook calls (`frame_press`, `frame_cursor`, `caption_click`, `frame_window_event`, `frame_event`, `frame_theme_changed`, `apply_settings`, `settings_request`, `startup_urls`, `save_state`, `frame::set_regions`); `Omnibox::classify`; `discard::next_deadline` overflow-safe (`Duration::MAX` = never). | Exclusive files per package (§10.8). Hooks are no-ops until their owner fills them; `#[expect(dead_code)]` marks landed API the owner must start using (the expectation fails once used — delete it then). |

`frame::FRAMELESS` was `false` until P4-Frame landed (native title bar,
no caption buttons laid out, `Hit::Drag` inert); P4-Integration removed
the switch once the frameless window was the only path.

### 10.7 Phase-4 targets

§1.5 RAM targets stay (JS on). Additional, measured by the owners in
isolation and re-measured by P4-Integration:

| Item | Baseline (§10.1) | Target |
|---|---|---|
| Startup: process start → first presented frame | window 39–85 ms; text init 13–26 ms on the UI thread | ≤ 120 ms to first frame; `CosmicTextSystem::new` ≤ 3 ms on the UI thread |
| Blank tab RAM | 18.8 MB | ≤ 12 MB (no paint scratch) |
| Wikipedia JS on, settled 25 s | 74.7–76.0 MB | ≤ 68 MB |
| Wikipedia JS on, after typing 25 chars in search | ≈ 85 MB [INFERENCE] | ≤ 76 MB |
| 10 tabs, 1 visible, 3 live | 137.0 MB | ≤ 125 MB |
| Wikipedia JS on style time, first 9 s | 1.3–1.9 s | ≤ 0.6 s |
| Search-box click → `TextInput` | 410–564 ms | ≤ 250 ms |
| Typing, engine `FrameReady` p90 (probe) | 14.5–21.6 ms | ≤ 10 ms |
| Typing, end to end in the shell (key → presented) p90 | 28–43 ms | ≤ 25 ms |
| Idle CPU (blank; Wikipedia + hidden tab), 20 s | 0 ms | stays ≤ 20 ms |
| `lumen.exe` size | 16.98 MB | ≤ 12.5 MB (strip symbols) |
| Theme switch | — | ≤ 1 chrome frame; 0 B extra per tab |
| Settings page | — | ≤ 2 MB while open, 0 after closing |

### 10.8 Work packages

Rules of §5 apply (exclusive ownership, `cargo test -p` / `cargo clippy -p
… --all-targets` clean, format only your files/crate, update only your §6
row, contract requests to §7 "Phase 4"). The shell is split by file; nobody
edits a file they do not own — need a hook in someone else's file? Message
its owner (or Main). Every optimization reports before/after numbers
measured the same way (probe or real exe) in its §6 row. No agent sends
synthetic input to the desktop or captures the screen: drive input
in-process (engine tests, probe) or post messages to lumen's own HWND;
capture only lumen's window with `PrintWindow`; run `lumen` with a fresh
`%APPDATA%`; never `cargo clean`; no git commits.

| WP | Owned paths (exclusive) | Delivers |
|---|---|---|
| P4-0 | `crates/common/`, root `Cargo.toml`, `Cargo.lock`, `PLAN.md` | §10 design, scaffolding (done; Main afterwards) |
| P4-Frame | `crates/shell/src/{frame.rs, sys.rs, app_frame.rs}` | frameless window |
| P4-Themes | `crates/shell/src/{theme.rs, newtab.rs, chrome.rs}` | palettes, themed chrome/new-tab page, bookmarks bar drawing |
| P4-Settings | `crates/shell/src/{settings.rs, internal.rs, app_settings.rs, main.rs, omnibox.rs, history.rs}`, `crates/shell/tests/`, `crates/import/` | settings store, `about:settings` UI + bridge, startup/session, search engines, clear data, About |
| P4-Shell | `crates/shell/src/{app.rs, tabs.rs, discard.rs, session.rs, caret.rs, popup.rs, bubble.rs, keys.rs, dialog.rs, clipboard.rs, lib.rs}`, `crates/shell/Cargo.toml`, `crates/shell/build.rs` (new), `crates/shell/examples/` | page zoom plumbing, damage-limited redraw, allocator residue, typing end-to-end |
| P4-Style | `crates/css/` | restyle cost on script-heavy pages, `restyle_sheets` |
| P4-LayoutPaint | `crates/layout/`, `crates/paint/` | raster into the window buffer, `DisplayListBuilder::patch`, fewer full-layout fallbacks |
| P4-ScriptPage | `crates/script/`, `crates/page/` | prefs adoption, `top_level`, `ReportMemory`, call new contracts, JS-on RAM while typing |
| P4-NetText | `crates/net/`, `crates/text/`, `crates/html/` | third-party cookies, redirect guard, lazy font scan, shape-cache tuning |
| P4-Integration | `crates/shell/MEMORY.md`; after all others: any file, coordinated with Main | end-to-end checks, re-measurement, `strip` proposal |

All packages start now; none needs another's code to pass its own tests.
Cross-package effects appear only end to end (integration order at the end
of §6).

#### P4-Frame — `frame.rs`, `sys.rs`, `app_frame.rs`

* **Responsibilities:** §10.2. `frame::window_attributes` (undecorated,
  shadow, round corners), `install` (subclass + DWM), `set_regions`,
  `draw_caption` (minimize `—`, maximize `☐`/restore two squares, close
  `✕` as AA strokes via `DisplayItem::Icon`-like rects/paths or glyphs from
  the UI font, hover/pressed backgrounds, close red), `FRAMELESS = true`;
  `app_frame`: `frame_press` (fallback `drag_window`/`drag_resize_window`,
  double-click on strip → toggle maximize when not handled natively),
  `frame_cursor` (resize cursors at edges when not maximized),
  `caption_click` (minimize/maximize-restore/close = same path as
  `CloseRequested`), `frame_window_event` (`Resized` → `maximized`,
  `Focused` → redraw for inactive colors, `ScaleFactorChanged` → regions),
  `frame_event` (NC hover/press/click of the maximize button),
  `frame_theme_changed` (DWM dark mode).
* **Interfaces:** reads `Theme` caption fields; `HitRegions` from
  `ChromeLayout`; posts `UserEvent::Frame` via the `notify` closure.
* **Acceptance:** unit tests: `CaptionLayout` geometry at 1×/1.5×/2×,
  `HitRegions` → hit codes for a grid of points (tabs/new-tab client,
  strip gaps caption, caption buttons, edges/corners resize, none while
  maximized); `cargo clippy -p lumen-shell` clean with `unsafe` only in
  `sys.rs`, each block with `SAFETY:`. Manual (posted messages to lumen's
  HWND only + `PrintWindow`): the **top rows of the capture are the tab
  strip in `theme.frame` color — no caption band, no icon, no title text
  above the tabs**; three caption buttons at the right end; maximize via a
  posted `WM_SYSCOMMAND SC_MAXIMIZE` → capture shows the strip fully
  on-screen, restore glyph; `WM_NCHITTEST` sent to the HWND over the
  maximize button returns `HTMAXBUTTON` (Snap Layouts), over empty strip
  `HTCAPTION`, at the bottom-right corner `HTBOTTOMRIGHT`; dark theme sets
  immersive dark mode; resize via posted `WM_SYSCOMMAND SC_SIZE` is not
  required. RAM: +0 (≤ 50 KB).
* **Non-goals:** custom system menu, tab dragging between windows, window
  transparency/Mica, title text drawing.

#### P4-Themes — `theme.rs`, `newtab.rs`, `chrome.rs`

* **Responsibilities:** §10.3: the six palettes + `System`; replace every
  color constant in `chrome.rs` (tabs, toolbar, omnibox, dialog, select
  list, validation/status bubbles, page notice, preedit) with theme fields;
  `frame`/`frame_inactive` strip background from `ChromeView::caption.active`;
  bookmarks-bar layout (`LayoutOptions::bookmarks_bar`, 28 px row, items
  ≤ 160 px with ellipsis, overflow hidden) and drawing; `newtab::html`
  (themed page with the search form; reads the search template given to
  it — coordinate the parameter with P4-Settings: `html(theme, search_action:
  &str)` is acceptable, changing the call in `internal.rs` is P4-Settings').
* **Acceptance:** unit tests: every palette has WCAG contrast ≥ 4.5:1 for
  `tab_text`/`frame`, `omnibox_text`/`omnibox`, `surface_text`/`surface`,
  `highlight_text`/`highlight`, `ntp_text`/`ntp_background`; dark palettes
  have `scheme == Dark`; `build_chrome` with each theme uses no color
  outside the palette (scan the list); bookmarks bar hit testing and
  height; new-tab HTML contains no `<script` and escapes the action URL.
  Manual: `PrintWindow` of Light/Dark/Ocean with the new-tab page.
* **Non-goals:** user-defined colors, background images, per-site themes.

#### P4-Settings — `settings.rs`, `internal.rs`, `app_settings.rs`, `main.rs`, `omnibox.rs`, `history.rs`, `crates/shell/tests/`, `crates/import/`

* **Responsibilities:** §10.4–10.5: `Settings::load`/`save` (+ form
  parsing per section, clamping), `about:settings` sections (Appearance,
  Startup, Search engine, Privacy and security with clear-data buttons,
  JavaScript, Performance/Memory, Import (existing), About), CSS from the
  theme; `settings_request` bridge (incl. dropping parameters from
  non-internal tabs), `apply_settings` additions (search engine → omnibox,
  `request_memory` on settings open, bookmarks-bar items), `startup_urls`
  and `save_state` (`session.tsv`), search engines in `omnibox.rs`
  (`Omnibox::classify`), `GlobalHistory::clear` (+ `:visited`),
  `Pages::bar_items` (the "Bookmarks bar" folder, else the first 20),
  `main.rs`: always create `ScriptEngine` unless `--disable-javascript`
  once lumen-page honors `prefs.javascript` (until then keep today's line).
* **Acceptance:** unit tests: settings round trip (all fields, lists,
  unknown keys kept, bad values → per-key default, missing file →
  defaults, newer `version` read); form parsing per section incl. absent
  checkboxes = off; bridge: applied from an internal tab, ignored from a
  web tab and from a stale epoch; `is_internal` false after navigating
  from settings to a web page; search templates (`%s` encoded); session
  file round trip; clear history empties entries and `:visited`;
  rendered settings HTML contains no `<script`, every user string
  escaped; `pages_render` renders `about:settings` through the real
  pipeline. Manual: change theme/JS/zoom on the page → applies live
  (`PrintWindow`), file written, restart keeps it.
* **Non-goals:** sync, profiles, per-site permissions, downloads,
  password settings.

#### P4-Shell — `app.rs`, `tabs.rs`, `discard.rs`, `session.rs`, `caret.rs`, `popup.rs`, `bubble.rs`, `keys.rs`, `dialog.rs`, `clipboard.rs`, `lib.rs`, shell `Cargo.toml`, `build.rs`, `examples/`

* **Responsibilities:** (a) page zoom: `set_page_zoom` drives the page
  viewport (`device / (scale × zoom)`), document↔window coordinates (input,
  caret, IME area, popup/bubble anchors, page notice), page raster scale;
  chrome unaffected. (b) Redraw cost: a `FrameReady`/caret/scroll that
  changes only the page must not rebuild or re-raster the chrome; present
  with damage (`present_with_damage`) when the buffer age allows; measure
  typing end to end (key event → presented frame, temporary in-shell
  trace or `probe`-style harness). (c) Allocator residue (§10.1 "Tab close
  residue"): find what holds the 15–22 MB (e.g. per-thread heaps, QuickJS
  arenas, `Vec` capacity kept in shared caches) and try the Windows
  segment heap with an embedded manifest (`build.rs` + MinGW `windres`,
  already part of the toolchain); keep it only if the 10-tab scenario or
  close-tab residue improves ≥ 3 MB. (d) Keep `examples/probe.rs` working
  for the other packages.
* **Acceptance:** unit tests for zoom coordinate mapping (2× zoom click at
  window (100, 200) → document point; caret device rect), chrome-redraw
  skipping decision; typing end-to-end p90 ≤ 25 ms on Wikipedia JS on;
  idle CPU stays ≤ 20 ms / 20 s; residue numbers before/after in §6.
* **Non-goals:** per-site zoom memory, Ctrl+wheel zoom (allowed if
  trivial), GPU presentation.

#### P4-Style — `crates/css/`

* **Responsibilities:** cut style time on script-heavy pages (§10.1:
  restyles of 100–300 ms each on Wikipedia JS on, 21–23 restyles on the
  search click, 3 full recomputes after load). Instrument `cascade::run`,
  find which invalidations fall back to (near-)whole-document restyles;
  implement `restyle_sheets` (diff the rule index: added/removed sheets →
  only selectors of those sheets mark elements).
* **Acceptance:** existing restyle-≡-recompute property test extended to
  sheet insertion/removal (`restyle_sheets` ≡ `compute_styles`); probe
  numbers: style time in the first 9 s on Wikipedia JS on ≤ 0.6 s, per-key
  restyle p90 ≤ 6 ms, search click ≤ 250 ms (together with P4-ScriptPage
  calling `restyle_sheets`); 5,000×2,000 benchmark not slower.
* **Non-goals:** new CSS features, parallel styling.

#### P4-LayoutPaint — `crates/layout/`, `crates/paint/`

* **Responsibilities:** (a) rasterize straight into the target buffer
  (`bytemuck` to view the `u32` window buffer as bytes for a tiny-skia
  `PixmapMut`, swizzle RGBA → `0x00RRGGBB` over the drawn rows only) and
  drop the window-sized scratch pixmap (−7.4 MB at 1080p); overlays (chrome,
  bubbles) still draw correctly. (b) `DisplayListBuilder::patch` for
  subtrees relaid out by `relayout_subtrees`/`relayout_controls`. (c) Find
  why `relayout_subtrees` misses (3–6 per phase in §10.1) and the 46–50 ms
  full-layout key; widen layout boundaries where provably safe.
* **Acceptance:** raster tests compare against the current scratch path
  pixel-exactly on the existing fixtures; `patch` property test (random
  subtree edits: patched list == fresh `build`); probe: blank tab ≤ 12 MB
  real, typing display p90 ≤ 2 ms, ≤ 1 full layout per 25 keys; 1080p text
  frame not slower than +10 %.
* **Non-goals:** GPU, tiling, retained page bitmaps.

#### P4-ScriptPage — `crates/script/`, `crates/page/`

* **Responsibilities:** adopt the §10.6 contracts: `prefs.javascript` per
  navigation (no context and scripting flag off when false), no JS context
  for `about:settings|bookmarks|newtab`, `prefs.throttle_background`,
  `Request::top_level` on every document-initiated request (page
  subresources, CSS images, fonts, navigations' subresources),
  `ReportMemory` → `Memory(TabMemory)` from the owning structures (+
  `heap_bytes`), call `restyle_sheets` where sheet changes now force
  `compute_styles`, call `patch` after successful incremental relayouts;
  script exposes `navigator.doNotTrack`/`globalPrivacyControl` from prefs.
  RAM: typing on Wikipedia JS on grows private bytes +10.7–12.6 MB per 25
  chars — find and cut (retained fetch/XHR bodies, decoded thumbnails of
  removed suggestions, GC thresholds after bursts).
* **Acceptance:** engine tests with fakes: JS off via prefs → `<noscript>`
  renders and no context; toggling prefs affects only the next navigation;
  `ReportMemory` answered once with non-zero `dom`; subresource requests
  carry `top_level`; sheet insertion calls `restyle_sheets` (recording
  fake style); `patch` used when it returns `true`. Probe: Wikipedia JS on
  settled in-process ≤ +50 MB (from +56–58), typing 25 chars ≤ +4 MB.
* **Non-goals:** JIT, new web APIs beyond the two navigator properties.

#### P4-NetText — `crates/net/`, `crates/text/`, `crates/html/`

* **Responsibilities:** third-party cookie blocking with
  `Request::top_level` (registrable domain without a PSL crate: last two
  labels, three when the second-level label is in a small built-in list
  of common multi-part suffixes — document the approximation); refuse
  redirects to non-`http(s)` schemes (§10.5); `document_cookies` unchanged
  (top-level only). Text: move the font scan off the UI thread's critical
  path (`CosmicTextSystem::new` ≤ 3 ms; first shape still correct; no
  duplicated font database); measure the shape-cache hit rate on Wikipedia
  + typing and lower `SHAPE_CACHE_BUDGET` if the hit rate holds (≤ 1 MiB),
  else document why. html: no planned work (owned for fixes only).
* **Acceptance:** net tests with the in-test server: third-party request
  with blocking on neither sends nor stores cookies, first-party does;
  `DNT`/`Sec-GPC` present iff prefs say so; redirect to `about:settings`/
  `file:` fails; `clear_cookies`/`clear_cache`. Text tests: shaping results
  unchanged; init timing probe.
* **Non-goals:** HTTP/2, disk cache, PSL data.

#### P4-Integration — `crates/shell/MEMORY.md` (+ coordinated fixes)

* **Responsibilities:** after all packages land: end-to-end check of
  every feature (frameless window, all themes, every setting live, bridge
  security, typing, discard settings) with `PrintWindow` captures of
  lumen's window and messages posted to its HWND only; re-measure §1.5 and
  §10.7 into a new `MEMORY.md` section; propose `strip = "symbols"` for
  `[profile.release]` to Main (saves ≈ 4.9 MB on disk, 0 RAM); remove any
  leftover `#[expect(dead_code)]` and no-op hooks; §6 phase-4 rows.
* **Acceptance:** every §10.7 row measured; failures reported with
  numbers and the owning package.
