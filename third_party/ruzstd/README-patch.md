# ruzstd 0.7.3, patched for Lumen

Vendored from crates.io (`[patch.crates-io]` in the workspace `Cargo.toml`)
without its benches, binaries, tests and test fixtures. All changes are marked
`Lumen patch`. They bound the memory a frame can make the decoder use; valid
HTTP responses decode as before.

- `src/frame_decoder.rs`: windows above 8 MiB (RFC 9659, the limit for the
  `zstd` content coding, also Chrome's) are refused, for the first frame of a
  decoder too: only `reset()` checked a limit, `FrameDecoderState::new()` did
  not.
- `src/decoding/sequence_execution.rs`, `src/decoding/block_decoder.rs`: a
  block that decodes to more than 128 KiB (RFC 8878 §3.1.1.2.4) is an error
  before it is written out; one could expand to gigabytes.
- `src/decoding/block_decoder.rs`: a literals section that decodes to another
  size than its header says is an error, not a panic.
