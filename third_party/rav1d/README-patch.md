# rav1d 1.1.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its tools, documentation and the ARM assembly. Licence: `COPYING`
(BSD-2-Clause). Changes are marked `Lumen patch`:

- `Cargo.toml`, `build.rs`: the assembly is used when `nasm` 2.14 or newer is
  there. Without it the build goes on with a warning and the Rust code, which
  is several times slower.
- `src/lib.rs`: the `dav1d_*` entry points are `extern "C-unwind"`: a panic
  unwinds into the caller (`crates/av1` catches it) instead of ending the
  process.
- `src/decode.rs`, `src/obu.rs`: two panics on damaged streams that upstream
  fixed after 1.1.0 (`frame_hdr` missing after an error, the size of ITU-T T.35
  metadata).
- `include/dav1d/picture.rs`, `src/picture.rs`: 96 bytes leaked with every
  frame: the (empty) ITU-T T.35 list of pictures that own nothing.
