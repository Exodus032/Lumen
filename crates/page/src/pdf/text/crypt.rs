//! The standard security handler (revisions 2 to 6): RC4, AES-128 and
//! AES-256 with the user's or the owner's password, for reading strings and
//! streams and for writing the ones an update adds. The algorithms are old
//! file formats' and fixed by them; nothing here protects anything new.

use std::hash::{BuildHasher, Hasher};

use super::object::{Dict, Obj};

/// Longest password any revision uses (bytes).
const MAX_PASSWORD: usize = 127;

/// Fills passwords of revisions 2 to 4 up to 32 bytes.
const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// The `Identity` crypt filter.
    None,
    Rc4,
    Aes128,
    Aes256,
}

/// Why a file cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The password is not the user's nor the owner's.
    Password,
    /// Another security handler, or malformed.
    Unsupported,
}

/// An unlocked file's key and how it is used.
pub(super) struct Security {
    key: Box<[u8]>,
    strings: Method,
    streams: Method,
    /// `/EncryptMetadata false`: the XMP stream is readable.
    pub plain_metadata: bool,
    pub revision: usize,
}

/// The key of one indirect object.
#[derive(Clone, Copy)]
pub(super) struct ObjectKey<'a> {
    pub security: &'a Security,
    pub number: u32,
    pub generation: u32,
}

impl Security {
    /// Unlock with `password` (empty: most encrypted files only restrict
    /// what a viewer lets one do). `dict` is the resolved `/Encrypt` and
    /// `value` resolves its entries; `id` is the first file identifier.
    pub fn unlock(
        dict: &Dict,
        value: impl Fn(&Dict, &str) -> Obj,
        id: &[u8],
        password: &str,
    ) -> Result<Security, Refusal> {
        use Refusal::Unsupported;
        if !value(dict, "Filter").is_name("Standard") {
            return Err(Unsupported);
        }
        let number = |key: &str| value(dict, key).index();
        let version = number("V").unwrap_or(0);
        let revision = number("R").ok_or(Unsupported)?;
        let method = |key: &str| -> Result<Method, Refusal> {
            let name = value(dict, key);
            let Some(name) = name.name().filter(|n| *n != b"Identity") else {
                return Ok(Method::None);
            };
            let name = std::str::from_utf8(name).map_err(|_| Unsupported)?;
            let filters = value(dict, "CF");
            let filter = value(filters.dict().ok_or(Unsupported)?, name);
            let method = value(filter.dict().ok_or(Unsupported)?, "CFM");
            match method.name() {
                None | Some(b"None") => Ok(Method::None),
                Some(b"V2") => Ok(Method::Rc4),
                Some(b"AESV2") => Ok(Method::Aes128),
                Some(b"AESV3") => Ok(Method::Aes256),
                _ => Err(Unsupported),
            }
        };
        let (strings, streams) = match version {
            1 | 2 => (Method::Rc4, Method::Rc4),
            4 | 5 => (method("StrF")?, method("StmF")?),
            _ => return Err(Unsupported),
        };
        let plain_metadata = value(dict, "EncryptMetadata") == Obj::Bool(false);
        let text = |key: &str| -> Vec<u8> { value(dict, key).string().unwrap_or(&[]).to_vec() };
        let (owner, user) = (text("O"), text("U"));
        let key = match revision {
            2..=4 => {
                let length = match version {
                    1 => 5,
                    4 => 16,
                    _ => number("Length").unwrap_or(40).clamp(40, 128) / 8,
                };
                let permissions = value(dict, "P").num().unwrap_or(0.0) as i64 as u32;
                let old = Old {
                    revision,
                    length,
                    owner: owner.get(..32).ok_or(Unsupported)?,
                    user: user.get(..16).ok_or(Unsupported)?,
                    permissions,
                    id,
                    plain_metadata,
                };
                // Written by Windows programs in its code page, by others
                // in UTF-8.
                let latin = |p: &str| -> Option<Vec<u8>> {
                    let (bytes, _, lossy) = encoding_rs::WINDOWS_1252.encode(p);
                    (!lossy).then(|| bytes.into_owned())
                };
                let mut tries = vec![password.as_bytes().to_vec()];
                tries.extend(latin(password).filter(|b| b != password.as_bytes()));
                tries
                    .iter()
                    .find_map(|p| old.user_key(p).or_else(|| old.owner_key(p)))
                    .ok_or(Refusal::Password)?
            }
            5 | 6 => {
                let password = &password.as_bytes()[..password.len().min(MAX_PASSWORD)];
                let new = New {
                    six: revision == 6,
                    owner: owner.get(..48).ok_or(Unsupported)?,
                    user: user.get(..48).ok_or(Unsupported)?,
                };
                let (oe, ue) = (text("OE"), text("UE"));
                let (oe, ue) = (
                    oe.get(..32).ok_or(Unsupported)?,
                    ue.get(..32).ok_or(Unsupported)?,
                );
                new.file_key(password, oe, ue).ok_or(Refusal::Password)?
            }
            _ => return Err(Unsupported),
        };
        Ok(Security {
            key: key.into(),
            strings,
            streams,
            plain_metadata,
            revision,
        })
    }

    /// An `/Encrypt` dictionary for the same key that Windows' renderer
    /// takes and that the empty password opens: it knows AES-256 only as
    /// revision 5. For its eyes only, never for a saved file.
    pub fn as_revision_5(&self) -> Option<String> {
        let key: &[u8; 32] = (&*self.key).try_into().ok()?;
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // The empty password with fixed salts: there is no secret in it.
        let entry = |tail: &[u8]| {
            let mut check = sha256(&[b"validate", tail]).to_vec();
            check.extend_from_slice(b"validatekeysalt!");
            let wrap = sha256(&[b"keysalt!", tail]);
            let mut wrapped = *key;
            cbc_encrypt(&Aes::new(&wrap), &[0; 16], &mut wrapped);
            (check, wrapped)
        };
        let (user, user_key) = entry(b"");
        let (owner, owner_key) = entry(&user);
        let mut permissions = *b"\xFC\xFF\xFF\xFF\xFF\xFF\xFF\xFFTadb0000";
        if self.plain_metadata {
            permissions[8] = b'F';
        }
        Aes::new(key).encrypt(&mut permissions);
        let filter = |m: Method| match m {
            Method::None => "Identity",
            _ => "StdCF",
        };
        Some(format!(
            "<< /Filter /Standard /V 5 /R 5 /Length 256 /P -4 /EncryptMetadata {}
/CF << /StdCF << /AuthEvent /DocOpen /CFM /AESV3 /Length 32 >> >> /StmF /{} /StrF /{}
/U <{}> /UE <{}> /O <{}> /OE <{}> /Perms <{}> >>",
            !self.plain_metadata,
            filter(self.streams),
            filter(self.strings),
            hex(&user),
            hex(&user_key),
            hex(&owner),
            hex(&owner_key),
            hex(&permissions),
        ))
    }
}

impl ObjectKey<'_> {
    pub fn string(&self, data: Vec<u8>) -> Vec<u8> {
        self.decrypt(self.security.strings, data)
    }

    pub fn stream(&self, data: &[u8]) -> Vec<u8> {
        self.decrypt(self.security.streams, data.to_vec())
    }

    pub fn encrypt_string(&self, data: &[u8]) -> Vec<u8> {
        self.encrypt(self.security.strings, data)
    }

    pub fn encrypt_stream(&self, data: &[u8]) -> Vec<u8> {
        self.encrypt(self.security.streams, data)
    }

    fn key(&self, method: Method) -> Vec<u8> {
        let key = &self.security.key;
        if method == Method::Aes256 {
            return key.to_vec();
        }
        let (n, g) = (self.number.to_le_bytes(), self.generation.to_le_bytes());
        let salt: &[u8] = if method == Method::Aes128 {
            b"sAlT"
        } else {
            b""
        };
        let digest = md5(&[key, &n[..3], &g[..2], salt]);
        digest[..(key.len() + 5).min(16)].to_vec()
    }

    fn decrypt(&self, method: Method, mut data: Vec<u8>) -> Vec<u8> {
        match method {
            Method::None => {}
            Method::Rc4 => rc4(&self.key(method), &mut data),
            Method::Aes128 | Method::Aes256 => {
                let Some((iv, _)) = data.split_first_chunk::<16>() else {
                    return Vec::new();
                };
                let iv = *iv;
                data.drain(..16);
                data.truncate(data.len() / 16 * 16);
                cbc_decrypt(&Aes::new(&self.key(method)), &iv, &mut data);
                // The padding says how long it is; a damaged one is data.
                let pad = data.last().map_or(0, |&b| usize::from(b));
                if (1..=16).contains(&pad) {
                    data.truncate(data.len() - pad);
                }
            }
        }
        data
    }

    fn encrypt(&self, method: Method, data: &[u8]) -> Vec<u8> {
        match method {
            Method::None => data.to_vec(),
            Method::Rc4 => {
                let mut out = data.to_vec();
                rc4(&self.key(method), &mut out);
                out
            }
            Method::Aes128 | Method::Aes256 => {
                let iv = random_iv();
                let mut out = data.to_vec();
                let pad = 16 - data.len() % 16;
                out.resize(data.len() + pad, pad as u8);
                cbc_encrypt(&Aes::new(&self.key(method)), &iv, &mut out);
                out.splice(..0, iv);
                out
            }
        }
    }
}

/// 16 bytes that differ every time (the standard library's hash keys are
/// seeded by the system's generator).
fn random_iv() -> [u8; 16] {
    let mut seed = [0; 16];
    for half in seed.chunks_exact_mut(8) {
        let h = std::collections::hash_map::RandomState::new().build_hasher();
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    md5(&[&seed])
}

/// Revisions 2 to 4.
struct Old<'a> {
    revision: usize,
    length: usize,
    owner: &'a [u8],
    user: &'a [u8],
    permissions: u32,
    id: &'a [u8],
    plain_metadata: bool,
}

fn padded(password: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    let n = password.len().min(32);
    out[..n].copy_from_slice(&password[..n]);
    out[n..].copy_from_slice(&PAD[..32 - n]);
    out
}

impl Old<'_> {
    /// The file key if `password` is the user's.
    fn user_key(&self, password: &[u8]) -> Option<Vec<u8>> {
        let metadata: &[u8] = if self.revision >= 4 && self.plain_metadata {
            &[0xFF; 4]
        } else {
            &[]
        };
        let mut key = md5(&[
            &padded(password),
            self.owner,
            &self.permissions.to_le_bytes(),
            self.id,
            metadata,
        ]);
        if self.revision >= 3 {
            for _ in 0..50 {
                key = md5(&[&key[..self.length]]);
            }
        }
        let key = &key[..self.length];
        let ok = if self.revision == 2 {
            let mut check = PAD;
            rc4(key, &mut check);
            check[..16] == *self.user
        } else {
            let mut check = md5(&[&PAD, self.id]);
            for i in 0..20u8 {
                rc4(&key.iter().map(|b| b ^ i).collect::<Vec<_>>(), &mut check);
            }
            check == *self.user
        };
        ok.then(|| key.to_vec())
    }

    /// The file key if `password` is the owner's: it unlocks the user's.
    fn owner_key(&self, password: &[u8]) -> Option<Vec<u8>> {
        let mut key = md5(&[&padded(password)]);
        if self.revision >= 3 {
            for _ in 0..50 {
                key = md5(&[&key[..self.length]]);
            }
        }
        let key = &key[..self.length];
        let mut user = self.owner.to_vec();
        if self.revision == 2 {
            rc4(key, &mut user);
        } else {
            for i in (0..20u8).rev() {
                rc4(&key.iter().map(|b| b ^ i).collect::<Vec<_>>(), &mut user);
            }
        }
        self.user_key(&user)
    }
}

/// Revisions 5 and 6. The owner and user entries are a hash, the salt it is
/// made with and the salt of the key that wraps the file key.
struct New<'a> {
    six: bool,
    owner: &'a [u8],
    user: &'a [u8],
}

impl New<'_> {
    fn file_key(&self, password: &[u8], oe: &[u8], ue: &[u8]) -> Option<Vec<u8>> {
        let open = |entry: &[u8], wrapped: &[u8], tail: &[u8]| {
            if self.hash(password, &entry[32..40], tail) != entry[..32] {
                return None;
            }
            let wrap = self.hash(password, &entry[40..48], tail);
            let mut key = wrapped.to_vec();
            cbc_decrypt(&Aes::new(&wrap), &[0; 16], &mut key);
            Some(key)
        };
        open(self.user, ue, &[]).or_else(|| open(self.owner, oe, self.user))
    }

    fn hash(&self, password: &[u8], salt: &[u8], tail: &[u8]) -> [u8; 32] {
        let first = sha256(&[password, salt, tail]);
        if !self.six {
            return first;
        }
        // ISO 32000-2, algorithm 2.B.
        let mut k = first.to_vec();
        let mut round = 0;
        loop {
            let one = [password, &k, tail].concat();
            let mut e = one.repeat(64);
            let iv: [u8; 16] = k[16..32].try_into().expect("16 bytes");
            cbc_encrypt(&Aes::new(&k[..16]), &iv, &mut e);
            let sum: u32 = e[..16].iter().map(|&b| u32::from(b)).sum();
            k = match sum % 3 {
                0 => sha256(&[&e]).to_vec(),
                1 => sha512(&[&e], true),
                _ => sha512(&[&e], false),
            };
            round += 1;
            if round >= 64 && usize::from(e[e.len() - 1]) + 32 <= round {
                return k[..32].try_into().expect("32 bytes");
            }
        }
    }
}

// --- ciphers -------------------------------------------------------------------

pub(super) fn rc4(key: &[u8], data: &mut [u8]) {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, usize::from(j));
    }
    let (mut i, mut j) = (0u8, 0u8);
    for b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(usize::from(i), usize::from(j));
        *b ^= s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
    }
}

const fn double(b: u8) -> u8 {
    b << 1 ^ if b & 0x80 != 0 { 0x1B } else { 0 }
}

/// The S-box and its inverse.
const SBOX: ([u8; 256], [u8; 256]) = {
    let (mut s, mut inverse) = ([0u8; 256], [0u8; 256]);
    // `p` runs through the field by powers of 3, `q` by those of 1/3.
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p = p ^ double(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let v =
            q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        s[p as usize] = v;
        inverse[v as usize] = p;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    inverse[0x63] = 0;
    (s, inverse)
};

/// InvMixColumns of one byte in the first row (the others are rotations).
const UNMIX: [u32; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let x = i as u8;
        let (x2, x4, x8) = (double(x), double(double(x)), double(double(double(x))));
        t[i] = u32::from_be_bytes([x8 ^ x4 ^ x2, x8 ^ x, x8 ^ x4 ^ x, x8 ^ x2 ^ x]);
        i += 1;
    }
    t
};

/// An expanded AES key (16 or 32 bytes).
struct Aes(Vec<[u8; 16]>);

impl Aes {
    fn new(key: &[u8]) -> Aes {
        let n = key.len() / 4;
        let rounds = n + 6;
        let mut words: Vec<[u8; 4]> = key
            .chunks_exact(4)
            .map(|w| w.try_into().expect("4 bytes"))
            .collect();
        let mut constant = 1;
        for i in n..4 * (rounds + 1) {
            let mut w = words[i - 1];
            if i % n == 0 {
                w = [w[1], w[2], w[3], w[0]].map(|b| SBOX.0[usize::from(b)]);
                w[0] ^= constant;
                constant = double(constant);
            } else if n > 6 && i % n == 4 {
                w = w.map(|b| SBOX.0[usize::from(b)]);
            }
            let before = words[i - n];
            words.push(std::array::from_fn(|k| w[k] ^ before[k]));
        }
        let keys = words.chunks_exact(4).map(|k| {
            let mut out = [0; 16];
            out.copy_from_slice(k.as_flattened());
            out
        });
        Aes(keys.collect())
    }

    fn encrypt(&self, block: &mut [u8; 16]) {
        let last = self.0.len() - 1;
        xor(block, &self.0[0]);
        for (round, key) in self.0.iter().enumerate().skip(1) {
            // Substitute and shift the rows.
            let s: [u8; 16] =
                std::array::from_fn(|i| SBOX.0[usize::from(block[(i + 4 * (i % 4)) % 16])]);
            *block = s;
            if round != last {
                for c in block.as_chunks_mut::<4>().0 {
                    let all = c[0] ^ c[1] ^ c[2] ^ c[3];
                    let first = c[0];
                    for i in 0..4 {
                        let next = if i == 3 { first } else { c[i + 1] };
                        c[i] ^= all ^ double(c[i] ^ next);
                    }
                }
            }
            xor(block, key);
        }
    }

    fn decrypt(&self, block: &mut [u8; 16]) {
        let last = self.0.len() - 1;
        xor(block, &self.0[last]);
        for round in (0..last).rev() {
            let s: [u8; 16] =
                std::array::from_fn(|i| SBOX.1[usize::from(block[(i + 16 - 4 * (i % 4)) % 16])]);
            *block = s;
            xor(block, &self.0[round]);
            if round != 0 {
                for c in block.as_chunks_mut::<4>().0 {
                    let t = |i: usize| UNMIX[usize::from(c[i])].rotate_right(8 * i as u32);
                    *c = (t(0) ^ t(1) ^ t(2) ^ t(3)).to_be_bytes();
                }
            }
        }
    }
}

fn xor(a: &mut [u8; 16], b: &[u8; 16]) {
    for (a, b) in a.iter_mut().zip(b) {
        *a ^= b;
    }
}

/// Whole blocks of `data` (a shorter rest stays as it is).
fn cbc_encrypt(aes: &Aes, iv: &[u8; 16], data: &mut [u8]) {
    let mut last = *iv;
    for block in data.as_chunks_mut::<16>().0 {
        xor(block, &last);
        aes.encrypt(block);
        last = *block;
    }
}

fn cbc_decrypt(aes: &Aes, iv: &[u8; 16], data: &mut [u8]) {
    let mut last = *iv;
    for block in data.as_chunks_mut::<16>().0 {
        let own = *block;
        aes.decrypt(block);
        xor(block, &last);
        last = own;
    }
}

// --- hashes --------------------------------------------------------------------

/// `parts` one after the other with the padding of MD5 and SHA-2: whole
/// blocks of `block` bytes ending in the bit length (`length` bytes).
fn blocks(parts: &[&[u8]], block: usize, length: usize, little: bool) -> Vec<u8> {
    let mut data = parts.concat();
    let bits = data.len() as u64 * 8;
    data.push(0x80);
    let zeros = (2 * block - length - data.len() % block) % block;
    data.resize(data.len() + zeros + length - 8, 0);
    data.extend(if little {
        bits.to_le_bytes()
    } else {
        bits.to_be_bytes()
    });
    data
}

pub(super) fn md5(parts: &[&[u8]]) -> [u8; 16] {
    const SHIFTS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let constants: [u32; 64] =
        std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32);
    let mut h: [u32; 4] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
    for chunk in blocks(parts, 64, 8, true).as_chunks::<64>().0 {
        let w = |i: usize| u32::from_le_bytes(chunk[4 * i..4 * i + 4].try_into().expect("4 bytes"));
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => (b & c | !b & d, i),
                1 => (d & b | !d & c, (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), 7 * i % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(constants[i])
                .wrapping_add(w(g));
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_le_bytes());
    }
    out
}

/// The first 64 bits of the fractional parts of the cube roots of the first
/// 80 primes (SHA-256 uses the upper halves of the first 64).
const K: [u64; 80] = {
    let mut k = [0; 80];
    let (mut n, mut found) = (2u64, 0);
    while found < 80 {
        let mut d = 2;
        while d * d <= n && !n.is_multiple_of(d) {
            d += 1;
        }
        if d * d > n {
            k[found] = root_fraction(n, true);
            found += 1;
        }
        n += 1;
    }
    k
};

/// 64 bits of the fractional part of `n`'s cube (else square) root.
const fn root_fraction(n: u64, cube: bool) -> u64 {
    // The largest r with r³ ≤ n·2¹⁹² (r² ≤ n·2¹²⁸), bit by bit.
    let mut r = 0u128;
    let mut bit = 68;
    while bit > 0 {
        bit -= 1;
        let t = r | 1 << bit;
        if at_most(t, n, cube) {
            r = t;
        }
    }
    r as u64
}

/// Whether t³ ≤ n·2¹⁹² (t² ≤ n·2¹²⁸), in 32-bit limbs.
const fn at_most(t: u128, n: u64, cube: bool) -> bool {
    let limbs = [t as u32 as u64, (t >> 32) as u32 as u64, (t >> 64) as u64];
    let mut product = [0u64; 10];
    product[0] = 1;
    let mut times = if cube { 3 } else { 2 };
    while times > 0 {
        let mut next = [0u64; 10];
        let mut i = 0;
        while i < 3 {
            let (mut j, mut carry) = (0, 0);
            while i + j < 10 {
                let v = next[i + j] + limbs[i] * product[j] + carry;
                next[i + j] = v & 0xFFFF_FFFF;
                carry = v >> 32;
                j += 1;
            }
            i += 1;
        }
        product = next;
        times -= 1;
    }
    let whole = if cube { 6 } else { 4 };
    let mut i = 9;
    while i > whole {
        if product[i] != 0 {
            return false;
        }
        i -= 1;
    }
    // Primes are no powers: below n means at most n.
    product[whole] < n
}

/// The fractions of the square roots of the first 8 primes, and of the 8
/// after them (SHA-384).
const START: [[u64; 8]; 2] = {
    const PRIMES: [[u64; 8]; 2] = [
        [2, 3, 5, 7, 11, 13, 17, 19],
        [23, 29, 31, 37, 41, 43, 47, 53],
    ];
    let mut out = [[0; 8]; 2];
    let mut i = 0;
    while i < 16 {
        out[i / 8][i % 8] = root_fraction(PRIMES[i / 8][i % 8], false);
        i += 1;
    }
    out
};

/// One SHA-2 compression over words of either size.
macro_rules! sha2 {
    ($data:expr, $h:ident, $word:ty, $size:literal, $rounds:literal, $k:expr,
     $s0:expr, $s1:expr, $e0:expr, $e1:expr) => {
        for chunk in $data.chunks_exact(16 * $size) {
            let mut w = [0 as $word; $rounds];
            for (w, c) in w.iter_mut().zip(chunk.chunks_exact($size)) {
                *w = <$word>::from_be_bytes(c.try_into().expect("a word"));
            }
            for i in 16..$rounds {
                w[i] = w[i - 16]
                    .wrapping_add($s0(w[i - 15]))
                    .wrapping_add(w[i - 7])
                    .wrapping_add($s1(w[i - 2]));
            }
            let mut v = $h;
            for i in 0..$rounds {
                let [a, b, c, d, e, f, g, h] = v;
                let t = h
                    .wrapping_add($e1(e))
                    .wrapping_add(e & f ^ !e & g)
                    .wrapping_add($k(i))
                    .wrapping_add(w[i]);
                let u = $e0(a).wrapping_add(a & b ^ a & c ^ b & c);
                v = [t.wrapping_add(u), a, b, c, d.wrapping_add(t), e, f, g];
            }
            for (h, v) in $h.iter_mut().zip(v) {
                *h = h.wrapping_add(v);
            }
        }
    };
}

pub(super) fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h: [u32; 8] = START[0].map(|v| (v >> 32) as u32);
    let r = |x: u32, a, b, c| x.rotate_right(a) ^ x.rotate_right(b) ^ x.rotate_right(c);
    let data = blocks(parts, 64, 8, false);
    sha2!(
        data,
        h,
        u32,
        4,
        64,
        |i: usize| (K[i] >> 32) as u32,
        |x: u32| x.rotate_right(7) ^ x.rotate_right(18) ^ x >> 3,
        |x: u32| x.rotate_right(17) ^ x.rotate_right(19) ^ x >> 10,
        |x| r(x, 2, 13, 22),
        |x| r(x, 6, 11, 25)
    );
    let mut out = [0; 32];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_be_bytes());
    }
    out
}

/// SHA-512, or SHA-384 with `short`.
fn sha512(parts: &[&[u8]], short: bool) -> Vec<u8> {
    let mut h: [u64; 8] = START[usize::from(short)];
    let r = |x: u64, a, b, c| x.rotate_right(a) ^ x.rotate_right(b) ^ x.rotate_right(c);
    if short {
        // SHA-384 starts from the 9th to 16th prime.
        debug_assert_eq!(h[0] >> 56, 0xCB);
    }
    let data = blocks(parts, 128, 16, false);
    sha2!(
        data,
        h,
        u64,
        8,
        80,
        |i: usize| K[i],
        |x: u64| x.rotate_right(1) ^ x.rotate_right(8) ^ x >> 7,
        |x: u64| x.rotate_right(19) ^ x.rotate_right(61) ^ x >> 6,
        |x| r(x, 28, 34, 39),
        |x| r(x, 14, 18, 41)
    );
    h.iter()
        .take(if short { 6 } else { 8 })
        .flat_map(|v| v.to_be_bytes())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn hashes_match_their_published_vectors() {
        assert_eq!(
            hex(&md5(&[b"a", b"bc"])),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(hex(&md5(&[])), "d41d8cd98f00b204e9800998ecf8427e");
        // 62 bytes: the length needs a second block.
        assert_eq!(
            hex(&md5(&[
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
            ])),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        assert_eq!(
            hex(&sha256(&[b"abc"])),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(&[
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            ])),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            hex(&sha512(&[b"abc"], true)),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
             8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            hex(&sha512(&[b"abc"], false)),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn ciphers_match_their_published_vectors() {
        let mut data = b"Plaintext".to_vec();
        rc4(b"Key", &mut data);
        assert_eq!(hex(&data), "bbf316e8d940af0ad3");
        // FIPS 197, appendix C.
        let plain: [u8; 16] = std::array::from_fn(|i| i as u8 * 0x11);
        for (length, expected) in [
            (16, "69c4e0d86a7b0430d8cdb78070b4c55a"),
            (32, "8ea2b7ca516745bfeafc49904b496089"),
        ] {
            let key: Vec<u8> = (0..length).collect();
            let aes = Aes::new(&key);
            let mut block = plain;
            aes.encrypt(&mut block);
            assert_eq!(hex(&block), expected);
            aes.decrypt(&mut block);
            assert_eq!(block, plain);
        }
    }

    #[test]
    fn written_objects_read_back() {
        for (method, length) in [
            (Method::None, 16),
            (Method::Rc4, 5),
            (Method::Aes128, 16),
            (Method::Aes256, 32),
        ] {
            let security = Security {
                key: (0..length).collect(),
                strings: method,
                streams: method,
                plain_metadata: false,
                revision: 4,
            };
            let key = ObjectKey {
                security: &security,
                number: 70_000,
                generation: 1,
            };
            for text in [&b""[..], b"0123456789abcdef", b"short"] {
                assert_eq!(key.string(key.encrypt_string(text)), text);
                assert_eq!(key.stream(&key.encrypt_stream(text)), text);
            }
        }
    }
}
