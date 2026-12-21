//! The Chrome-shaped TLS ClientHello goes only to hosts that also get
//! Chrome's User-Agent: a Chrome fingerprint next to Lumen's UA is what bot
//! managers (Akamai on microsoft.com) block, so every other host keeps
//! rustls' own hello.

use std::sync::Arc;

/// The first TLS record a fresh connection to `host` writes.
fn client_hello(host: &'static str) -> Vec<u8> {
    rustls::client::set_chrome_hello_hosts(lumen_common::net::is_chrome_ua_host);
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), host.try_into().unwrap()).unwrap();
    let mut out = Vec::new();
    conn.write_tls(&mut out).unwrap();
    out
}

/// Cipher suites of a ClientHello record (TLS record header, handshake
/// header, version, random, session id, then the suite list).
fn cipher_suites(record: &[u8]) -> Vec<u16> {
    let body = &record[5 + 4..];
    let sid_len = usize::from(body[2 + 32]);
    let at = 2 + 32 + 1 + sid_len;
    let len = usize::from(u16::from_be_bytes([body[at], body[at + 1]]));
    body[at + 2..at + 2 + len]
        .chunks(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect()
}

fn is_grease(v: u16) -> bool {
    v & 0x0f0f == 0x0a0a && v >> 8 == v & 0xff
}

#[test]
fn chrome_hello_only_for_chrome_ua_hosts() {
    let google = cipher_suites(&client_hello("www.google.com"));
    assert!(
        is_grease(google[0]),
        "Google gets Chrome's GREASE suite first: {google:04x?}"
    );
    let other = cipher_suites(&client_hello("www.w3.org"));
    assert!(
        !other.iter().copied().any(is_grease),
        "other hosts keep rustls' hello: {other:04x?}"
    );
}
