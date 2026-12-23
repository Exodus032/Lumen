//! SHA-256/384/512 (FIPS 180-4) and base64, for the hashes in content
//! security policies.

/// The first 64 bits of the fractional parts of the cube roots of the first
/// 80 primes; SHA-256 uses the upper halves of the first 64.
const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

/// The compression function for one word size: `$r` are the rotations of
/// Σ0, Σ1, σ0 and σ1 (each σ's last one is a shift).
macro_rules! digest {
    ($name:ident, $word:ty, $block:literal, $length:ty, $rounds:literal, $k:expr, $r:expr) => {
        fn $name(mut h: [$word; 8], data: &[u8]) -> [$word; 8] {
            const WORD: usize = size_of::<$word>();
            const R: [[u32; 3]; 4] = $r;
            let mut block = |block: &[u8]| {
                let mut w = [0 as $word; $rounds];
                for (w, bytes) in w.iter_mut().zip(block.chunks_exact(WORD)) {
                    *w = <$word>::from_be_bytes(bytes.try_into().expect("a word"));
                }
                for i in 16..$rounds {
                    let (a, b) = (w[i - 15], w[i - 2]);
                    let s0 = a.rotate_right(R[2][0]) ^ a.rotate_right(R[2][1]) ^ (a >> R[2][2]);
                    let s1 = b.rotate_right(R[3][0]) ^ b.rotate_right(R[3][1]) ^ (b >> R[3][2]);
                    w[i] = w[i - 16]
                        .wrapping_add(s0)
                        .wrapping_add(w[i - 7])
                        .wrapping_add(s1);
                }
                let mut v = h;
                for i in 0..$rounds {
                    let [a, b, c, d, e, f, g, k] = v;
                    let s1 =
                        e.rotate_right(R[1][0]) ^ e.rotate_right(R[1][1]) ^ e.rotate_right(R[1][2]);
                    let t1 = k
                        .wrapping_add(s1)
                        .wrapping_add((e & f) ^ (!e & g))
                        .wrapping_add($k(i))
                        .wrapping_add(w[i]);
                    let s0 =
                        a.rotate_right(R[0][0]) ^ a.rotate_right(R[0][1]) ^ a.rotate_right(R[0][2]);
                    let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
                    v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
                }
                for (h, v) in h.iter_mut().zip(v) {
                    *h = h.wrapping_add(v);
                }
            };
            let blocks = data.chunks_exact($block);
            let rest = blocks.remainder();
            blocks.for_each(&mut block);
            // The rest, a one bit, zeros and the length in bits.
            let mut last = [0u8; 2 * $block];
            last[..rest.len()].copy_from_slice(rest);
            last[rest.len()] = 0x80;
            let length = ((data.len() as $length) * 8).to_be_bytes();
            let end = if rest.len() + 1 + length.len() <= $block {
                $block
            } else {
                2 * $block
            };
            last[end - length.len()..end].copy_from_slice(&length);
            last[..end].chunks_exact($block).for_each(&mut block);
            h
        }
    };
}

digest!(
    words32,
    u32,
    64,
    u64,
    64,
    |i: usize| (K[i] >> 32) as u32,
    [[2, 13, 22], [6, 11, 25], [7, 18, 3], [17, 19, 10]]
);
digest!(
    words64,
    u64,
    128,
    u128,
    80,
    |i: usize| K[i],
    [[28, 34, 39], [14, 18, 41], [1, 8, 7], [19, 61, 6]]
);

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let h = words32(
        [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ],
        data,
    );
    let mut out = [0; 32];
    for (out, h) in out.chunks_exact_mut(4).zip(h) {
        out.copy_from_slice(&h.to_be_bytes());
    }
    out
}

fn bytes64(h: [u64; 8]) -> [u8; 64] {
    let mut out = [0; 64];
    for (out, h) in out.chunks_exact_mut(8).zip(h) {
        out.copy_from_slice(&h.to_be_bytes());
    }
    out
}

pub fn sha384(data: &[u8]) -> [u8; 48] {
    let h = words64(
        [
            0xcbbb9d5dc1059ed8,
            0x629a292a367cd507,
            0x9159015a3070dd17,
            0x152fecd8f70e5939,
            0x67332667ffc00b31,
            0x8eb44a8768581511,
            0xdb0c2e0d64f98fa7,
            0x47b5481dbefa4fa4,
        ],
        data,
    );
    let mut out = [0; 48];
    out.copy_from_slice(&bytes64(h)[..48]);
    out
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    bytes64(words64(
        [
            0x6a09e667f3bcc908,
            0xbb67ae8584caa73b,
            0x3c6ef372fe94f82b,
            0xa54ff53a5f1d36f1,
            0x510e527fade682d1,
            0x9b05688c2b3e6c1f,
            0x1f83d9abfb41bd6b,
            0x5be0cd19137e2179,
        ],
        data,
    ))
}

pub fn base64(bytes: &[u8]) -> String {
    const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                CHARS[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Decode base64 of either alphabet, padded or not; `None` for anything else.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_suffix("==").or(s.strip_suffix('=')).unwrap_or(s);
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut n, mut bits) = (0u32, 0);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        n = n << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn known_digests() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha384(b"abc")),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            hex(&sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        // Around the block boundaries (padding in the same or a second one).
        assert_eq!(
            hex(&sha256(&[b'a'; 1_000_000])),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn base64_both_ways() {
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            assert_eq!(base64_decode(&base64(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64_decode("-_8"), Some(vec![0xfb, 0xff]));
        assert_eq!(base64_decode("a b"), None);
        assert_eq!(base64_decode("abcde"), None);
    }
}
