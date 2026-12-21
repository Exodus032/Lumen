//! FIPS 203 / reference-implementation known-answer test for the ML-KEM-768
//! implementation vendored into rustls (Lumen patch).

use rustls::crypto::mlkem::{decapsulate, encapsulate, hash256, keypair, xof128};

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn keccak_known_answers() {
    assert_eq!(
        to_hex(&hash256(b"")),
        "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
    );
    assert_eq!(to_hex(&xof128(b"", 16)), "7f9c2ba4e88f827d616045507605853e");
}

#[test]
fn mlkem768_reference_kat() {
    // pq-crystals ref/test/test_vectors.c, first iteration: the deterministic
    // randombytes() stream is SHAKE128("").
    let stream = xof128(b"", 96);
    let mut coins_kp = [0u8; 64];
    coins_kp.copy_from_slice(&stream[..64]);
    let mut coins_enc = [0u8; 32];
    coins_enc.copy_from_slice(&stream[64..96]);
    let (pk, sk) = keypair(&coins_kp);
    assert_eq!(
        to_hex(&hash256(&pk)),
        "28b87469d4ee8906ec34dba76c68d8a8228df33ccf3a80bf156b2953a531269f"
    );
    assert_eq!(
        to_hex(&hash256(&sk)),
        "7e8ed316f383c10e549290ce7baf4db5b077e24cf4145f4082252afe40bf155d"
    );
    let (ct, ss) = encapsulate(&pk, &coins_enc);
    assert_eq!(
        to_hex(&hash256(&ct)),
        "baa1fe3815aa2355daf4d4e80d70166eff20ae66882398df6ec38f9dc3b721c7"
    );
    assert_eq!(
        to_hex(&ss),
        "fe627621fe296186fce32243dd554bdda38971b47f18461f21323782dfe5ff89"
    );
    assert_eq!(decapsulate(&ct, &sk), ss);
}

#[test]
fn mlkem768_round_trip_and_rejection() {
    let (pk, sk) = keypair(&[7u8; 64]);
    let (ct, ss) = encapsulate(&pk, &[9u8; 32]);
    assert_eq!(decapsulate(&ct, &sk), ss);
    let mut bad = ct;
    bad[0] ^= 1;
    let rej = decapsulate(&bad, &sk);
    assert_ne!(rej, ss);
    assert_eq!(rej, decapsulate(&bad, &sk));
}
