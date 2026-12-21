//! ML-KEM-768 (FIPS 203) in portable Rust.
//!
//! This is a direct port of the pq-crystals reference implementation
//! (`ref/`, public domain / CC0), with the Montgomery/NTT arithmetic kept
//! as-is so keys and ciphertexts interoperate with the standard. It exists
//! because `ring` 0.17 has neither SHA-3/SHAKE nor ML-KEM, and Lumen needs
//! the `X25519MLKEM768` hybrid key exchange that Chromium offers.

#![allow(missing_docs)]

pub(crate) mod keccak;
pub mod group;

use alloc::vec::Vec;

use keccak::{sha3_256, sha3_512, shake128, shake256};

pub use keccak::{sha3_256 as hash256, sha3_512 as hash512, shake128 as xof128};

const K: usize = 3;
const N: usize = 256;
const Q: i16 = 3329;
const QINV: i16 = -3327;

pub const PUBLIC_KEY_BYTES: usize = 1184;
pub const SECRET_KEY_BYTES: usize = 2400;
pub const CIPHERTEXT_BYTES: usize = 1088;
pub const SHARED_SECRET_BYTES: usize = 32;
const POLY_BYTES: usize = 384;
const POLYVEC_BYTES: usize = K * POLY_BYTES;
const POLYVEC_COMPRESSED_BYTES: usize = K * 320;

type Poly = [i16; N];

const ZETAS: [i16; 128] = [
    -1044, -758, -359, -1517, 1493, 1422, 287, 202, -171, 622, 1577, 182, 962, -1202, -1474, 1468,
    573, -1325, 264, 383, -829, 1458, -1602, -130, -681, 1017, 732, 608, -1542, 411, -205, -1571,
    1223, 652, -552, 1015, -1293, 1491, -282, -1544, 516, -8, -320, -666, -1618, -1162, 126, 1469,
    -853, -90, -271, 830, 107, -1421, -247, -951, -398, 961, -1508, -725, 448, -1065, 677, -1275,
    -1103, 430, 555, 843, -1251, 871, 1550, 105, 422, 587, 177, -235, -291, -460, 1574, 1653,
    -246, 778, 1159, -147, -777, 1483, -602, 1119, -1590, 644, -872, 349, 418, 329, -156, -75,
    817, 1097, 603, 610, 1322, -1285, -1465, 384, -1215, -136, 1218, -1335, -874, 220, -1187, -1659,
    -1185, -1530, -1278, 794, -1510, -854, -870, 478, -108, -308, 996, 991, 958, -1460, 1522, 1628,
];

fn montgomery_reduce(a: i32) -> i16 {
    let t = (a as i16).wrapping_mul(QINV);
    let r = a.wrapping_sub((t as i32).wrapping_mul(Q as i32));
    (r >> 16) as i16
}

fn barrett_reduce(a: i16) -> i16 {
    let v: i32 = 20159;
    let t = ((v * a as i32 + (1 << 25)) >> 26) as i16;
    a.wrapping_sub(t.wrapping_mul(Q))
}

fn fqmul(a: i16, b: i16) -> i16 {
    montgomery_reduce(a as i32 * b as i32)
}

fn ntt(r: &mut Poly) {
    let mut k = 1usize;
    let mut len = 128usize;
    while len >= 2 {
        let mut start = 0usize;
        while start < N {
            let zeta = ZETAS[k];
            k += 1;
            for j in start..start + len {
                let t = fqmul(zeta, r[j + len]);
                r[j + len] = r[j].wrapping_sub(t);
                r[j] = r[j].wrapping_add(t);
            }
            start += 2 * len;
        }
        len >>= 1;
    }
}

fn invntt(r: &mut Poly) {
    let mut k = 127usize;
    let f: i16 = 1441; // mont^2 / 128
    let mut len = 2usize;
    while len <= 128 {
        let mut start = 0usize;
        while start < N {
            let zeta = ZETAS[k];
            k = k.wrapping_sub(1);
            for j in start..start + len {
                let t = r[j];
                r[j] = barrett_reduce(t.wrapping_add(r[j + len]));
                r[j + len] = fqmul(zeta, r[j + len].wrapping_sub(t));
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for c in r.iter_mut() {
        *c = fqmul(*c, f);
    }
}

fn basemul(r: &mut [i16; 2], a: &[i16; 2], b: &[i16; 2], zeta: i16) {
    r[0] = fqmul(fqmul(a[1], b[1]), zeta).wrapping_add(fqmul(a[0], b[0]));
    r[1] = fqmul(a[0], b[1]).wrapping_add(fqmul(a[1], b[0]));
}

fn poly_basemul(r: &mut Poly, a: &Poly, b: &Poly) {
    for i in 0..N / 4 {
        let aa = [a[4 * i], a[4 * i + 1]];
        let bb = [b[4 * i], b[4 * i + 1]];
        let mut t = [0i16; 2];
        basemul(&mut t, &aa, &bb, ZETAS[64 + i]);
        r[4 * i] = t[0];
        r[4 * i + 1] = t[1];
        let aa = [a[4 * i + 2], a[4 * i + 3]];
        let bb = [b[4 * i + 2], b[4 * i + 3]];
        basemul(&mut t, &aa, &bb, -ZETAS[64 + i]);
        r[4 * i + 2] = t[0];
        r[4 * i + 3] = t[1];
    }
}

fn poly_reduce(r: &mut Poly) {
    for c in r.iter_mut() {
        *c = barrett_reduce(*c);
    }
}

fn poly_tomont(r: &mut Poly) {
    let f: i32 = 1353; // 2^32 mod q
    for c in r.iter_mut() {
        *c = montgomery_reduce(*c as i32 * f);
    }
}

fn poly_add(a: &Poly, b: &Poly) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N {
        r[i] = a[i].wrapping_add(b[i]);
    }
    r
}

fn poly_sub(a: &Poly, b: &Poly) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N {
        r[i] = a[i].wrapping_sub(b[i]);
    }
    r
}

fn polyvec_ntt(v: &mut [Poly; K]) {
    for p in v.iter_mut() {
        ntt(p);
        poly_reduce(p);
    }
}

fn polyvec_invntt(v: &mut [Poly; K]) {
    for p in v.iter_mut() {
        invntt(p);
    }
}

fn polyvec_add(a: &[Poly; K], b: &[Poly; K]) -> [Poly; K] {
    let mut r = [[0i16; N]; K];
    for i in 0..K {
        r[i] = poly_add(&a[i], &b[i]);
    }
    r
}

fn polyvec_reduce(v: &mut [Poly; K]) {
    for p in v.iter_mut() {
        poly_reduce(p);
    }
}

fn basemul_acc(a: &[Poly; K], b: &[Poly; K]) -> Poly {
    let mut r = [0i16; N];
    poly_basemul(&mut r, &a[0], &b[0]);
    for i in 1..K {
        let mut t = [0i16; N];
        poly_basemul(&mut t, &a[i], &b[i]);
        r = poly_add(&r, &t);
    }
    poly_reduce(&mut r);
    r
}

fn poly_tobytes(r: &mut [u8], a: &Poly) {
    for i in 0..N / 2 {
        let mut t0 = a[2 * i];
        t0 += (t0 >> 15) & Q;
        let mut t1 = a[2 * i + 1];
        t1 += (t1 >> 15) & Q;
        r[3 * i] = t0 as u8;
        r[3 * i + 1] = (t0 >> 8) as u8 | (t1 << 4) as u8;
        r[3 * i + 2] = (t1 >> 4) as u8;
    }
}

fn poly_frombytes(a: &[u8]) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N / 2 {
        r[2 * i] = ((a[3 * i] as i16) | ((a[3 * i + 1] as i16) << 8)) & 0xFFF;
        r[2 * i + 1] = ((a[3 * i + 1] as i16 >> 4) | ((a[3 * i + 2] as i16) << 4)) & 0xFFF;
    }
    r
}

fn polyvec_tobytes(r: &mut [u8], v: &[Poly; K]) {
    for i in 0..K {
        poly_tobytes(&mut r[i * POLY_BYTES..(i + 1) * POLY_BYTES], &v[i]);
    }
}

fn polyvec_frombytes(a: &[u8]) -> [Poly; K] {
    let mut v = [[0i16; N]; K];
    for i in 0..K {
        v[i] = poly_frombytes(&a[i * POLY_BYTES..(i + 1) * POLY_BYTES]);
    }
    v
}

fn poly_compress(r: &mut [u8], a: &Poly) {
    for i in 0..N / 8 {
        let mut t = [0u8; 8];
        for j in 0..8 {
            let mut u = a[8 * i + j] as u32;
            if (a[8 * i + j] as i32) < 0 {
                u = a[8 * i + j].wrapping_add(Q) as u32;
            }
            let d0 = (((u << 4).wrapping_add(1665)).wrapping_mul(80635)) >> 28;
            t[j] = (d0 & 0xf) as u8;
        }
        r[4 * i] = t[0] | (t[1] << 4);
        r[4 * i + 1] = t[2] | (t[3] << 4);
        r[4 * i + 2] = t[4] | (t[5] << 4);
        r[4 * i + 3] = t[6] | (t[7] << 4);
    }
}

fn poly_decompress(a: &[u8]) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N / 2 {
        r[2 * i] = (((a[i] & 15) as u16 * Q as u16 + 8) >> 4) as i16;
        r[2 * i + 1] = (((a[i] >> 4) as u16 * Q as u16 + 8) >> 4) as i16;
    }
    r
}

fn polyvec_compress(r: &mut [u8], v: &[Poly; K]) {
    for i in 0..K {
        for j in 0..N / 4 {
            let mut t = [0u16; 4];
            for k in 0..4 {
                let c = v[i][4 * j + k];
                let u = if c < 0 { (c + Q) as u32 } else { c as u32 };
                t[k] = (((((u as u64) << 10).wrapping_add(1665)).wrapping_mul(1290167)) >> 32) as u16
                    & 0x3ff;
            }
            let o = (i * N / 4 + j) * 5;
            r[o] = t[0] as u8;
            r[o + 1] = (t[0] >> 8) as u8 | (t[1] << 2) as u8;
            r[o + 2] = (t[1] >> 6) as u8 | (t[2] << 4) as u8;
            r[o + 3] = (t[2] >> 4) as u8 | (t[3] << 6) as u8;
            r[o + 4] = (t[3] >> 2) as u8;
        }
    }
}

fn polyvec_decompress(a: &[u8]) -> [Poly; K] {
    let mut v = [[0i16; N]; K];
    for i in 0..K {
        for j in 0..N / 4 {
            let o = (i * N / 4 + j) * 5;
            let t = [
                (a[o] as u16) | ((a[o + 1] as u16) << 8),
                ((a[o + 1] as u16) >> 2) | ((a[o + 2] as u16) << 6),
                ((a[o + 2] as u16) >> 4) | ((a[o + 3] as u16) << 4),
                ((a[o + 3] as u16) >> 6) | ((a[o + 4] as u16) << 2),
            ];
            for k in 0..4 {
                v[i][4 * j + k] = (((t[k] & 0x3ff) as u32 * Q as u32 + 512) >> 10) as i16;
            }
        }
    }
    v
}

fn poly_frommsg(msg: &[u8; 32]) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N / 8 {
        for j in 0..8 {
            r[8 * i + j] = if (msg[i] >> j) & 1 != 0 { 1665 } else { 0 };
        }
    }
    r
}

fn poly_tomsg(a: &Poly) -> [u8; 32] {
    let mut msg = [0u8; 32];
    for i in 0..N / 8 {
        for j in 0..8 {
            let mut t = a[8 * i + j] as u32;
            t <<= 1;
            t = t.wrapping_add(1665);
            t = t.wrapping_mul(80635);
            t >>= 28;
            msg[i] |= ((t & 1) as u8) << j;
        }
    }
    msg
}

fn cbd2(buf: &[u8]) -> Poly {
    let mut r = [0i16; N];
    for i in 0..N / 8 {
        let t = u32::from_le_bytes([buf[4 * i], buf[4 * i + 1], buf[4 * i + 2], buf[4 * i + 3]]);
        let mut d = t & 0x5555_5555;
        d += (t >> 1) & 0x5555_5555;
        for j in 0..8 {
            let a = ((d >> (4 * j)) & 3) as i16;
            let b = ((d >> (4 * j + 2)) & 3) as i16;
            r[8 * i + j] = a - b;
        }
    }
    r
}

fn prf(seed: &[u8; 32], nonce: u8) -> Vec<u8> {
    let mut input = [0u8; 33];
    input[..32].copy_from_slice(seed);
    input[32] = nonce;
    shake256(&input, 128)
}

fn sample_ntt(buf: &[u8]) -> Poly {
    let mut r = [0i16; N];
    let mut ctr = 0usize;
    let mut pos = 0usize;
    while ctr < N && pos + 3 <= buf.len() {
        let val0 = (((buf[pos] as u16) | ((buf[pos + 1] as u16) << 8)) & 0xFFF) as i16;
        let val1 = ((((buf[pos + 1] as u16) >> 4) | ((buf[pos + 2] as u16) << 4)) & 0xFFF) as i16;
        pos += 3;
        if val0 < Q {
            r[ctr] = val0;
            ctr += 1;
        }
        if ctr < N && val1 < Q {
            r[ctr] = val1;
            ctr += 1;
        }
    }
    r
}

fn gen_matrix(rho: &[u8; 32], transposed: bool) -> [[Poly; K]; K] {
    let mut a = [[[0i16; N]; K]; K];
    for i in 0..K {
        for j in 0..K {
            let (x, y) = if transposed { (i, j) } else { (j, i) };
            let mut seed = [0u8; 34];
            seed[..32].copy_from_slice(rho);
            seed[32] = x as u8;
            seed[33] = y as u8;
            let buf = shake128(&seed, 8192);
            a[i][j] = sample_ntt(&buf);
        }
    }
    a
}

fn indcpa_keypair_derand(coins: &[u8; 32]) -> ([u8; PUBLIC_KEY_BYTES], [u8; POLYVEC_BYTES]) {
    let mut buf = [0u8; 33];
    buf[..32].copy_from_slice(coins);
    buf[32] = K as u8;
    let g = sha3_512(&buf);
    let mut rho = [0u8; 32];
    rho.copy_from_slice(&g[..32]);
    let mut sigma = [0u8; 32];
    sigma.copy_from_slice(&g[32..64]);

    let a = gen_matrix(&rho, false);
    let mut s = [[0i16; N]; K];
    let mut e = [[0i16; N]; K];
    let mut nonce = 0u8;
    for p in s.iter_mut() {
        *p = cbd2(&prf(&sigma, nonce));
        nonce += 1;
    }
    for p in e.iter_mut() {
        *p = cbd2(&prf(&sigma, nonce));
        nonce += 1;
    }
    polyvec_ntt(&mut s);
    polyvec_ntt(&mut e);
    let mut t = [[0i16; N]; K];
    for i in 0..K {
        t[i] = basemul_acc(&a[i], &s);
        poly_tomont(&mut t[i]);
    }
    t = polyvec_add(&t, &e);
    polyvec_reduce(&mut t);

    let mut sk = [0u8; POLYVEC_BYTES];
    polyvec_tobytes(&mut sk, &s);
    let mut pk = [0u8; PUBLIC_KEY_BYTES];
    polyvec_tobytes(&mut pk[..POLYVEC_BYTES], &t);
    pk[POLYVEC_BYTES..].copy_from_slice(&rho);
    (pk, sk)
}

fn indcpa_enc(m: &[u8; 32], pk: &[u8; PUBLIC_KEY_BYTES], coins: &[u8; 32]) -> [u8; CIPHERTEXT_BYTES] {
    let mut rho = [0u8; 32];
    rho.copy_from_slice(&pk[POLYVEC_BYTES..]);
    let t = polyvec_frombytes(&pk[..POLYVEC_BYTES]);
    let k = poly_frommsg(m);
    let at = gen_matrix(&rho, true);

    let mut sp = [[0i16; N]; K];
    let mut ep = [[0i16; N]; K];
    let mut nonce = 0u8;
    for p in sp.iter_mut() {
        *p = cbd2(&prf(coins, nonce));
        nonce += 1;
    }
    for p in ep.iter_mut() {
        *p = cbd2(&prf(coins, nonce));
        nonce += 1;
    }
    let epp = cbd2(&prf(coins, nonce));
    polyvec_ntt(&mut sp);

    let mut b = [[0i16; N]; K];
    for i in 0..K {
        b[i] = basemul_acc(&at[i], &sp);
    }
    let mut v = basemul_acc(&t, &sp);
    polyvec_invntt(&mut b);
    invntt(&mut v);
    b = polyvec_add(&b, &ep);
    polyvec_reduce(&mut b);
    v = poly_add(&v, &epp);
    v = poly_add(&v, &k);
    poly_reduce(&mut v);

    let mut ct = [0u8; CIPHERTEXT_BYTES];
    polyvec_compress(&mut ct[..POLYVEC_COMPRESSED_BYTES], &b);
    poly_compress(&mut ct[POLYVEC_COMPRESSED_BYTES..], &v);
    ct
}

fn indcpa_dec(ct: &[u8; CIPHERTEXT_BYTES], sk: &[u8]) -> [u8; 32] {
    let mut b = polyvec_decompress(&ct[..POLYVEC_COMPRESSED_BYTES]);
    let v = poly_decompress(&ct[POLYVEC_COMPRESSED_BYTES..]);
    let skpv = polyvec_frombytes(sk);
    polyvec_ntt(&mut b);
    let mut mp = basemul_acc(&skpv, &b);
    invntt(&mut mp);
    mp = poly_sub(&v, &mp);
    poly_reduce(&mut mp);
    poly_tomsg(&mp)
}

/// Deterministic ML-KEM-768 key generation from 64 random bytes (`d` then `z`).
pub fn keypair(coins: &[u8; 64]) -> ([u8; PUBLIC_KEY_BYTES], [u8; SECRET_KEY_BYTES]) {
    let mut d = [0u8; 32];
    d.copy_from_slice(&coins[..32]);
    let (pk, sk_cpa) = indcpa_keypair_derand(&d);
    let mut sk = [0u8; SECRET_KEY_BYTES];
    sk[..POLYVEC_BYTES].copy_from_slice(&sk_cpa);
    sk[POLYVEC_BYTES..POLYVEC_BYTES + PUBLIC_KEY_BYTES].copy_from_slice(&pk);
    let h = sha3_256(&pk);
    sk[SECRET_KEY_BYTES - 64..SECRET_KEY_BYTES - 32].copy_from_slice(&h);
    sk[SECRET_KEY_BYTES - 32..].copy_from_slice(&coins[32..64]);
    (pk, sk)
}

/// Deterministic ML-KEM-768 encapsulation from 32 random bytes.
pub fn encapsulate(
    pk: &[u8; PUBLIC_KEY_BYTES],
    coins: &[u8; 32],
) -> ([u8; CIPHERTEXT_BYTES], [u8; SHARED_SECRET_BYTES]) {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(coins);
    buf[32..].copy_from_slice(&sha3_256(pk));
    let kr = sha3_512(&buf);
    let mut m = [0u8; 32];
    m.copy_from_slice(&buf[..32]);
    let mut r = [0u8; 32];
    r.copy_from_slice(&kr[32..64]);
    let ct = indcpa_enc(&m, pk, &r);
    let mut ss = [0u8; 32];
    ss.copy_from_slice(&kr[..32]);
    (ct, ss)
}

/// ML-KEM-768 decapsulation (with the implicit-rejection branch).
pub fn decapsulate(ct: &[u8; CIPHERTEXT_BYTES], sk: &[u8; SECRET_KEY_BYTES]) -> [u8; 32] {
    let sk_cpa = &sk[..POLYVEC_BYTES];
    let pk_slice = &sk[POLYVEC_BYTES..POLYVEC_BYTES + PUBLIC_KEY_BYTES];
    let h = &sk[SECRET_KEY_BYTES - 64..SECRET_KEY_BYTES - 32];
    let z = &sk[SECRET_KEY_BYTES - 32..];

    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(&indcpa_dec(ct, sk_cpa));
    buf[32..].copy_from_slice(h);
    let kr = sha3_512(&buf);
    let mut pk = [0u8; PUBLIC_KEY_BYTES];
    pk.copy_from_slice(pk_slice);
    let mut m = [0u8; 32];
    m.copy_from_slice(&buf[..32]);
    let mut r = [0u8; 32];
    r.copy_from_slice(&kr[32..64]);
    let cmp = indcpa_enc(&m, &pk, &r);

    let mut diff = 0u8;
    for (a, b) in ct.iter().zip(cmp.iter()) {
        diff |= a ^ b;
    }
    if diff == 0 {
        let mut ss = [0u8; 32];
        ss.copy_from_slice(&kr[..32]);
        ss
    } else {
        let mut input = Vec::with_capacity(32 + CIPHERTEXT_BYTES);
        input.extend_from_slice(z);
        input.extend_from_slice(ct);
        let rk = shake256(&input, 32);
        let mut ss = [0u8; 32];
        ss.copy_from_slice(&rk);
        ss
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_kat() {
        // pq-crystals ref/test/test_vectors.c deterministic SHAKE128 stream.
        let kp = from_hex(
            "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26\
             3cb1eea988004b93103cfb0aeefd2a686e01fa4a58e8a3639ca8a1e3f9ae57e2",
        );
        let coins_kp: [u8; 64] = kp.as_slice().try_into().unwrap();
        let enc = from_hex("35b8cc873c23dc62b8d260169afa2f75ab916a58d974918835d25e6a435085b2");
        let coins_enc: [u8; 32] = enc.as_slice().try_into().unwrap();
        let (pk, sk) = keypair(&coins_kp);
        assert_eq!(
            to_hex(&sha3_256(&pk)),
            "b4fa75154491c14b93971d2efe06d8c9948ef44bd5085cf2a0874605c03fe688"
        );
        assert_eq!(
            to_hex(&sha3_256(&sk)),
            "2fd2c7d43b0f2017e2cd644e851a2aca9c54505c12c78afd7ee58182ac81b3ee"
        );
        let (ct, ss) = encapsulate(&pk, &coins_enc);
        assert_eq!(
            to_hex(&sha3_256(&ct)),
            "baa1fe3815aa2355daf4d4e80d70166eff20ae66882398df6ec38f9dc3b721c7"
        );
        assert_eq!(
            to_hex(&ss),
            "fe627621fe296186fce32243dd554bdda38971b47f18461f21323782dfe5ff89"
        );
        assert_eq!(decapsulate(&ct, &sk), ss);
    }

    #[test]
    fn round_trip_and_rejection() {
        let coins = [7u8; 64];
        let (pk, sk) = keypair(&coins);
        let (ct, ss) = encapsulate(&pk, &[9u8; 32]);
        assert_eq!(decapsulate(&ct, &sk), ss);
        // Corrupting the ciphertext yields a deterministic rejection key.
        let mut bad = ct;
        bad[0] ^= 1;
        let rej = decapsulate(&bad, &sk);
        assert_ne!(rej, ss);
        assert_eq!(rej, decapsulate(&bad, &sk));
    }

    fn from_hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
