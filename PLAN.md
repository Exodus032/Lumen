# Lumen — a low-RAM browser in Rust

Lumen is "Firefox rebuilt in Rust" in spirit, shaped like Chromium on the outside
(tabs on top, minimal chrome, one omnibox), with one overriding goal:
**use far less RAM than Chrome or Firefox**. Every design decision below is
judged against that goal first, then simplicity.

Contract crate: **`crates/common` (package `lumen-common`)**. It is frozen;
phase 2 revised it once, up front (§8.3).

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
   document, hard heap limit 64 MiB per tab, GC on hide, the whole runtime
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
| Text | `cosmic-text` (std, swash; no fontconfig) | 0.19.0 | System font discovery (fontdb, mmap), shaping (harfrust), fallback, swash rasterization in one maintained crate. |
| Line breaking | `unicode-linebreak` | 0.1.5 | UAX #14 break opportunities (already a cosmic-text dependency). |
| Layout | `taffy` | 0.16.0 | Block (incl. floats, margin collapsing), flexbox and grid; inline layout is ours via measure functions. |
| 2D raster | `tiny-skia` | 0.12.0 | Pure-Rust CPU Skia subset: AA paths, clips, image blits. No GPU. |
| PNG / JPEG / GIF / WebP | `png` 0.18.1, `zune-jpeg` 0.5.15, `gif` 0.14.2, `image-webp` 0.2.4 | — | Individual decoders instead of the heavy `image` umbrella crate. |
| Windowing | `winit` | 0.30.13 | Standard cross-platform windowing (latest stable; 0.31 is beta). |
| Presentation | `softbuffer` | 0.4.8 | Blits a CPU `u32` buffer to the window; no GPU context. |
| Channels | `std::sync::mpsc` | std | Enough for shell⇄engine; no crossbeam. |
| Errors | `lumen_common::Error` | — | One hand-written enum; no thiserror/anyhow. |
| JavaScript (phase 2) | `rquickjs` (QuickJS-NG 0.18; features `std`, `classes`, `properties`, `loader`, `macro`; no default features) | 0.15.0 | ~3× less RAM and 4–8× faster than boa on measured workloads; builds here with the MinGW gcc; see §2.1. |
| Bidi (phase 2) | `unicode-bidi` | 0.3.18 | UAX #9 levels and reordering for layout; already in the lock file via cosmic-text. |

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
per-tab limits, and our own crates stay `forbid(unsafe_code)`.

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
| `layout` | `LayoutTree`, `Fragment`, `FragmentKind`, `TextFragment`, `PositionedGlyph`, `ImageMap`, `LayoutInput`, trait `LayoutEngine`, `LayoutTree::hit_test` |
| `display` | `DisplayList`, `DisplayItem`, `CornerRadii`, `FrameBufferMut`, `RasterParams`, traits `DisplayListBuilder`, `Rasterizer` |
| `script` | (phase 2) traits `ScriptService`, `ScriptContext`, `ScriptHost`; `DomEvent`, `EventDetail`, `EventTarget`, `ViewportInfo` |
| `msg` | `TabId`, `EngineCommand`, `EngineEvent`, `InputEvent`, `KeyEvent`, `Frame`, `Disposition`, `LoadKind`, dialogs, console, traits `EventSink`, `TabSpawner` |
| `fakes` | `FixedWidthText`, `MapFetcher`, `ChannelSink`, `SolidImageDecoder`, `NoVisitedLinks`, `DocBuilder`, `simple_styles` — for tests |

Each package exposes exactly one public entry type with a `new()` constructor
(already stubbed; the names are frozen because `crates/shell/src/main.rs` uses them):
`NetFetcher`, `Html5everParser`, `CssEngine`, `CosmicTextSystem`, `TaffyLayout`,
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
   `lib.rs`); the shell may need it only if winit/softbuffer require it (they
   don't for normal use).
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
| WP4 Text | done — `CosmicTextSystem` (shared fontdb/harfrust/swash state, per-char fallback, UAX #14 breaks, glyph ≤4 MiB / shape ≤2 MiB LRUs); tests + clippy clean; init + first shape ≈0.13 MB private |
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
| P2-Script | not started |
| P2-Page | not started |
| P2-HtmlNet | not started |
| P2-Style | not started |
| P2-Layout | not started |
| P2-TextPaint | not started |
| P2-Shell | not started |

Phase 2 integration order (P2-Shell drives it): P2-HtmlNet + P2-Script +
P2-Page → JS runs with fakes elsewhere; then P2-Shell flips
`EngineServices.script` to `Some(ScriptEngine)` and adds the UI plumbing;
P2-Style / P2-Layout / P2-TextPaint land independently at any time; last,
RAM measurement with JS (§8.1) and tuning.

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

#### P2-Page

#### P2-HtmlNet

#### P2-Style

#### P2-Layout

#### P2-TextPaint

#### P2-Shell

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
| JS heap per tab | hard limit 64 MiB (`out of memory` inside JS), GC threshold 2 MiB, stack 1 MiB | `Runtime::set_memory_limit` / `set_gc_threshold` / `set_max_stack_size` |
| Scripted article (Wikipedia) | total stays ≤ 80 MB (≈ +15 MB of JS allowed) | measured by P2-Shell |
| 10 tabs, 3 live | total stays ≤ 150 MB (≈ +25 MB of JS for the 3 live tabs) | discard drops the whole runtime |
| `localStorage` | ≤ 5 MiB per origin, ≤ 16 MiB per process (LRU origin eviction) | in memory, process lifetime |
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
response. Mixed content (`http:` from `https:`) is blocked. Synchronous
XHR blocks the tab thread (allowed, discouraged). `document.cookie` uses
`Fetcher::document_cookies`/`set_document_cookie`.

**Storage.** `localStorage` per origin lives in the `ScriptEngine` (shared
by all tabs, process lifetime; disk persistence is a non-goal for phase 2 —
no profile format yet, and it keeps RAM bounded by the quotas in §8.1).
`sessionStorage` lives in the context. Cross-tab `storage` events: non-goal.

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
  `Context` per `create_context`, configured with memory limit 64 MiB, GC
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
