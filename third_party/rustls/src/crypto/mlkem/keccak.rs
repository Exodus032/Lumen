//! Keccak-f[1600] and the SHA-3 / SHAKE functions ML-KEM needs (FIPS 202).
//!
//! `ring` does not expose SHA-3/SHAKE, so this small implementation lives here.

use alloc::vec;
use alloc::vec::Vec;

const ROUND_CONSTANTS: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

/// Rotation offsets `r[x][y]`, indexed `x + 5 * y`.
const ROTATION: [u32; 25] = [
    0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

fn keccak_f(state: &mut [u64; 25]) {
    for rc in ROUND_CONSTANTS {
        // theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        // rho + pi
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let lane = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = state[lane].rotate_left(ROTATION[lane]);
            }
        }
        // chi
        for y in 0..5 {
            for x in 0..5 {
                state[x + 5 * y] =
                    b[x + 5 * y] ^ ((!b[(x + 1) % 5 + 5 * y]) & b[(x + 2) % 5 + 5 * y]);
            }
        }
        // iota
        state[0] ^= rc;
    }
}

fn absorb_block(state: &mut [u64; 25], block: &[u8]) {
    for (i, byte) in block.iter().enumerate() {
        state[i / 8] ^= (*byte as u64) << (8 * (i % 8));
    }
    keccak_f(state);
}

fn sponge(data: &[u8], rate: usize, suffix: u8, out_len: usize) -> Vec<u8> {
    let mut state = [0u64; 25];
    let mut offset = 0;
    while data.len() - offset >= rate {
        absorb_block(&mut state, &data[offset..offset + rate]);
        offset += rate;
    }
    let mut last = vec![0u8; rate];
    let rest = &data[offset..];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] ^= suffix;
    last[rate - 1] ^= 0x80;
    absorb_block(&mut state, &last);

    let mut out = Vec::with_capacity(out_len);
    loop {
        for i in 0..rate {
            if out.len() == out_len {
                return out;
            }
            out.push((state[i / 8] >> (8 * (i % 8))) as u8);
        }
        if out.len() == out_len {
            return out;
        }
        keccak_f(&mut state);
    }
}

pub fn sha3_256(data: &[u8]) -> [u8; 32] {
    let out = sponge(data, 136, 0x06, 32);
    let mut result = [0u8; 32];
    result.copy_from_slice(&out);
    result
}

pub fn sha3_512(data: &[u8]) -> [u8; 64] {
    let out = sponge(data, 72, 0x06, 64);
    let mut result = [0u8; 64];
    result.copy_from_slice(&out);
    result
}

pub fn shake128(data: &[u8], out_len: usize) -> Vec<u8> {
    sponge(data, 168, 0x1f, out_len)
}

pub(crate) fn shake256(data: &[u8], out_len: usize) -> Vec<u8> {
    sponge(data, 136, 0x1f, out_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| alloc::format!("{b:02x}")).collect()
    }

    #[test]
    fn fips_202_empty_string_vectors() {
        assert_eq!(
            hex(&sha3_256(b"")),
            "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
        );
        assert_eq!(
            hex(&sha3_512(b"")),
            "a69f73cca23a9ac5c8b567dc185a756e97c982164fe25859e0d1dcc1475c80a6\
             15b2123af1f5f94c11e3e9402c3ac558f500199d95b6d3e301758586281dcd26"
        );
        assert_eq!(
            hex(&shake128(b"", 16)),
            "7f9c2ba4e88f827d616045507605853e"
        );
        assert_eq!(
            hex(&shake256(b"", 32)),
            "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f"
        );
    }

    #[test]
    fn fips_202_abc_vectors() {
        assert_eq!(
            hex(&sha3_256(b"abc")),
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
        assert_eq!(
            hex(&shake128(b"abc", 32)),
            "5881092dd818bf5cf8a3ddb793fbcba74097d5c526a6d35f97b83351940f2cc8"
        );
    }
}
