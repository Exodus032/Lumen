# usvg 0.50.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its program, docs and tests. All changes are marked `Lumen patch`.

- `src/parser/svgtree/parse.rs`: the search for circular references also adds
  up how deep references lead and how many elements they draw. A few thousand
  masks, clip paths or patterns in a row overflowed the stack, which ended the
  process; thirty patterns that each use the next one twice never came to an
  end. What goes beyond the limits is ignored like a circular reference.
- `src/parser/filter.rs`: at most 24 octaves of noise (later ones change
  nothing) and 1024 elements in a convolution matrix.
