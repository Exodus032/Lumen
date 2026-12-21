//! End-to-end check of the X25519MLKEM768 group against an independent
//! server-side computation (ML-KEM encapsulate + X25519 agreement).

use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey};
use ring::rand::SystemRandom;
use rustls::crypto::mlkem::{CIPHERTEXT_BYTES, encapsulate};
use rustls::crypto::ring::kx_group::X25519MLKEM768;

#[test]
fn hybrid_share_and_secret() {
    let client = X25519MLKEM768.start().expect("start");
    let share = client.pub_key();
    assert_eq!(share.len(), 1184 + 32);
    let (_, x_pub) = client.hybrid_component().expect("hybrid component");
    assert_eq!(x_pub.len(), 32);
    let mut x_pub_arr = [0u8; 32];
    x_pub_arr.copy_from_slice(x_pub);

    let mut ek = [0u8; 1184];
    ek.copy_from_slice(&share[..1184]);
    let (ct, mlkem_ss) = encapsulate(&ek, &[42u8; 32]);

    let rng = SystemRandom::new();
    let server = EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
    let server_pub = server.compute_public_key().unwrap();

    let mut server_share = Vec::new();
    server_share.extend_from_slice(&ct);
    server_share.extend_from_slice(server_pub.as_ref());
    assert_eq!(server_share.len(), CIPHERTEXT_BYTES + 32);

    let client_ss = client.complete(&server_share).expect("complete");

    let client_x = UnparsedPublicKey::new(&agreement::X25519, x_pub_arr);
    let x_ss = agreement::agree_ephemeral(server, &client_x, |ss| ss.to_vec()).unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(&mlkem_ss);
    expected.extend_from_slice(&x_ss);
    assert_eq!(client_ss.secret_bytes(), &expected[..]);

    // The plain X25519 fallback must yield the X25519 secret alone.
    let client = X25519MLKEM768.start().unwrap();
    let (_, x_pub) = client.hybrid_component().unwrap();
    let mut x_pub_arr = [0u8; 32];
    x_pub_arr.copy_from_slice(x_pub);
    let rng = SystemRandom::new();
    let server = EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
    let server_pub = server.compute_public_key().unwrap();
    let ss = client
        .complete_hybrid_component(server_pub.as_ref())
        .unwrap();
    let client_x = UnparsedPublicKey::new(&agreement::X25519, x_pub_arr);
    let x_ss = agreement::agree_ephemeral(server, &client_x, |s| s.to_vec()).unwrap();
    assert_eq!(ss.secret_bytes(), &x_ss[..]);
}
