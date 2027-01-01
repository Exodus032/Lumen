# taffy 0.16.0, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`).
All changes are in `src/compute/flexbox.rs`, `src/compute/mod.rs`,
`src/compute/block.rs`, `src/compute/float.rs` and
`src/compute/grid/track_sizing.rs`, marked `Lumen patch`.

- `determine_container_main_size`: the definite available space handed to
  it is the content-box space, while the line lengths it compares against
  are outer sizes. A multi-line (wrapping) container with an automatic main
  size now fills the available space plus its own padding and border
  (before, a wrapping row with `max-width` and padding came out one padding
  width too narrow: npmjs.com's package header). The `flexbox_balance`
  branch adds the inset the same way.
- Column containers measure an item whose cross size (width) is auto and
  not stretched at its fit-content width first, and pass that width as a
  known size when measuring the item's height: for its flex base size and
  automatic minimum size (`determine_flex_base_size`) and for the
  container's own intrinsic size (`determine_container_main_size`). The
  item's contents then resolve percentage widths as they will in the final
  layout (npmjs.com's wrapping header put its 2/3 and 1/3 columns on
  separate lines while being measured and came out ~600 px too tall).
- `compute_in_flow_root_layout`: the root box is block-level whatever its
  inner display, so a flex or grid root with an automatic width fills the
  initial containing block like a block root (a column flex `<html>` was as
  wide as its widest unbreakable line, and so was its stretched `<body>`:
  learn.microsoft.com was 2832 px wide).
- `src/compute/block.rs` (float layout): forced clearance (a relevant
  float adjoining the margin strut the item's top margin would collapse
  into) is decided before the item's own layout merges its top-adjoining
  floats into that strut. A `clear: both` block whose first child is a
  float was cleared to the floats above it even when an earlier sibling
  had already moved past them, so it overlapped that sibling (python.org's
  slideshow covered its main navigation).
- `src/compute/float.rs` `find_content_slot`: asked for a slot after the
  last float segment, it returned the requested `min_y` instead of the
  bottom of that segment, so a line too wide for the space beside the
  lowest float stayed beside it at full width, overlapping the float
  (Netflix's OneTrust banner buttons covered its text).
- `src/compute/grid/track_sizing.rs`: a grid sized under a min-content
  constraint takes an item with its own `min-width` at that minimum
  instead of its min-content width, as browsers do (Bootstrap's docs: the
  code blocks in `.bd-content { min-width: 1px }` made the page 1660 px
  wide and squeezed the sidebar away).
- `Style::item_fills_available`, `src/compute/flexbox.rs`: a replaced
  element with a natural ratio but no natural size (an `<svg>` with just a
  `viewBox`) has zero min- and max-content widths, and as a row flex item
  its flex base size is the container's main size, as in Chrome
  (archive.org's 12 px sort arrow was 300 px wide).
- `Size::apply_aspect_ratio_within` (`src/geometry.rs`, used by every
  layout mode for the preferred size): the definite axis transfers through
  `aspect-ratio` after its own minimum and maximum limited it. A flex item
  with `width: 100%; max-width: 576px; aspect-ratio: 1` was as tall as its
  container is wide (deno.com). Absolutely positioned boxes and grid items
  under measurement transfer a minimum or maximum only into an automatic
  axis, like the others (`transfer_limit`).
- `src/compute/block.rs`: sizing passes (`RunMode::ComputeSize`) no longer
  skip a box of known size whose margins may collapse with what is around
  it. A flex item with a `height: 0` child came out too tall by that child's
  margins (aljazeera.com's placeholder cards).
- `src/compute/flexbox.rs`: an item's automatic cross size follows its used
  main size through `aspect-ratio`, not its preferred main size, which also
  no longer floors its automatic minimum (aljazeera.com's card images).
  Measured widths of column items respect the item's `min-width` and
  `max-width`. The automatic minimum of a replaced item is its natural size
  even with a percentage `max-width` (`img { max-width: 100% }` does not
  shrink in a row).
- `src/compute/block.rs`: a block container reports its last baseline too
  (inline-blocks sit on it), and block-level replaced children have none.
  Clipped flex and grid children keep theirs (nps.gov's buttons).
- `src/compute/{block,flexbox}.rs`, `src/compute/grid/types/grid_item.rs`:
  the zero a percentage `max-width` counts as in the min-content contribution
  of a replaced element also caps a definite width, and holds for flex and
  grid items (shopify.com's `<img width>` in a shrinking `<picture>`).
- `src/compute/flexbox.rs`: a maximum cross size limits the main size through
  `aspect-ratio` beside a maximum main size too (trello.com's logos).
- `src/compute/block.rs` (`generate_item_list`): the list of children has its
  size from the start (long lists of large items were copied again and again
  while they grew).
- Sizes from contents: `block.rs` resolves the percentages of a container's
  items again once its width is found from them; `flexbox.rs` measures growing
  and clipped items of a row by their contents (`content_based_main_size`),
  takes no percentages of a height the row got from its contents, no
  `max-height` for the height of a stretched item, and does not shrink an item
  below what `aspect-ratio` makes of its cross size.
- `Style::item_static_align`: where `text-align` starts the empty line an
  absolutely positioned inline-level box is alone on.
- `src/compute/grid/track_sizing.rs`: `fit-content()` tracks as in Chromium.
  A limit of zero is a growth limit too (it stayed infinite), an item's
  min-content size does not raise it, and space beyond the limits for minimum
  contributions is shared with the other intrinsic tracks (lichess.org's
  lobby).
- `src/compute/grid/mod.rs`: percentage heights resolve against the height of
  a grid with a single `auto` row while its columns are sized, as after the
  re-run, which a request for the size alone does not get to (the logo in
  bbc.com's news heading made its box 0 px wide).
- `Style::ratio_of_content`, `src/compute/flexbox.rs` (`ratio_inset`): sizes
  transfer through the ratio of a flex item in the box the ratio is about: the
  content box with `box-sizing: content-box` and for the natural ratio of a
  replaced element (a padded logo with `max-height` was too small, Shaka
  Player's demo).
- `Style::automatic_minimum`, `src/compute/flexbox.rs`: a form control with a
  percentage width shrinks in a row like in Chromium (Nike's search field with
  `width: 100%` covered the icon behind it).
- `src/compute/grid/track_sizing.rs`: an infinite growth limit becomes the base
  size also when an item over several tracks needs no more than they have
  (IKEA's gallery).
