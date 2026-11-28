//! Cookie decryption for Chromium-family browsers on Windows.
//!
//! Chrome, Edge, Brave, Vivaldi and Opera store cookie values as either
//! `v10` (AES-256-GCM, key DPAPI-wrapped in `Local State`) or `v20`
//! (app-bound: the same cipher, key unreachable outside the browser's
//! IElevator COM service). Only `v10` is decrypted here; `v20` cookies are
//! counted as skipped rather than guessed at.
//!
//! Two pieces, both dependency-free and `unsafe`-free:
//! * [`aes_gcm_open`] — AES-256-GCM (OpenSSL layout: 12-byte nonce, value,
//!   16-byte tag), checked against NIST SP 800-38D vectors in tests.
//! * [`dpapi_unprotect`] — Windows DPAPI via PowerShell `ProtectedData`,
//!   run once per import with one spawn.

use std::io::Write;
use std::process::{Command, Stdio};

use lumen_common::{Error, Result};

/// GCM tag length (bytes).
const TAG_LEN: usize = 16;
/// Block size (bytes).
const BLOCK: usize = 16;

/// Decrypt `payload` (`nonce || ciphertext || tag`) with `key` (16 or 32 bytes).
pub fn aes_gcm_open(key: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    let key_len = match key.len() {
        16 => 4,
        32 => 8,
        _ => return Err(Error::Decode("bad AES key length".into())),
    };
    if payload.len() < 12 + TAG_LEN {
        return Err(Error::Decode("short AES-GCM payload".into()));
    }
    let (nonce, rest) = payload.split_at(12);
    let (cipher, tag) = rest.split_at(rest.len() - TAG_LEN);
    let h = aes_encrypt_block(key, key_len, &[0u8; 16])?;

    // GHASH over ciphertext || used lengths (aad is empty): X_i = (X_{i-1} ^ b_i)·H.
    let mut acc = [0u8; 16];
    for block in cipher.chunks(BLOCK) {
        let mut padded = [0u8; 16];
        padded[..block.len()].copy_from_slice(block);
        xor_in_place(&mut acc, &padded);
        acc = ghash_mul(&acc, &h);
    }
    let mut len_block = [0u8; 16];
    len_block[8..].copy_from_slice(&((cipher.len() as u64) * 8).to_be_bytes());
    xor_in_place(&mut acc, &len_block);
    acc = ghash_mul(&acc, &h);

    // Tag mask is E(K, J0); J0 is the IV with counter 1 for a 96-bit IV.
    let mask = gcm_ctr(key, key_len, nonce, &[0u8; 16], 1)?;
    let mut expected = acc;
    for (x, y) in expected.iter_mut().zip(&mask) {
        *x ^= y;
    }
    if !ct_eq(&expected, tag) {
        return Err(Error::Decode("AES-GCM tag mismatch".into()));
    }

    // `gcm_ctr` already XORs its input with the keystream.
    gcm_ctr(key, key_len, nonce, cipher, 2)
}

/// CTR keystream block counter starting at `start` (GCM starts at 2).
fn gcm_ctr(key: &[u8], key_len: usize, nonce: &[u8], data: &[u8], start: u32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter = start;
    for block in data.chunks(BLOCK) {
        let mut iv = [0u8; 16];
        iv[..12].copy_from_slice(nonce);
        iv[12..].copy_from_slice(&counter.to_be_bytes());
        let ks = aes_encrypt_block(key, key_len, &iv)?;
        out.extend(block.iter().zip(ks).map(|(c, k)| c ^ k));
        counter = counter.wrapping_add(1);
    }
    Ok(out)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn xor_in_place(a: &mut [u8; 16], b: &[u8; 16]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

// --- GHASH -----------------------------------------------------------------

fn ghash_mul(x: &[u8; 16], h: &[u8; 16]) -> [u8; 16] {
    let mut z = [0u8; 16];
    let mut v = *h;
    for bit in 0..128 {
        if x[bit / 8] & (0x80 >> (bit % 8)) != 0 {
            xor_in_place(&mut z, &v);
        }
        let lsb = v[15] & 1;
        let mut carry = 0u8;
        for byte in v.iter_mut() {
            let next = *byte & 1;
            *byte = (*byte >> 1) | (carry << 7);
            carry = next;
        }
        if lsb != 0 {
            v[0] ^= 0xe1;
        }
    }
    z
}

// --- AES -------------------------------------------------------------------

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab,
    0x76, 0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4,
    0x72, 0xc0, 0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71,
    0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2,
    0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6,
    0xb3, 0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb,
    0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf, 0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45,
    0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5,
    0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44,
    0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a,
    0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49,
    0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d,
    0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08, 0xba, 0x78, 0x25,
    0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70, 0x3e,
    0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e, 0xe1,
    0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb,
    0x16,
];

fn xtime(b: u8) -> u8 {
    (b << 1) ^ if b & 0x80 != 0 { 0x1b } else { 0 }
}

fn expand_key(key: &[u8], nk: usize) -> Vec<[u8; 16]> {
    // nk: 4 (AES-128) or 8 (AES-256) words.
    let rounds = nk + 6;
    let mut w = vec![[0u8; 4]; 4 * (rounds + 1)];
    for (i, chunk) in key.chunks_exact(4).enumerate() {
        w[i].copy_from_slice(chunk);
    }
    let mut rcon = 1u8;
    for i in nk..w.len() {
        let mut temp = w[i - 1];
        if i % nk == 0 {
            temp = [
                SBOX[temp[1] as usize] ^ rcon,
                SBOX[temp[2] as usize],
                SBOX[temp[3] as usize],
                SBOX[temp[0] as usize],
            ];
            rcon = xtime(rcon);
        } else if nk > 6 && i % nk == 4 {
            temp = temp.map(|b| SBOX[b as usize]);
        }
        for j in 0..4 {
            w[i][j] = w[i - nk][j] ^ temp[j];
        }
    }
    (0..=rounds)
        .map(|r| {
            let mut block = [0u8; 16];
            for c in 0..4 {
                block[c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
            }
            block
        })
        .collect()
}

fn aes_encrypt_block(key: &[u8], nk: usize, block: &[u8; 16]) -> Result<[u8; 16]> {
    if key.len() != nk * 4 {
        return Err(Error::Decode("bad AES key".into()));
    }
    let round_keys = expand_key(key, nk);
    let rounds = round_keys.len() - 1;
    let mut s = *block;
    xor_in_place(&mut s, &round_keys[0]);
    for key in &round_keys[1..rounds] {
        sub_bytes(&mut s);
        shift_rows(&mut s);
        mix_columns(&mut s);
        xor_in_place(&mut s, key);
    }
    sub_bytes(&mut s);
    shift_rows(&mut s);
    xor_in_place(&mut s, &round_keys[rounds]);
    Ok(s)
}

fn sub_bytes(s: &mut [u8; 16]) {
    for b in s.iter_mut() {
        *b = SBOX[*b as usize];
    }
}

fn shift_rows(s: &mut [u8; 16]) {
    // Column-major state: row r is s[r], s[r+4], s[r+8], s[r+12].
    let t = *s;
    for r in 1..4 {
        for c in 0..4 {
            s[r + 4 * c] = t[r + 4 * ((c + r) % 4)];
        }
    }
}

fn mix_columns(s: &mut [u8; 16]) {
    for c in 0..4 {
        let i = c * 4;
        let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
        s[i] = xtime(a0) ^ (xtime(a1) ^ a1) ^ a2 ^ a3;
        s[i + 1] = a0 ^ xtime(a1) ^ (xtime(a2) ^ a2) ^ a3;
        s[i + 2] = a0 ^ a1 ^ xtime(a2) ^ (xtime(a3) ^ a3);
        s[i + 3] = (xtime(a0) ^ a0) ^ a1 ^ a2 ^ xtime(a3);
    }
}

// --- DPAPI -----------------------------------------------------------------

/// Unprotect a DPAPI blob (current user) by running PowerShell.
pub fn dpapi_unprotect(blob: &[u8]) -> Result<Vec<u8>> {
    let script = "
Add-Type -AssemblyName System.Security
$b=[IO.File]::ReadAllBytes($env:LUMEN_DPAPI_IN)
[Convert]::ToBase64String([System.Security.Cryptography.ProtectedData]::Unprotect($b,$null,'CurrentUser'))
";
    let dir = std::env::temp_dir();
    let input = dir.join(format!("lumen-dpapi-{}.bin", std::process::id()));
    let output = dir.join(format!("lumen-dpapi-{}.b64", std::process::id()));
    std::fs::write(&input, blob)?;
    let result = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("LUMEN_DPAPI_IN", &input)
        .stdin(Stdio::null())
        .output();
    let _ = std::fs::remove_file(&input);
    let out = result.map_err(|e| Error::Other(format!("powershell: {e}")))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&output);
        return Err(Error::Other(format!(
            "DPAPI: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    let mut decoded = Vec::with_capacity(text.len() * 3 / 4);
    base64_decode(text, &mut decoded);
    Ok(decoded)
}

fn base64_decode(text: &str, out: &mut Vec<u8>) {
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
}

/// Write `bytes` to a temp file and run `f` on it (keeps big files off the heap).
pub fn with_temp_file<T>(name: &str, bytes: &[u8], f: impl FnOnce(&std::path::Path) -> T) -> T {
    let path = std::env::temp_dir().join(format!("lumen-{}-{name}", std::process::id()));
    if let Ok(mut file) = std::fs::File::create(&path) {
        let _ = file.write_all(bytes);
    }
    let out = f(&path);
    let _ = std::fs::remove_file(&path);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // NIST SP 800-38D, Test Case 13 (AES-128, known plaintext+tag).
    #[test]
    fn gcm_nist_128() {
        let key = hex("00000000000000000000000000000000");
        let iv = hex("000000000000000000000000");
        let cipher = hex("0388dace60b6a392f328c2b971b2fe78");
        let tag = hex("ab6e47d42cec13bdf53a67b21257bddf");
        let mut payload = iv;
        payload.extend(&cipher);
        payload.extend(tag);
        assert_eq!(
            aes_gcm_open(&key, &payload).unwrap(),
            hex("00000000000000000000000000000000")
        );
    }

    // NIST SP 800-38D, Test Case 14 (AES-256, known plaintext+tag).
    #[test]
    fn gcm_nist_256() {
        let key = hex("0000000000000000000000000000000000000000000000000000000000000000");
        let iv = hex("000000000000000000000000");
        let cipher = hex("cea7403d4d606b6e074ec5d3baf39d18");
        let tag = hex("d0d1c8a799996bf0265b98b5d48ab919");
        let mut payload = iv;
        payload.extend(&cipher);
        payload.extend(tag);
        assert_eq!(
            aes_gcm_open(&key, &payload).unwrap(),
            hex("00000000000000000000000000000000")
        );
    }

    #[test]
    fn aes_block_fips197() {
        let key = hex("000102030405060708090a0b0c0d0e0f");
        let block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
        let out = aes_encrypt_block(&key, 4, &block).unwrap();
        assert_eq!(out.to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
    }

    #[test]
    fn tag_mismatch_rejected() {
        let key = hex("00000000000000000000000000000000");
        let mut payload = hex("000000000000000000000000");
        payload.extend(hex("00112233445566778899aabbccddeeff"));
        payload.extend(hex("00000000000000000000000000000000"));
        assert!(aes_gcm_open(&key, &payload).is_err());
    }

    #[test]
    fn base64_roundtrip() {
        let mut out = Vec::new();
        base64_decode("aGVsbG8=", &mut out);
        assert_eq!(out, b"hello");
    }
}

