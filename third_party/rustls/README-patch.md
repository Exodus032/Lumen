# Lumen's rustls patch (0.23.46)

This is upstream `rustls` 0.23.46 with a **ClientHello patch** applied via
`[patch.crates-io] rustls = { path = "third_party/rustls" }` in the workspace
manifest. It affects every rustls client in Lumen: the HTTP/3 (QUIC) transport
in `crates/net/src/quic.rs` and the TCP transport in `crates/net/src/tcp.rs`
(HTTP/2, and HTTP/1.1 through `ureq`). ALPN is unchanged by the patch (`h3`
for QUIC; `h2, http/1.1` for TCP, set by `tcp.rs`), so the patch never claims
a protocol Lumen cannot use.

## Why

Bot managers (Google's Search anti-abuse gate, Akamai, DataDome, Cloudflare)
compare the TLS fingerprint with the User-Agent. Stock rustls (no GREASE, its
own suites/extensions) next to a Chrome UA is an obvious mismatch, so the
hosts that get Chrome's UA (`lumen_common::net::is_chrome_ua_host`, handed to
`rustls::client::set_chrome_hello_hosts`) get a ClientHello that a JA4 /
peetprint comparison cannot tell from Chrome's. Every other host keeps
rustls' own hello (a Chrome fingerprint next to Lumen's UA is flagged too).

## The Chrome hello (`src/client/hs.rs`, `src/msgs/handshake.rs`)

Measured against Chrome 158 (headless, fresh profile) on
`https://tls.peet.ws/api/all`: JA4 `t13d1517h2_8daaf6152771_cb7bf5808d99`,
peetprint hash `fc97c1cdfb1409c9a9326c1b726d1dee`; Lumen's TCP hello to a
Chrome-UA host gives the same values (it was `t13d1013h2_61a7ad8aa9b6_…`,
peetprint `b9644ba9…`). `crates/net/src/tcp.rs`
`chrome_hello_has_chromes_fingerprint` recomputes the JA4.

* **GREASE (RFC 8701)**, one independent value per slot from a per-connection
  64-bit seed (`ClientHelloDetails::chrome_seed`, `GREASE_*` slots), repeated
  by a HelloRetryRequest's second hello: cipher suite, `supported_groups`
  (and the matching one-byte `key_share` entry), `supported_versions`,
  `signature_algorithms`, and two extensions (the first empty, the last with
  one zero byte, never the same type).
* **Extension order permuted per connection** like BoringSSL's
  `SSL_set_permute_extensions` (Chrome since 110): GREASE first and last,
  `pre_shared_key` after the trailing GREASE, everything else shuffled
  (`chrome_permute`, splitmix64 over the seed).
* **Extensions**: Chrome's set of 17 — SNI, `extended_master_secret`,
  `renegotiation_info` (empty), `supported_groups`, `ec_point_formats`,
  `session_ticket` (empty), ALPN, `status_request`, `signature_algorithms`,
  SCT (empty), `key_share`, `psk_key_exchange_modes`, `supported_versions`,
  `compress_certificate` (brotli), `application_settings` (ALPS, codepoint
  17613), `encrypted_client_hello` (GREASE), `trust_anchors` (51764, Chrome's
  28 trust anchor IDs copied from a captured hello). ALPS and trust anchors
  only over TCP. Raw extensions rustls has no field for
  (`chrome_raw_extensions`) are recorded in `sent_extensions`, so a server
  echoing them (SCT in a TLS 1.2 ServerHello, `trust_anchors` in
  EncryptedExtensions) is not "unsolicited".
* **Cipher suites**: GREASE, the three TLS 1.3 suites, then Chrome's twelve
  TLS 1.2 suites (QUIC: TLS 1.3 only), no `TLS_EMPTY_RENEGOTIATION_INFO_SCSV`
  (Chrome sends the extension instead). rustls implements the ECDHE AEAD
  suites but not `c013`/`c014` (ECDHE CBC) or `009c`/`009d`/`002f`/`0035`
  (static RSA); they are **offered without support**. Decision and evidence:
  a server that supports TLS 1.3 or an ECDHE AEAD suite picks those (server
  preference lists rank AEAD first); a probe of 237 hosts (the site corpora
  plus 130 popular sites) with this hello negotiated TLS 1.3 on 228 and an
  ECDHE-GCM suite on the other 7 TLS 1.2 servers, none chose CBC/RSA (2
  failures unrelated: gnu.org unreachable here, staggeringbeauty.com's
  certificate is `CaUsedAsEndEntity`). Only servers that support nothing but
  CBC/RSA (`cbc.badssl.com`, `static-rsa.badssl.com`) select one; rustls then
  fails with `SelectedUnofferedCipherSuite` — they failed before as well
  (no common suite), so no site that worked stops working.
* **Groups**: GREASE, X25519MLKEM768 (0x11ec, the ML-KEM-768 hybrid in
  `src/crypto/mlkem/`, offered with a plain X25519 share alongside), X25519,
  P-256, P-384.
* **Signature algorithms**: GREASE, ML-DSA-44/65/87 (0x0904–0x0906, offered
  without support like Chrome's: no WebPKI server holds an ML-DSA
  certificate; selecting one fails verification), then Chrome's eight
  classical schemes.
* **key_share**: the GREASE entry (same value as the `supported_groups`
  GREASE) first, X25519MLKEM768, X25519. A HelloRetryRequest's answer
  carries only the requested share: an extra GREASE share there is what
  OpenSSL servers rejected with `IllegalParameter` (caniuse.com; this was
  why the GREASE share had been removed before).
* **ECH GREASE (0xfe0d)** shaped like BoringSSL's on TCP and QUIC
  (`chrome_grease_ech`): random config id, HKDF-SHA256/AES-128-GCM, a fresh
  X25519 key as `enc`, a random 144/176/208/240-byte payload. TLS 1.2 stays
  offered (upstream's `EchMode::Grease` path is TLS 1.3-only and is still
  what non-Chrome QUIC hellos use; its stub HPKE is in
  `src/crypto/ring/hpke.rs`).
* **ALPS (`application_settings`, 17613)** for `h2` over TCP, implemented:
  when the server's EncryptedExtensions accept it (Google does), the client
  flight starts with its own EncryptedExtensions message carrying Chrome's
  HTTP/2 SETTINGS frame (`CHROME_ALPS_H2_SETTINGS` in `src/client/tls13.rs`,
  `ClientConnectionData::alps_negotiated`), before Certificate/Finished as
  BoringSSL sends it. Not sent over QUIC (no verified h3 payload).
* **Certificate compression (RFC 8879)**: rustls' own
  `CompressedCertificate` handling; the brotli decompressor lives in
  `crates/net/src/tcp.rs` (`BrotliCertificates`, through the
  `brotli-decompressor` the workspace already links) and is installed in
  both Lumen client configs.
* **SCT**: the TLS 1.3 `Certificate` parser ignores certificate-entry
  extensions it does not know (servers answer SCT and trust anchors there;
  upstream rustls aborted with `UnknownCertificateExtension`).
* A real (not GREASE) ECH inner hello copies `chrome` from the outer one
  (`src/client/ech.rs`); Lumen uses no real ECH.
* Padding to Chrome's size is not needed: with the ML-KEM share the hello is
  well over 512 bytes, so Chrome sends no padding extension either.
* The non-Chrome hello keeps the declaration order of rustls' extensions
  (upstream randomises it; the patch never restored that, and its
  `low_quality_integer_hash` is gone). It also differs from upstream's by the
  X25519MLKEM768 group: `src/crypto/ring/mod.rs` puts it first in
  `ALL_KX_GROUPS`, the default of the ring provider, for every host.

The QUIC transport settings live in `crates/net/src/h3.rs` (Chrome's
SETTINGS shape, dynamic QPACK) and `crates/net/src/quic.rs` (Chrome's
transport parameters including Google's private ones).

## Pruned manifest

The vendored `Cargo.toml` is hand-written to only reference crates available
in the offline registry: the optional providers/compression backends
(`aws-lc-rs`, `brotli`, `brotli-decompressor`, `zlib-rs`, `hashbrown`) and
their features are removed. Only `ring`, `std`, `tls12`, `logging` and the
empty `custom-provider` and `hashbrown` can be enabled (the last would not
build: its crate is missing). `read_buf`, `brotli` and `zlib` are NOT declared
(unexpected-cfg warnings for those names are expected and harmless). The
crate's own unit tests do not build here (upstream's `testdata/`/`test-ca/`
files and dev-dependencies are not vendored); the patch is tested from
`lumen-net`.

## Maintenance

On a rustls upgrade, re-copy the new crate here, prune the manifest the same
way, re-apply the hunks (`ClientExtensions::{chrome_raw_extensions,
encode_chrome}`, the `chrome`/`chrome_seed`/`chrome_tcp` fields, `CHROME_ALPS`,
`CHROME_TRUST_ANCHORS`, `grease_value`/`GREASE_*`, `chrome_permute`,
`write_raw_extension`, `write_grease_extension`, the `Codec::encode` branch,
`SupportedProtocolVersions.grease`; in `hs.rs` the `CHROME_*` lists,
`chrome_grease_ech` and the blocks in `emit_client_hello_for_retry`; in
`tls13.rs` the ALPS detection and `emit_client_alps_tls13`; `random_u64`,
`ClientHelloDetails::chrome_seed`, `ClientConnectionData::alps_negotiated`),
format with `rustfmt --edition 2021 --config chain_width=40,style_edition=2024`
(upstream's style), and run `cargo test -p lumen-net`.

## Verification

* `cargo test -p lumen-net`: `tcp::tests::{chrome_hello_has_chromes_fingerprint,
  hello_retry_request_answer_has_one_key_share,
  resumed_chrome_hello_ends_with_pre_shared_key,
  handshake_with_a_compressed_certificate,
  brotli_certificates_decompress_to_the_declared_length}`,
  `tests/client_hello.rs` (Chrome hello only for Chrome-UA hosts), the
  HTTP/1.1, HTTP/2 loopback and WebSocket suites.
* `https://tls.peet.ws/api/all` from Lumen (`LUMEN_CHROME_UA_HOSTS=tls.peet.ws`):
  JA4, peetprint and the Akamai HTTP/2 hash equal Chrome's.
* Live handshakes: ALPS negotiated and the connection used with
  www.google.com and www.youtube.com; 18 of the 131 popular hosts sent a
  compressed certificate.
