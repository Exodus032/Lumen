# html5ever 0.40.1, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its benches, examples, tests and test data. All changes are marked
`Lumen patch`. They change no result, only the time hostile pages take.

- `src/tokenizer/mod.rs` `finish_attribute`: the check for a duplicate
  attribute scanned every earlier attribute of the tag. Tags with many
  attributes look the name up in a set, as Blink does.
- `src/tokenizer/interface.rs` `equiv_modulo_attr_order`: compares tags with
  different attribute counts, or at most one attribute, without copying and
  sorting (it runs over the whole list of active formatting elements).
- `src/tree_builder/types.rs` `OpenElements`: the stack of open elements
  remembers whether a `p` is in button scope. Every start tag of a block asks
  that, and walked the whole stack of a page of unclosed `<div>`s.
