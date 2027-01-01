# tiny-skia 0.12.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its examples and tests. All changes are marked `Lumen patch`. Paths
with far away points wrote beside the row; everything else draws as before.

- `src/scan/path.rs`: where an edge crosses a row is kept between the edges of
  the clip (it was a negative number read as a huge one) and right of the edge
  before it; rows above or below everything do not wrap around, and nothing is
  drawn when no row is left.
- `src/pixmap.rs`, `src/mask.rs`: `new` is `None` without memory (it ended the
  process).
- `src/scan/path_aa.rs`: spans are cut to the row at both ends. (The left one
  was made longer by what was cut off.) A panic while a row is open no longer
  causes a second one, which ended the process.
- `src/pipeline/blitter.rs`, `src/shaders/pattern.rs`: a pixmap drawn over
  another one without a mask and moved by whole pixels goes there directly
  instead of through the pipeline of floats (a few percent of its time).
- `src/pipeline/whole_gradient.rs`: linear and radial gradients with up to
  eight parts compute their colors in one loop that compilers vectorize
  (`lumen-wide`) instead of in up to six stages.
- `Shader::with_premultiplied_stops`: gradients mix premultiplied colors.
- `source_over_rgba` (`src/pipeline/lowp.rs`): the same sums, a pixel at a time.
- `PixmapMut::apply_mask`, `Mask::from_pixmap`: loops over whole rows; every clipped
  group of a vector image goes through them.
