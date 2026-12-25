# kurbo 0.13.1, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its benches and examples. The change is marked `Lumen patch`.

- `src/arc.rs`: an arc becomes at most 1000 curves. The number grows with the
  radii, which an SVG path can make infinite: the conversion then never ended
  and took all memory. Arcs up to a radius of about 10^16 are as before.
