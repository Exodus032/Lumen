# resvg 0.50.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its program, examples and tests. The change is marked `Lumen patch`.

- `src/filter/morphology.rs`: `feMorphology` takes the same time for every
  radius. It read the whole box for each pixel: minutes for a large radius.
