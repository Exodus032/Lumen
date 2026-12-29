//! Windows CNG (`bcrypt.dll`) backend for `crypto.subtle` and the
//! `crypto` CSPRNG. The only `unsafe` code of this module (the crate is
//! `#![deny(unsafe_code)]`; the module declaration carries
//! `#[allow(unsafe_code)]`).
//!
//! Invariants: every CNG handle is owned by an RAII guard and closed on drop
//! in this module; all buffers passed to CNG are valid for the call; the
//! [`ok`] helper converts `NTSTATUS` to an error string. No pointer outlives
//! its call. AES-GCM/GHASH, CBC, CTR and AES-KW are implemented here on top
//! of a single CNG AES-ECB block primitive; hashes/HMAC use `BCryptHash`
//! (one-shot, optional HMAC secret); PBKDF2/HKDF are HMAC loops.

use std::cell::OnceCell;

use rquickjs::class::{JsClass, Readable, Trace, Tracer};
use rquickjs::function::Constructor;
use rquickjs::{Class, Ctx, IntoJs, JsLifetime, Value};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG, BCRYPT_KEY_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCloseAlgorithmProvider, BCryptDecrypt, BCryptDestroyKey,
    BCryptEncrypt, BCryptGenRandom, BCryptGenerateSymmetricKey, BCryptGetProperty, BCryptHash,
    BCryptOpenAlgorithmProvider, BCryptSetProperty,
};

const AES_BLOCK: usize = 16;

fn ok(status: i32, what: &str) -> Result<(), String> {
    if status >= 0 {
        Ok(())
    } else {
        Err(format!("{what} failed (NTSTATUS 0x{:08x})", status as u32))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

// --- keys ----------------------------------------------------------------------
/// What a `CryptoKey` must not show: script only gets an object of this
/// native class, which natives open.
pub(crate) struct Sealed {
    /// `secret` (raw bytes), `public` (SPKI) or `private` (PKCS#8).
    pub kind: &'static str,
    pub extractable: bool,
    material: Vec<u8>,
    /// The algorithm (name, hash, length in bits, curve, public exponent) and
    /// the usages; a generated pair gets them right after.
    about: OnceCell<(Vec<String>, Vec<String>)>,
}

impl Sealed {
    pub fn new(kind: &str, extractable: bool, material: Vec<u8>) -> Sealed {
        Sealed {
            kind: match kind {
                "public" => "public",
                "private" => "private",
                _ => "secret",
            },
            extractable,
            material,
            about: OnceCell::new(),
        }
    }

    /// What the key is for: once, it cannot change.
    pub fn describe(&self, algorithm: Vec<String>, usages: Vec<String>) {
        let _ = self.about.set((algorithm, usages));
    }

    pub fn algorithm(&self) -> &[String] {
        self.about.get().map_or(&[], |a| &a.0)
    }

    pub fn usages(&self) -> &[String] {
        self.about.get().map_or(&[], |a| &a.1)
    }

    /// The material for `usage` with `algorithm`. Two usages are not in the
    /// key's list: `export`, and `public` for the other side's key.
    pub fn open(&self, algorithm: &str, usage: &str) -> Result<&[u8], &'static str> {
        let same = self.algorithm().first().is_some_and(|a| a == algorithm);
        match usage {
            "export" if self.extractable => Ok(&self.material),
            "export" => Err("key is not extractable"),
            _ if !same => Err("key.algorithm does not match that of operation"),
            "public" if self.kind == "public" => Ok(&self.material),
            "public" => Err("key is not a public key"),
            _ if self.usages().iter().any(|u| u == usage) => Ok(&self.material),
            _ => Err("key.usages does not permit this operation"),
        }
    }

    /// For a copy in another realm.
    pub fn material(&self) -> &[u8] {
        &self.material
    }

    /// The public and the private key of a new pair.
    pub fn pair((public, private): (Vec<u8>, Vec<u8>), extractable: bool) -> Vec<Sealed> {
        vec![
            Sealed::new("public", true, public),
            Sealed::new("private", extractable, private),
        ]
    }
}

impl<'js> Trace<'js> for Sealed {
    fn trace<'a>(&self, _: Tracer<'a, 'js>) {}
}

// SAFETY: `Sealed` holds no JavaScript values, hence no `'js` lifetime.
unsafe impl JsLifetime<'_> for Sealed {
    type Changed<'to> = Sealed;
}

impl<'js> JsClass<'js> for Sealed {
    const NAME: &'static str = "SealedKey";
    type Mutable = Readable;

    fn constructor(_: &Ctx<'js>) -> rquickjs::Result<Option<Constructor<'js>>> {
        Ok(None)
    }
}

impl<'js> IntoJs<'js> for Sealed {
    fn into_js(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        Class::instance(ctx.clone(), self)?.into_js(ctx)
    }
}

// --- CSPRNG ------------------------------------------------------------------
/// `n` bytes from the system CSPRNG (`BCryptGenRandom`).
pub(crate) fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    if n == 0 {
        return out;
    }
    let status = unsafe {
        BCryptGenRandom(
            core::ptr::null_mut(),
            out.as_mut_ptr(),
            n as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    // System-preferred RNG has no failure mode that a retry would fix; an
    // all-zero fallback would be a security bug, so this is a hard stop.
    assert!(
        status >= 0,
        "BCryptGenRandom failed (NTSTATUS 0x{status:08x})"
    );
    out
}

// --- hashing -------------------------------------------------------------------
struct Alg(BCRYPT_ALG_HANDLE);

impl Drop for Alg {
    fn drop(&mut self) {
        unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
    }
}

fn open_alg(name: &str, hmac: bool) -> Result<Alg, String> {
    let alg_id = wide(name);
    let mut handle: BCRYPT_ALG_HANDLE = core::ptr::null_mut();
    let flags = if hmac { BCRYPT_ALG_HANDLE_HMAC_FLAG } else { 0 };
    ok(
        unsafe {
            BCryptOpenAlgorithmProvider(&mut handle, alg_id.as_ptr(), core::ptr::null(), flags)
        },
        "BCryptOpenAlgorithmProvider",
    )?;
    Ok(Alg(handle))
}

fn hash_out_len(alg: &str) -> Result<usize, String> {
    match alg {
        "SHA-1" => Ok(20),
        "SHA-256" => Ok(32),
        "SHA-384" => Ok(48),
        "SHA-512" => Ok(64),
        _ => Err(format!("unsupported hash {alg}")),
    }
}

fn hash_name(alg: &str) -> Result<&'static str, String> {
    match alg {
        "SHA-1" => Ok("SHA1"),
        "SHA-256" => Ok("SHA256"),
        "SHA-384" => Ok("SHA384"),
        "SHA-512" => Ok("SHA512"),
        _ => Err(format!("unsupported hash {alg}")),
    }
}

/// One-shot digest (`BCryptHash` with no secret).
pub(crate) fn digest(alg: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let len = hash_out_len(alg)?;
    let a = open_alg(hash_name(alg)?, false)?;
    let mut out = vec![0u8; len];
    let status = unsafe {
        BCryptHash(
            a.0,
            core::ptr::null(),
            0,
            data.as_ptr(),
            data.len() as u32,
            out.as_mut_ptr(),
            out.len() as u32,
        )
    };
    ok(status, "BCryptHash")?;
    Ok(out)
}

/// One-shot HMAC (`BCryptHash` with an HMAC algorithm and the key as secret).
pub(crate) fn hmac(alg: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let len = hash_out_len(alg)?;
    let a = open_alg(hash_name(alg)?, true)?;
    let mut out = vec![0u8; len];
    let status = unsafe {
        BCryptHash(
            a.0,
            key.as_ptr(),
            key.len() as u32,
            data.as_ptr(),
            data.len() as u32,
            out.as_mut_ptr(),
            out.len() as u32,
        )
    };
    ok(status, "BCryptHash(HMAC)")?;
    Ok(out)
}

// --- PBKDF2 / HKDF ---------------------------------------------------------------
pub(crate) fn pbkdf2(
    alg: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    dk_len: usize,
) -> Result<Vec<u8>, String> {
    if iterations == 0 {
        return Err("PBKDF2 requires at least one iteration".into());
    }
    let h_len = hash_out_len(alg)?;
    let blocks = dk_len.div_ceil(h_len);
    if blocks > (u32::MAX as usize) {
        return Err("derived key too long".into());
    }
    let mut out = Vec::with_capacity(blocks * h_len);
    for i in 1..=blocks as u32 {
        let mut first = salt.to_vec();
        first.extend_from_slice(&i.to_be_bytes());
        let mut u = hmac(alg, password, &first)?;
        let mut t = u.clone();
        for _ in 1..iterations {
            u = hmac(alg, password, &u)?;
            for (a, b) in t.iter_mut().zip(&u) {
                *a ^= *b;
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(dk_len);
    Ok(out)
}

pub(crate) fn hkdf(
    alg: &str,
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    dk_len: usize,
) -> Result<Vec<u8>, String> {
    let h_len = hash_out_len(alg)?;
    if dk_len > 255 * h_len {
        return Err("derived key too long".into());
    }
    let zero = [0u8; 0];
    let prk = hmac(alg, if salt.is_empty() { &zero } else { salt }, ikm)?;
    let mut okm = Vec::with_capacity(dk_len);
    let mut t: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while okm.len() < dk_len {
        let mut msg = t.clone();
        msg.extend_from_slice(info);
        msg.push(counter);
        t = hmac(alg, &prk, &msg)?;
        okm.extend_from_slice(&t);
        counter = counter.wrapping_add(1);
        if counter == 0 && okm.len() < dk_len {
            return Err("derived key too long".into());
        }
    }
    okm.truncate(dk_len);
    Ok(okm)
}

// --- AES ---------------------------------------------------------------------------
struct AesKey {
    handle: BCRYPT_KEY_HANDLE,
    // The CNG key object buffer must outlive the handle.
    _object: Vec<u8>,
}

impl Drop for AesKey {
    fn drop(&mut self) {
        unsafe { BCryptDestroyKey(self.handle) };
    }
}

fn aes_key(key: &[u8]) -> Result<AesKey, String> {
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err("AES key must be 128, 192 or 256 bits".into());
    }
    let alg = open_alg("AES", false)?;
    let mode = wide("ChainingMode");
    let ecb = wide("ChainingModeECB");
    ok(
        unsafe {
            BCryptSetProperty(
                alg.0,
                mode.as_ptr(),
                ecb.as_ptr().cast(),
                (ecb.len() * 2) as u32,
                0,
            )
        },
        "BCryptSetProperty(ChainingMode)",
    )?;
    let prop = wide("ObjectLength");
    let mut object_len: u32 = 0;
    let mut written: u32 = 0;
    ok(
        unsafe {
            BCryptGetProperty(
                alg.0,
                prop.as_ptr(),
                (&mut object_len as *mut u32).cast(),
                core::mem::size_of::<u32>() as u32,
                &mut written,
                0,
            )
        },
        "BCryptGetProperty(ObjectLength)",
    )?;
    let mut object = vec![0u8; object_len as usize];
    let mut handle: BCRYPT_KEY_HANDLE = core::ptr::null_mut();
    ok(
        unsafe {
            BCryptGenerateSymmetricKey(
                alg.0,
                &mut handle,
                object.as_mut_ptr(),
                object.len() as u32,
                key.as_ptr(),
                key.len() as u32,
                0,
            )
        },
        "BCryptGenerateSymmetricKey",
    )?;
    Ok(AesKey {
        handle,
        _object: object,
    })
}

fn aes_encrypt_block(key: &AesKey, input: &[u8; AES_BLOCK]) -> Result<[u8; AES_BLOCK], String> {
    let mut out = [0u8; AES_BLOCK];
    let mut written: u32 = 0;
    ok(
        unsafe {
            BCryptEncrypt(
                key.handle,
                input.as_ptr(),
                AES_BLOCK as u32,
                core::ptr::null(),
                core::ptr::null_mut(),
                0,
                out.as_mut_ptr(),
                AES_BLOCK as u32,
                &mut written,
                0,
            )
        },
        "BCryptEncrypt(AES block)",
    )?;
    if written as usize != AES_BLOCK {
        return Err(format!("AES block produced {written} bytes"));
    }
    Ok(out)
}

fn xor_block(a: &mut [u8; AES_BLOCK], b: &[u8; AES_BLOCK]) {
    for i in 0..AES_BLOCK {
        a[i] ^= b[i];
    }
}

fn pkcs7_pad(data: &[u8]) -> Vec<u8> {
    let pad = AES_BLOCK - (data.len() % AES_BLOCK);
    let mut out = data.to_vec();
    out.extend(core::iter::repeat_n(pad as u8, pad));
    out
}

fn pkcs7_unpad(data: &[u8]) -> Result<Vec<u8>, String> {
    let Some(&last) = data.last() else {
        return Err("empty ciphertext".into());
    };
    let n = last as usize;
    if n == 0 || n > AES_BLOCK || n > data.len() {
        return Err("bad PKCS#7 padding".into());
    }
    if data[data.len() - n..].iter().any(|&b| b != last) {
        return Err("bad PKCS#7 padding".into());
    }
    Ok(data[..data.len() - n].to_vec())
}

pub(crate) fn aes_cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    if iv.len() != AES_BLOCK {
        return Err("AES-CBC needs a 16-byte IV".into());
    }
    let k = aes_key(key)?;
    let mut prev: [u8; AES_BLOCK] = iv.try_into().expect("16 bytes");
    let padded = pkcs7_pad(data);
    let mut out = Vec::with_capacity(padded.len());
    for chunk in padded.chunks_exact(AES_BLOCK) {
        let mut b: [u8; AES_BLOCK] = chunk.try_into().expect("16 bytes");
        xor_block(&mut b, &prev);
        let c = aes_encrypt_block(&k, &b)?;
        out.extend_from_slice(&c);
        prev = c;
    }
    Ok(out)
}

pub(crate) fn aes_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    if iv.len() != AES_BLOCK || data.is_empty() || !data.len().is_multiple_of(AES_BLOCK) {
        return Err("AES-CBC ciphertext must be block aligned".into());
    }
    let k = aes_key(key)?;
    let mut prev: [u8; AES_BLOCK] = iv.try_into().expect("16 bytes");
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(AES_BLOCK) {
        let c: [u8; AES_BLOCK] = chunk.try_into().expect("16 bytes");
        let mut b = aes_decrypt_block(&k, &c)?;
        xor_block(&mut b, &prev);
        out.extend_from_slice(&b);
        prev = c;
    }
    pkcs7_unpad(&out)
}

fn counter_block(iv: &[u8]) -> Result<[u8; AES_BLOCK], String> {
    if iv.len() != AES_BLOCK {
        return Err("AES-CTR needs a 16-byte counter".into());
    }
    Ok(iv.try_into().expect("16 bytes"))
}

fn inc_counter(counter: &mut [u8; AES_BLOCK]) {
    for b in counter.iter_mut().rev() {
        let (v, carry) = b.overflowing_add(1);
        *b = v;
        if !carry {
            return;
        }
    }
}

pub(crate) fn aes_ctr(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let k = aes_key(key)?;
    let mut counter = counter_block(iv)?;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(AES_BLOCK) {
        let stream = aes_encrypt_block(&k, &counter)?;
        out.extend(chunk.iter().zip(&stream).map(|(a, b)| a ^ b));
        inc_counter(&mut counter);
    }
    Ok(out)
}

// --- AES-KW (RFC 3394) -----------------------------------------------------------
const KW_IV: [u8; 8] = [0xA6; 8];

pub(crate) fn aes_kw_wrap(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(8) || data.len() < 16 {
        return Err("AES-KW input must be a multiple of 64 bits (at least 128)".into());
    }
    let n = data.len() / 8;
    let mut a = KW_IV;
    let mut r: Vec<[u8; 8]> = data
        .chunks_exact(8)
        .map(|c| c.try_into().expect("8 bytes"))
        .collect();
    let k = aes_key(key)?;
    for j in 0..6 {
        for (i, block) in r.iter_mut().enumerate() {
            let mut b = [0u8; AES_BLOCK];
            b[..8].copy_from_slice(&a);
            b[8..].copy_from_slice(block);
            let enc = aes_encrypt_block(&k, &b)?;
            let t = (n * j + i + 1) as u64;
            a.copy_from_slice(&enc[..8]);
            for (x, y) in a.iter_mut().zip(t.to_be_bytes()) {
                *x ^= y;
            }
            block.copy_from_slice(&enc[8..]);
        }
    }
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&a);
    for block in &r {
        out.extend_from_slice(block);
    }
    Ok(out)
}

pub(crate) fn aes_kw_unwrap(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.len().is_multiple_of(8) || data.len() < 24 {
        return Err("AES-KW ciphertext must be a multiple of 64 bits (at least 192)".into());
    }
    let n = data.len() / 8 - 1;
    let mut a: [u8; 8] = data[..8].try_into().expect("8 bytes");
    let mut r: Vec<[u8; 8]> = data[8..]
        .chunks_exact(8)
        .map(|c| c.try_into().expect("8 bytes"))
        .collect();
    let k = aes_key(key)?;
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let t = (n * j + i + 1) as u64;
            let mut a2 = a;
            for (x, y) in a2.iter_mut().zip(t.to_be_bytes()) {
                *x ^= y;
            }
            let mut b = [0u8; AES_BLOCK];
            b[..8].copy_from_slice(&a2);
            b[8..].copy_from_slice(&r[i]);
            let dec = aes_decrypt_block(&k, &b)?;
            a.copy_from_slice(&dec[..8]);
            r[i].copy_from_slice(&dec[8..]);
        }
    }
    if a != KW_IV {
        return Err("AES-KW integrity check failed".into());
    }
    Ok(r.concat())
}

fn aes_decrypt_block(key: &AesKey, input: &[u8; AES_BLOCK]) -> Result<[u8; AES_BLOCK], String> {
    let mut out = [0u8; AES_BLOCK];
    let mut written: u32 = 0;
    ok(
        unsafe {
            BCryptDecrypt(
                key.handle,
                input.as_ptr(),
                AES_BLOCK as u32,
                core::ptr::null(),
                core::ptr::null_mut(),
                0,
                out.as_mut_ptr(),
                AES_BLOCK as u32,
                &mut written,
                0,
            )
        },
        "BCryptDecrypt(AES block)",
    )?;
    if written as usize != AES_BLOCK {
        return Err(format!("AES block produced {written} bytes"));
    }
    Ok(out)
}

// --- AES-GCM (NIST SP 800-38D) ---------------------------------------------------
fn ghash_mul(x: u128, y: u128) -> u128 {
    // Bitwise GF(2^128) multiplication, big-endian bit order, R = 0xe1||0^120.
    let mut z: u128 = 0;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb == 1 {
            v ^= 0xe100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

fn ghash(h: u128, data: &[u8]) -> u128 {
    let mut y: u128 = 0;
    for chunk in data.chunks(AES_BLOCK) {
        let mut block = [0u8; AES_BLOCK];
        block[..chunk.len()].copy_from_slice(chunk);
        y = ghash_mul(y ^ u128::from_be_bytes(block), h);
    }
    y
}

fn gcm_blocks(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = ghash(h, aad);
    // GHASH pads each field to a 16-byte boundary internally; the bit
    // lengths are hashed last.
    y = ghash_into(h, y, ct);
    let mut lens = [0u8; AES_BLOCK];
    lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    ghash_into(h, y, &lens)
}

fn ghash_into(h: u128, mut y: u128, data: &[u8]) -> u128 {
    for chunk in data.chunks(AES_BLOCK) {
        let mut block = [0u8; AES_BLOCK];
        block[..chunk.len()].copy_from_slice(chunk);
        y = ghash_mul(y ^ u128::from_be_bytes(block), h);
    }
    y
}

fn gcm_j0(h: u128, iv: &[u8]) -> [u8; AES_BLOCK] {
    if iv.len() == 12 {
        let mut j0 = [0u8; AES_BLOCK];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        return j0;
    }
    let mut y = ghash(h, iv);
    // GHASH of IV padded with the IV bit length.
    let mut lens = [0u8; AES_BLOCK];
    lens[8..].copy_from_slice(&((iv.len() as u64) * 8).to_be_bytes());
    y = ghash_into(h, y, &lens);
    y.to_be_bytes()
}

fn inc32(block: &mut [u8; AES_BLOCK]) {
    let mut ctr = u32::from_be_bytes(block[12..].try_into().expect("4 bytes"));
    ctr = ctr.wrapping_add(1);
    block[12..].copy_from_slice(&ctr.to_be_bytes());
}

/// AES-GCM encrypt: returns ciphertext followed by the 16-byte tag.
pub(crate) fn aes_gcm_encrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, String> {
    let k = aes_key(key)?;
    let h = u128::from_be_bytes(aes_encrypt_block(&k, &[0u8; AES_BLOCK])?);
    let j0 = gcm_j0(h, iv);
    let mut counter = j0;
    inc32(&mut counter);
    let mut ct = Vec::with_capacity(data.len());
    for chunk in data.chunks(AES_BLOCK) {
        let stream = aes_encrypt_block(&k, &counter)?;
        ct.extend(chunk.iter().zip(&stream).map(|(a, b)| a ^ b));
        inc32(&mut counter);
    }
    let s = gcm_blocks(h, aad, &ct);
    let ej0 = aes_encrypt_block(&k, &j0)?;
    let tag = u128::from_be_bytes(ej0) ^ s;
    ct.extend_from_slice(&tag.to_be_bytes());
    Ok(ct)
}

pub(crate) fn aes_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, String> {
    if data.len() < AES_BLOCK {
        return Err("AES-GCM ciphertext is shorter than its tag".into());
    }
    let ct = &data[..data.len() - AES_BLOCK];
    let tag = &data[data.len() - AES_BLOCK..];
    let k = aes_key(key)?;
    let h = u128::from_be_bytes(aes_encrypt_block(&k, &[0u8; AES_BLOCK])?);
    let j0 = gcm_j0(h, iv);
    let s = gcm_blocks(h, aad, ct);
    let ej0 = aes_encrypt_block(&k, &j0)?;
    let expect = (u128::from_be_bytes(ej0) ^ s).to_be_bytes();
    // Constant-time compare.
    let diff = tag
        .iter()
        .zip(&expect)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err("AES-GCM authentication failed".into());
    }
    let mut counter = j0;
    inc32(&mut counter);
    let mut out = Vec::with_capacity(ct.len());
    for chunk in ct.chunks(AES_BLOCK) {
        let stream = aes_encrypt_block(&k, &counter)?;
        out.extend(chunk.iter().zip(&stream).map(|(a, b)| a ^ b));
        inc32(&mut counter);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Asymmetric keys (RSA / ECDSA / ECDH). Keys are stored as DER (SPKI for a
// public key, PKCS#8 for a private key); CNG raw blobs are built/parsed here
// and imported into a transient CNG handle per operation.
// ---------------------------------------------------------------------------
mod asym {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_ECCPRIVATE_BLOB, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_KDF_RAW_SECRET, BCRYPT_KEY_HANDLE,
        BCRYPT_OAEP_PADDING_INFO, BCRYPT_PAD_OAEP, BCRYPT_PAD_PKCS1, BCRYPT_PAD_PSS,
        BCRYPT_PKCS1_PADDING_INFO, BCRYPT_PSS_PADDING_INFO, BCRYPT_RSAPRIVATE_BLOB,
        BCRYPT_RSAPUBLIC_BLOB, BCRYPT_SECRET_HANDLE, BCryptDecrypt, BCryptDeriveKey,
        BCryptDestroyKey, BCryptDestroySecret, BCryptEncrypt, BCryptExportKey,
        BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptImportKeyPair, BCryptSecretAgreement,
        BCryptSignHash, BCryptVerifySignature,
    };

    use super::{ok, open_alg, wide};

    const RSA_PUBLIC_MAGIC: u32 = 0x3141_5352; // "RSA1"
    const RSA_PRIVATE_MAGIC: u32 = 0x3241_5352; // "RSA2"
    const RSA_FULL_MAGIC: u32 = 0x3341_5352; // "RSA3" (full private: includes d)
    // ECDSA blobs use "ECS1"/"ECS2", ECDH blobs "ECK1"/"ECK2" (CNG keys are
    // provider-specific even though the curve is the same).
    const ECDSA_PUBLIC_MAGIC: u32 = 0x3153_4345; // "ECS1"
    const ECDSA_PRIVATE_MAGIC: u32 = 0x3253_4345; // "ECS2"
    const ECDH_PUBLIC_MAGIC: u32 = 0x314B_4345; // "ECK1"
    const ECDH_PRIVATE_MAGIC: u32 = 0x324B_4345; // "ECK2"

    // --- DER -----------------------------------------------------------------
    fn der_len(n: usize) -> Vec<u8> {
        if n < 0x80 {
            vec![n as u8]
        } else {
            let mut b = n.to_be_bytes().to_vec();
            while b.len() > 1 && b[0] == 0 {
                b.remove(0);
            }
            let mut out = vec![0x80 | b.len() as u8];
            out.extend(b);
            out
        }
    }

    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        out.extend(der_len(body.len()));
        out.extend_from_slice(body);
        out
    }

    fn seq(items: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for i in items {
            body.extend_from_slice(i);
        }
        tlv(0x30, &body)
    }

    fn integer(b: &[u8]) -> Vec<u8> {
        let mut s = 0;
        while s + 1 < b.len() && b[s] == 0 {
            s += 1;
        }
        let v = &b[s..];
        let mut body = Vec::with_capacity(v.len() + 1);
        if !v.is_empty() && v[0] & 0x80 != 0 {
            body.push(0);
        }
        body.extend_from_slice(v);
        tlv(0x02, &body)
    }

    fn octet(b: &[u8]) -> Vec<u8> {
        tlv(0x04, b)
    }

    fn bitstring(b: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8];
        body.extend_from_slice(b);
        tlv(0x03, &body)
    }

    fn null() -> Vec<u8> {
        tlv(0x05, &[])
    }

    fn oid(dotted: &str) -> Vec<u8> {
        let parts: Vec<u64> = dotted.split('.').filter_map(|p| p.parse().ok()).collect();
        let mut body = vec![(parts[0] * 40 + parts[1]) as u8];
        for &p in &parts[2..] {
            let mut tmp = [0u8; 10];
            let mut i = tmp.len();
            let mut v = p;
            i -= 1;
            tmp[i] = (v & 0x7f) as u8;
            v >>= 7;
            while v > 0 {
                i -= 1;
                tmp[i] = ((v & 0x7f) as u8) | 0x80;
                v >>= 7;
            }
            body.extend_from_slice(&tmp[i..]);
        }
        tlv(0x06, &body)
    }

    fn tagged(n: u8, body: &[u8]) -> Vec<u8> {
        tlv(0xa0 | n, body)
    }

    fn read_tlv(b: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
        if b.len() < 2 {
            return Err("truncated DER".into());
        }
        let tag = b[0];
        let (len, hdr) = if b[1] & 0x80 == 0 {
            (b[1] as usize, 2)
        } else {
            let n = (b[1] & 0x7f) as usize;
            if n == 0 || n > 4 || b.len() < 2 + n {
                return Err("bad DER length".into());
            }
            let mut v = 0usize;
            for &x in &b[2..2 + n] {
                v = (v << 8) | x as usize;
            }
            (v, 2 + n)
        };
        if b.len() < hdr + len {
            return Err("truncated DER value".into());
        }
        Ok((tag, &b[hdr..hdr + len], &b[hdr + len..]))
    }

    fn items(seq_body: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, String> {
        let mut out = Vec::new();
        let mut rest = seq_body;
        while !rest.is_empty() {
            let (tag, body, next) = read_tlv(rest)?;
            out.push((tag, body.to_vec()));
            rest = next;
        }
        Ok(out)
    }

    fn parse_der(der: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, String> {
        let (tag, body, rest) = read_tlv(der)?;
        if tag != 0x30 || !rest.is_empty() {
            return Err(format!(
                "expected a DER SEQUENCE (tag 0x{tag:02x}, {} trailing, {} bytes)",
                rest.len(),
                der.len()
            ));
        }
        items(body)
    }

    fn strip_zeros(b: &[u8]) -> &[u8] {
        let mut i = 0;
        while i + 1 < b.len() && b[i] == 0 {
            i += 1;
        }
        &b[i..]
    }

    fn u32s(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    // --- key material ------------------------------------------------------------
    struct RsaParts {
        n: Vec<u8>,
        e: Vec<u8>,
        d: Vec<u8>,
        p: Vec<u8>,
        q: Vec<u8>,
        dp: Vec<u8>,
        dq: Vec<u8>,
        qi: Vec<u8>,
    }

    fn rsa_blob(parts: &RsaParts, private: bool) -> Vec<u8> {
        let bit_len = (strip_zeros(&parts.n).len() * 8) as u32;
        let mut out = Vec::new();
        out.extend(u32s(if private {
            RSA_PRIVATE_MAGIC
        } else {
            RSA_PUBLIC_MAGIC
        }));
        out.extend(u32s(bit_len));
        out.extend(u32s(parts.e.len() as u32));
        out.extend(u32s(parts.n.len() as u32));
        // The header is fixed-size: public blobs carry zero prime lengths.
        out.extend(u32s(if private { parts.p.len() as u32 } else { 0 }));
        out.extend(u32s(if private { parts.q.len() as u32 } else { 0 }));
        out.extend_from_slice(&parts.e);
        out.extend_from_slice(&parts.n);
        if private {
            for v in [&parts.p, &parts.q, &parts.dp, &parts.dq, &parts.qi] {
                out.extend_from_slice(v);
            }
        }
        out
    }

    fn parse_rsa_blob(blob: &[u8], private: bool) -> Result<RsaParts, String> {
        if blob.len() < 24 {
            return Err("truncated RSA key blob".into());
        }
        let g = |i: usize| u32::from_le_bytes(blob[i..i + 4].try_into().unwrap()) as usize;
        let magic = g(0) as u32;
        let full = magic == RSA_FULL_MAGIC;
        let want = if private {
            RSA_PRIVATE_MAGIC
        } else {
            RSA_PUBLIC_MAGIC
        };
        if magic != want && !(private && full) {
            return Err("unexpected RSA key blob magic".into());
        }
        let (cb_e, cb_n) = (g(8), g(12));
        let (cb_p, cb_q) = if private { (g(16), g(20)) } else { (0, 0) };
        let mut pos = 24;
        let take = |pos: &mut usize, n: usize| -> Result<Vec<u8>, String> {
            if *pos + n > blob.len() {
                return Err("truncated RSA key blob body".into());
            }
            let v = blob[*pos..*pos + n].to_vec();
            *pos += n;
            Ok(v)
        };
        let e = take(&mut pos, cb_e)?;
        let n = take(&mut pos, cb_n)?;
        let mut parts = RsaParts {
            n,
            e,
            d: vec![],
            p: vec![],
            q: vec![],
            dp: vec![],
            dq: vec![],
            qi: vec![],
        };
        if private {
            // RSAFULLPRIVATEBLOB ("RSA3") layout: e, n, p, q, dP, dQ, qInv, d.
            parts.p = take(&mut pos, cb_p)?;
            parts.q = take(&mut pos, cb_q)?;
            parts.dp = take(&mut pos, cb_p)?;
            parts.dq = take(&mut pos, cb_q)?;
            parts.qi = take(&mut pos, cb_p)?;
            if full {
                parts.d = take(&mut pos, cb_n)?;
            }
        }
        Ok(parts)
    }

    fn rsa_spki(parts: &RsaParts) -> Vec<u8> {
        let alg = seq(&[oid("1.2.840.113549.1.1.1"), null()]);
        let key = seq(&[integer(&parts.n), integer(&parts.e)]);
        seq(&[alg, bitstring(&key)])
    }

    fn rsa_pkcs8(parts: &RsaParts) -> Vec<u8> {
        let alg = seq(&[oid("1.2.840.113549.1.1.1"), null()]);
        let mut priv_items = vec![
            integer(&[0]),
            integer(&parts.n),
            integer(&parts.e),
            integer(&parts.d),
            integer(&parts.p),
            integer(&parts.q),
            integer(&parts.dp),
            integer(&parts.dq),
            integer(&parts.qi),
        ];
        let inner = seq(&priv_items);
        priv_items.clear();
        seq(&[integer(&[0]), alg, octet(&inner)])
    }

    fn rsa_der_parts(der: &[u8], private: bool) -> Result<RsaParts, String> {
        let outer = parse_der(der)?;
        if private {
            if outer.len() < 3 || outer[0].0 != 0x02 {
                return Err("not a PKCS#8 RSA private key".into());
            }
            let inner = parse_der(&outer[2].1)?;
            if inner.len() < 9 {
                return Err("truncated RSA private key".into());
            }
            Ok(RsaParts {
                n: strip_zeros(&inner[1].1).to_vec(),
                e: strip_zeros(&inner[2].1).to_vec(),
                d: strip_zeros(&inner[3].1).to_vec(),
                p: strip_zeros(&inner[4].1).to_vec(),
                q: strip_zeros(&inner[5].1).to_vec(),
                dp: strip_zeros(&inner[6].1).to_vec(),
                dq: strip_zeros(&inner[7].1).to_vec(),
                qi: strip_zeros(&inner[8].1).to_vec(),
            })
        } else {
            if outer.len() < 2 || outer[1].0 != 0x03 {
                return Err("not an SPKI RSA public key".into());
            }
            let payload = &outer[1].1;
            if payload.is_empty() || payload[0] != 0 {
                return Err("bad SPKI BIT STRING".into());
            }
            let inner = parse_der(&payload[1..])?;
            if inner.len() < 2 {
                return Err("truncated RSA public key".into());
            }
            Ok(RsaParts {
                n: strip_zeros(&inner[0].1).to_vec(),
                e: strip_zeros(&inner[1].1).to_vec(),
                d: vec![],
                p: vec![],
                q: vec![],
                dp: vec![],
                dq: vec![],
                qi: vec![],
            })
        }
    }

    fn curve_info(name: &str) -> Result<(&'static str, &'static str, &'static str, usize), String> {
        Ok(match name {
            "P-256" => ("ECDSA_P256", "ECDH_P256", "1.2.840.10045.3.1.7", 32),
            "P-384" => ("ECDSA_P384", "ECDH_P384", "1.3.132.0.34", 48),
            "P-521" => ("ECDSA_P521", "ECDH_P521", "1.3.132.0.35", 66),
            other => return Err(format!("unsupported curve {other}")),
        })
    }

    fn curve_from_oid(o: &[u8]) -> Result<&'static str, String> {
        // Compare the OID content bytes.
        let p256 = oid("1.2.840.10045.3.1.7");
        let p384 = oid("1.3.132.0.34");
        let p521 = oid("1.3.132.0.35");
        let body = |v: &Vec<u8>| v[2..].to_vec();
        let want = body(&p256);
        if o == want.as_slice() {
            return Ok("P-256");
        }
        let want = body(&p384);
        if o == want.as_slice() {
            return Ok("P-384");
        }
        let want = body(&p521);
        if o == want.as_slice() {
            return Ok("P-521");
        }
        Err("unsupported EC curve OID".into())
    }

    struct EcParts {
        curve: &'static str,
        x: Vec<u8>,
        y: Vec<u8>,
        d: Vec<u8>,
    }

    fn ec_blob(p: &EcParts, private: bool, ecdh: bool) -> Vec<u8> {
        let (_, _, _, cb) = curve_info(p.curve).expect("known curve");
        let magic = match (ecdh, private) {
            (true, true) => ECDH_PRIVATE_MAGIC,
            (true, false) => ECDH_PUBLIC_MAGIC,
            (false, true) => ECDSA_PRIVATE_MAGIC,
            (false, false) => ECDSA_PUBLIC_MAGIC,
        };
        let mut out = Vec::new();
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(cb as u32).to_le_bytes());
        let pad = |v: &[u8]| -> Vec<u8> {
            let mut b = vec![0u8; cb.saturating_sub(v.len())];
            b.extend_from_slice(v);
            b
        };
        out.extend(pad(&p.x));
        out.extend(pad(&p.y));
        if private {
            out.extend(pad(&p.d));
        }
        out
    }

    fn parse_ec_blob(blob: &[u8], private: bool) -> Result<EcParts, String> {
        if blob.len() < 8 {
            return Err("truncated EC key blob".into());
        }
        let magic = u32::from_le_bytes(blob[0..4].try_into().unwrap());
        let expected = if private {
            [ECDSA_PRIVATE_MAGIC, ECDH_PRIVATE_MAGIC]
        } else {
            [ECDSA_PUBLIC_MAGIC, ECDH_PUBLIC_MAGIC]
        };
        if !expected.contains(&magic) {
            return Err("unexpected EC key blob magic".into());
        }
        let cb = u32::from_le_bytes(blob[4..8].try_into().unwrap()) as usize;
        let curve = match cb {
            32 => "P-256",
            48 => "P-384",
            66 => "P-521",
            _ => return Err("unsupported EC key size".into()),
        };
        if blob.len() < 8 + 2 * cb + if private { cb } else { 0 } {
            return Err("truncated EC key blob body".into());
        }
        let mut pos = 8;
        let take = |pos: &mut usize| -> Vec<u8> {
            let v = blob[*pos..*pos + cb].to_vec();
            *pos += cb;
            v
        };
        let x = take(&mut pos);
        let y = take(&mut pos);
        let d = if private { take(&mut pos) } else { vec![] };
        Ok(EcParts { curve, x, y, d })
    }

    fn ec_spki(p: &EcParts) -> Vec<u8> {
        let (_, _, oid_s, _) = curve_info(p.curve).expect("known curve");
        let alg = seq(&[oid("1.2.840.10045.2.1"), oid(oid_s)]);
        let mut point = vec![0x04u8];
        point.extend_from_slice(&p.x);
        point.extend_from_slice(&p.y);
        seq(&[alg, bitstring(&point)])
    }

    fn ec_pkcs8(p: &EcParts) -> Vec<u8> {
        let (_, _, oid_s, _) = curve_info(p.curve).expect("known curve");
        let alg = seq(&[oid("1.2.840.10045.2.1"), oid(oid_s)]);
        let mut point = vec![0x04u8];
        point.extend_from_slice(&p.x);
        point.extend_from_slice(&p.y);
        let inner = seq(&[
            integer(&[1]),
            octet(&p.d),
            tagged(0, &oid(oid_s)),
            tagged(1, &bitstring(&point)),
        ]);
        seq(&[integer(&[0]), alg, octet(&inner)])
    }

    fn ec_der_parts(der: &[u8], private: bool) -> Result<EcParts, String> {
        if private {
            let outer = parse_der(der)?;
            if outer.len() < 3 {
                return Err("not a PKCS#8 EC private key".into());
            }
            let alg = items(&outer[1].1)?;
            let curve = curve_from_oid(&alg.get(1).ok_or("no EC curve")?.1)?;
            let inner = parse_der(&outer[2].1)?;
            let mut d = Vec::new();
            let mut point_src: Option<Vec<u8>> = None;
            for (tag, body) in &inner {
                if *tag == 0x04 && d.is_empty() {
                    d = strip_zeros(body).to_vec();
                } else if *tag == 0xa1 {
                    let (t, bits, _) = read_tlv(body)?;
                    if t != 0x03 {
                        return Err("bad EC public key in PKCS#8".into());
                    }
                    point_src = Some(bits.get(1..).unwrap_or(&[]).to_vec());
                }
            }
            let point = point_src.ok_or("EC private key without a public key")?;
            let (cb, _, _, _) = (curve_info(curve)?.3, 0, 0, 0);
            if point.len() != 1 + 2 * cb || point[0] != 4 {
                return Err("unsupported EC point encoding".into());
            }
            Ok(EcParts {
                curve,
                x: point[1..1 + cb].to_vec(),
                y: point[1 + cb..].to_vec(),
                d,
            })
        } else {
            let outer = parse_der(der)?;
            if outer.len() < 2 || outer[1].0 != 0x03 {
                return Err("not an SPKI EC public key".into());
            }
            let alg = items(&outer[0].1)?;
            let curve = curve_from_oid(&alg.get(1).ok_or("no EC curve")?.1)?;
            let cb = curve_info(curve)?.3;
            let payload = &outer[1].1;
            let point = payload.get(1..).unwrap_or(&[]);
            if point.len() != 1 + 2 * cb || point[0] != 4 {
                return Err("unsupported EC point encoding".into());
            }
            Ok(EcParts {
                curve,
                x: point[1..1 + cb].to_vec(),
                y: point[1 + cb..].to_vec(),
                d: vec![],
            })
        }
    }

    // --- CNG handles ---------------------------------------------------------------
    struct Key(BCRYPT_KEY_HANDLE);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { BCryptDestroyKey(self.0) };
        }
    }

    fn import(alg: &super::Alg, blob: &[u8], private: bool, ecc: bool) -> Result<Key, String> {
        let blob_type = if ecc {
            if private {
                BCRYPT_ECCPRIVATE_BLOB
            } else {
                BCRYPT_ECCPUBLIC_BLOB
            }
        } else if private {
            BCRYPT_RSAPRIVATE_BLOB
        } else {
            BCRYPT_RSAPUBLIC_BLOB
        };
        let mut h: BCRYPT_KEY_HANDLE = core::ptr::null_mut();
        ok(
            unsafe {
                BCryptImportKeyPair(
                    alg.0,
                    core::ptr::null_mut(),
                    blob_type,
                    &mut h,
                    blob.as_ptr(),
                    blob.len() as u32,
                    0,
                )
            },
            "BCryptImportKeyPair",
        )?;
        Ok(Key(h))
    }

    fn export(
        h: BCRYPT_KEY_HANDLE,
        blob_type: windows_sys::core::PCWSTR,
    ) -> Result<Vec<u8>, String> {
        let mut len: u32 = 0;
        unsafe {
            BCryptExportKey(
                h,
                core::ptr::null_mut(),
                blob_type,
                core::ptr::null_mut(),
                0,
                &mut len,
                0,
            )
        };
        let mut out = vec![0u8; len as usize];
        ok(
            unsafe {
                BCryptExportKey(
                    h,
                    core::ptr::null_mut(),
                    blob_type,
                    out.as_mut_ptr(),
                    len,
                    &mut len,
                    0,
                )
            },
            "BCryptExportKey",
        )?;
        out.truncate(len as usize);
        Ok(out)
    }

    pub(crate) fn rsa_generate(bits: u32) -> Result<(Vec<u8>, Vec<u8>), String> {
        let alg = open_alg("RSA", false)?;
        let mut h: BCRYPT_KEY_HANDLE = core::ptr::null_mut();
        ok(
            unsafe { BCryptGenerateKeyPair(alg.0, &mut h, bits, 0) },
            "BCryptGenerateKeyPair",
        )?;
        let key = Key(h);
        ok(
            unsafe { BCryptFinalizeKeyPair(key.0, 0) },
            "BCryptFinalizeKeyPair",
        )?;
        let pub_blob = export(key.0, BCRYPT_RSAPUBLIC_BLOB)?;
        let full_name = wide("RSAFULLPRIVATEBLOB");
        let priv_blob = export(key.0, full_name.as_ptr())?;
        let pub_parts = parse_rsa_blob(&pub_blob, false)?;
        let priv_parts = parse_rsa_blob(&priv_blob, true)?;
        Ok((rsa_spki(&pub_parts), rsa_pkcs8(&priv_parts)))
    }

    pub(crate) fn ec_generate(curve: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
        let (ecdsa_name, _, _, _) = curve_info(curve)?;
        let alg = open_alg(ecdsa_name, false)?;
        let (bits, _, _, _) = (curve_info(curve)?.3 * 8, 0, 0, 0);
        let mut h: BCRYPT_KEY_HANDLE = core::ptr::null_mut();
        ok(
            unsafe { BCryptGenerateKeyPair(alg.0, &mut h, bits as u32, 0) },
            "BCryptGenerateKeyPair",
        )?;
        let key = Key(h);
        ok(
            unsafe { BCryptFinalizeKeyPair(key.0, 0) },
            "BCryptFinalizeKeyPair",
        )?;
        let pub_blob = export(key.0, BCRYPT_ECCPUBLIC_BLOB)?;
        let priv_blob = export(key.0, BCRYPT_ECCPRIVATE_BLOB)?;
        let pub_parts = parse_ec_blob(&pub_blob, false)?;
        let priv_parts = parse_ec_blob(&priv_blob, true)?;
        Ok((ec_spki(&pub_parts), ec_pkcs8(&priv_parts)))
    }

    fn hash_alg(name: &str) -> Result<&'static str, String> {
        Ok(match name {
            "SHA-1" => "SHA1",
            "SHA-256" => "SHA256",
            "SHA-384" => "SHA384",
            "SHA-512" => "SHA512",
            other => return Err(format!("unsupported hash {other}")),
        })
    }

    pub(crate) fn rsa_sign(
        der: &[u8],
        hash_name: &str,
        hash: &[u8],
        pss: bool,
        salt_len: u32,
    ) -> Result<Vec<u8>, String> {
        let parts = rsa_der_parts(der, true)?;
        let alg = open_alg("RSA", false)?;
        let key = import(&alg, &rsa_blob(&parts, true), true, false)?;
        let alg_id = wide(hash_alg(hash_name)?);
        let mut sig_len: u32 = 0;
        let padding: BCRYPT_PSS_PADDING_INFO = BCRYPT_PSS_PADDING_INFO {
            pszAlgId: alg_id.as_ptr(),
            cbSalt: salt_len,
        };
        let pkcs1: BCRYPT_PKCS1_PADDING_INFO = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: alg_id.as_ptr(),
        };
        let (info, flags) = if pss {
            (
                (&padding as *const BCRYPT_PSS_PADDING_INFO).cast(),
                BCRYPT_PAD_PSS,
            )
        } else {
            (
                (&pkcs1 as *const BCRYPT_PKCS1_PADDING_INFO).cast(),
                BCRYPT_PAD_PKCS1,
            )
        };
        ok(
            unsafe {
                BCryptSignHash(
                    key.0,
                    info,
                    hash.as_ptr(),
                    hash.len() as u32,
                    core::ptr::null_mut(),
                    0,
                    &mut sig_len,
                    flags,
                )
            },
            "BCryptSignHash(size)",
        )?;
        let mut sig = vec![0u8; sig_len as usize];
        ok(
            unsafe {
                BCryptSignHash(
                    key.0,
                    info,
                    hash.as_ptr(),
                    hash.len() as u32,
                    sig.as_mut_ptr(),
                    sig_len,
                    &mut sig_len,
                    flags,
                )
            },
            "BCryptSignHash",
        )?;
        sig.truncate(sig_len as usize);
        Ok(sig)
    }

    pub(crate) fn rsa_verify(
        der: &[u8],
        hash_name: &str,
        hash: &[u8],
        sig: &[u8],
        pss: bool,
        salt_len: u32,
    ) -> Result<bool, String> {
        let parts = rsa_der_parts(der, false)?;
        let alg = open_alg("RSA", false)?;
        let key = import(&alg, &rsa_blob(&parts, false), false, false)?;
        let alg_id = wide(hash_alg(hash_name)?);
        let padding: BCRYPT_PSS_PADDING_INFO = BCRYPT_PSS_PADDING_INFO {
            pszAlgId: alg_id.as_ptr(),
            cbSalt: salt_len,
        };
        let pkcs1: BCRYPT_PKCS1_PADDING_INFO = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: alg_id.as_ptr(),
        };
        let (info, flags) = if pss {
            (
                (&padding as *const BCRYPT_PSS_PADDING_INFO).cast(),
                BCRYPT_PAD_PSS,
            )
        } else {
            (
                (&pkcs1 as *const BCRYPT_PKCS1_PADDING_INFO).cast(),
                BCRYPT_PAD_PKCS1,
            )
        };
        let status = unsafe {
            BCryptVerifySignature(
                key.0,
                info,
                hash.as_ptr(),
                hash.len() as u32,
                sig.as_ptr(),
                sig.len() as u32,
                flags,
            )
        };
        if status >= 0 { Ok(true) } else { Ok(false) }
    }

    pub(crate) fn rsa_oaep(
        der: &[u8],
        private: bool,
        hash_name: &str,
        label: &[u8],
        data: &[u8],
    ) -> Result<Vec<u8>, String> {
        let parts = rsa_der_parts(der, private)?;
        let alg = open_alg("RSA", false)?;
        let key = import(&alg, &rsa_blob(&parts, private), private, false)?;
        let hash = wide(hash_alg(hash_name)?);
        let info = BCRYPT_OAEP_PADDING_INFO {
            pszAlgId: hash.as_ptr(),
            pbLabel: if label.is_empty() {
                core::ptr::null_mut()
            } else {
                label.as_ptr() as *mut u8
            },
            cbLabel: label.len() as u32,
        };
        let f = if private {
            BCryptDecrypt
        } else {
            BCryptEncrypt
        };
        // RSA output is at most the modulus size (exactly that for encrypt).
        let mut out_len: u32 = parts.n.len() as u32;
        let mut out = vec![0u8; out_len as usize];
        ok(
            unsafe {
                f(
                    key.0,
                    data.as_ptr(),
                    data.len() as u32,
                    (&info as *const BCRYPT_OAEP_PADDING_INFO).cast(),
                    core::ptr::null_mut(),
                    0,
                    out.as_mut_ptr(),
                    out_len,
                    &mut out_len,
                    BCRYPT_PAD_OAEP,
                )
            },
            "BCryptEncrypt/Decrypt(OAEP)",
        )?;
        out.truncate(out_len as usize);
        Ok(out)
    }

    pub(crate) fn ec_sign(der: &[u8], hash: &[u8]) -> Result<Vec<u8>, String> {
        let parts = ec_der_parts(der, true)?;
        let (ecdsa, _, _, _) = curve_info(parts.curve)?;
        let alg = open_alg(ecdsa, false)?;
        let key = import(&alg, &ec_blob(&parts, true, false), true, true)?;
        let mut sig_len: u32 = 0;
        ok(
            unsafe {
                BCryptSignHash(
                    key.0,
                    core::ptr::null(),
                    hash.as_ptr(),
                    hash.len() as u32,
                    core::ptr::null_mut(),
                    0,
                    &mut sig_len,
                    0,
                )
            },
            "BCryptSignHash(ECDSA size)",
        )?;
        let mut sig = vec![0u8; sig_len as usize];
        ok(
            unsafe {
                BCryptSignHash(
                    key.0,
                    core::ptr::null(),
                    hash.as_ptr(),
                    hash.len() as u32,
                    sig.as_mut_ptr(),
                    sig_len,
                    &mut sig_len,
                    0,
                )
            },
            "BCryptSignHash(ECDSA)",
        )?;
        sig.truncate(sig_len as usize);
        Ok(sig)
    }

    pub(crate) fn ec_verify(der: &[u8], hash: &[u8], sig: &[u8]) -> Result<bool, String> {
        let parts = ec_der_parts(der, false)?;
        let (ecdsa, _, _, _) = curve_info(parts.curve)?;
        let alg = open_alg(ecdsa, false)?;
        let key = import(&alg, &ec_blob(&parts, false, false), false, true)?;
        let status = unsafe {
            BCryptVerifySignature(
                key.0,
                core::ptr::null(),
                hash.as_ptr(),
                hash.len() as u32,
                sig.as_ptr(),
                sig.len() as u32,
                0,
            )
        };
        Ok(status >= 0)
    }

    pub(crate) fn ecdh(priv_der: &[u8], pub_der: &[u8], len: usize) -> Result<Vec<u8>, String> {
        let priv_parts = ec_der_parts(priv_der, true)?;
        let pub_parts = ec_der_parts(pub_der, false)?;
        if priv_parts.curve != pub_parts.curve {
            return Err("the ECDH keys use different curves".into());
        }
        let (_, ecdh_name, _, _) = curve_info(priv_parts.curve)?;
        let alg = open_alg(ecdh_name, false)?;
        let priv_key = import(&alg, &ec_blob(&priv_parts, true, true), true, true)?;
        let pub_key = import(&alg, &ec_blob(&pub_parts, false, true), false, true)?;
        let mut secret: BCRYPT_SECRET_HANDLE = core::ptr::null_mut();
        ok(
            unsafe { BCryptSecretAgreement(priv_key.0, pub_key.0, &mut secret, 0) },
            "BCryptSecretAgreement",
        )?;
        struct Secret(BCRYPT_SECRET_HANDLE);
        impl Drop for Secret {
            fn drop(&mut self) {
                unsafe { BCryptDestroySecret(self.0) };
            }
        }
        let secret = Secret(secret);
        let mut out = vec![0u8; len.max(1)];
        let mut written: u32 = 0;
        ok(
            unsafe {
                BCryptDeriveKey(
                    secret.0,
                    BCRYPT_KDF_RAW_SECRET,
                    core::ptr::null(),
                    out.as_mut_ptr(),
                    out.len() as u32,
                    &mut written,
                    0,
                )
            },
            "BCryptDeriveKey",
        )?;
        out.truncate(written as usize);
        Ok(out)
    }

    // --- component export/import (for JWK in JS) --------------------------------
    pub(crate) fn rsa_parts(der: &[u8], private: bool) -> Result<Vec<Vec<u8>>, String> {
        let p = rsa_der_parts(der, private)?;
        let mut out = vec![p.n, p.e];
        if private {
            out.extend([p.d, p.p, p.q, p.dp, p.dq, p.qi]);
        }
        Ok(out)
    }

    pub(crate) fn rsa_from_parts(parts: &[Vec<u8>], private: bool) -> Result<Vec<u8>, String> {
        if private && parts.len() >= 8 {
            let p = RsaParts {
                n: parts[0].clone(),
                e: parts[1].clone(),
                d: parts[2].clone(),
                p: parts[3].clone(),
                q: parts[4].clone(),
                dp: parts[5].clone(),
                dq: parts[6].clone(),
                qi: parts[7].clone(),
            };
            Ok(rsa_pkcs8(&p))
        } else if parts.len() >= 2 {
            let p = RsaParts {
                n: parts[0].clone(),
                e: parts[1].clone(),
                d: vec![],
                p: vec![],
                q: vec![],
                dp: vec![],
                dq: vec![],
                qi: vec![],
            };
            Ok(rsa_spki(&p))
        } else {
            Err("missing RSA key components".into())
        }
    }

    pub(crate) fn ec_parts(der: &[u8], private: bool) -> Result<Vec<Vec<u8>>, String> {
        let p = ec_der_parts(der, private)?;
        let mut out = vec![p.curve.as_bytes().to_vec(), p.x, p.y];
        if private {
            out.push(p.d);
        }
        Ok(out)
    }

    pub(crate) fn ec_from_parts(
        curve: &str,
        x: &[u8],
        y: &[u8],
        d: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        let cb = curve_info(curve)?.3;
        if x.len() != cb || y.len() != cb {
            return Err("EC coordinates do not match the curve size".into());
        }
        let parts = EcParts {
            curve: curve_info(curve)?.0,
            x: x.to_vec(),
            y: y.to_vec(),
            d: d.map(|v| v.to_vec()).unwrap_or_default(),
        };
        // `curve` in EcParts must be the WebCrypto name, not the provider.
        let mut parts = parts;
        parts.curve = match curve {
            "P-256" => "P-256",
            "P-384" => "P-384",
            "P-521" => "P-521",
            _ => return Err("unsupported curve".into()),
        };
        Ok(if d.is_some() {
            ec_pkcs8(&parts)
        } else {
            ec_spki(&parts)
        })
    }
}

pub(crate) use asym::{
    ec_from_parts, ec_generate, ec_parts, ec_sign, ec_verify, ecdh, rsa_from_parts, rsa_generate,
    rsa_oaep, rsa_parts, rsa_sign, rsa_verify,
};
