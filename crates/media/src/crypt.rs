//! Common Encryption (ISO/IEC 23001-7) and WebM encryption of coded frames:
//! how a frame is encrypted, and decrypting it with the keys of the
//! element's `MediaKeys`.

use std::sync::Arc;

#[cfg(windows)]
use lumen_common::media::ContentKeys;

/// Decrypt a file that is encrypted as a whole: AES-128 in CBC mode, filled up
/// as in PKCS #7. `false`: it is no such file, or not with this key.
pub fn decrypt_file(key: &[u8; BLOCK], iv: [u8; BLOCK], data: &mut Vec<u8>) -> bool {
    #[cfg(windows)]
    {
        if data.is_empty() || !data.len().is_multiple_of(BLOCK) {
            return false;
        }
        let Some(aes) = crate::sys::aes::Aes::new(key) else {
            return false;
        };
        let chain = data.clone();
        if !aes.decrypt(data) {
            return false;
        }
        let before = iv.iter().chain(&chain);
        data.iter_mut().zip(before).for_each(|(b, c)| *b ^= c);
        let fill = usize::from(data[data.len() - 1]);
        if !(1..=BLOCK).contains(&fill) {
            return false;
        }
        data.truncate(data.len() - fill);
        true
    }
    #[cfg(not(windows))]
    {
        let _ = (key, iv, data);
        false
    }
}

const BLOCK: usize = 16;

/// The four protection schemes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// AES-CTR.
    Cenc,
    /// AES-CTR of a pattern of blocks.
    Cens,
    /// AES-CBC.
    Cbc1,
    /// AES-CBC of a pattern of blocks; every subsample begins with the IV.
    Cbcs,
}

impl Scheme {
    pub fn from_code(code: &[u8; 4]) -> Option<Scheme> {
        match code {
            b"cenc" => Some(Scheme::Cenc),
            b"cens" => Some(Scheme::Cens),
            b"cbc1" => Some(Scheme::Cbc1),
            b"cbcs" => Some(Scheme::Cbcs),
            _ => None,
        }
    }
}

/// A clear part of a frame and the protected one behind it, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subsample {
    pub clear: u32,
    pub protected: u32,
}

/// How one coded frame is encrypted.
#[derive(Clone, Debug, PartialEq)]
pub struct Crypt {
    pub scheme: Scheme,
    /// 16 bytes in MP4, any number in WebM.
    pub key_id: Arc<[u8]>,
    /// Shorter ones are filled up with zeros.
    pub iv: [u8; BLOCK],
    /// Encrypted and skipped blocks in turn; `(0, _)`: all are encrypted.
    pub pattern: (u8, u8),
    /// None: the whole frame is protected.
    pub subsamples: Vec<Subsample>,
}

impl Crypt {
    /// The encrypted byte ranges of a frame with `len` bytes, one list per
    /// subsample. `None`: the subsamples do not add up to the frame.
    fn protected(&self, len: usize) -> Option<Vec<(usize, usize)>> {
        if self.subsamples.is_empty() {
            return Some(vec![(0, len)]);
        }
        let mut at = 0usize;
        let mut out = Vec::with_capacity(self.subsamples.len());
        for part in &self.subsamples {
            let start = at.checked_add(part.clear as usize)?;
            at = start.checked_add(part.protected as usize)?;
            if at > len {
                return None;
            }
            if part.protected > 0 {
                out.push((start, at));
            }
        }
        (at == len).then_some(out)
    }

    /// Call `each` with the encrypted runs of `start..end`. Except with
    /// `cenc`, blocks that are not whole are clear.
    fn runs(&self, start: usize, end: usize, mut each: impl FnMut(usize, usize)) {
        if self.scheme == Scheme::Cenc {
            each(start, end);
            return;
        }
        let end = end - (end - start) % BLOCK;
        let (crypt, skip) = match self.scheme {
            Scheme::Cens | Scheme::Cbcs => self.pattern,
            Scheme::Cenc | Scheme::Cbc1 => (0, 0),
        };
        if crypt == 0 || skip == 0 {
            if start < end {
                each(start, end);
            }
            return;
        }
        let (crypt, skip) = (usize::from(crypt) * BLOCK, usize::from(skip) * BLOCK);
        let mut at = start;
        while at < end {
            // (A last group with fewer blocks is clear.)
            if end - at < crypt {
                break;
            }
            each(at, at + crypt);
            at += crypt + skip;
        }
    }
}

/// Counter blocks for `len` bytes from `iv` on: its last eight bytes count.
#[cfg(any(windows, test))]
fn counters(iv: &[u8; BLOCK], len: usize) -> Vec<u8> {
    let [_, _, _, _, _, _, _, _, low @ ..] = *iv;
    let first = u64::from_be_bytes(low);
    let mut out = Vec::with_capacity(len.next_multiple_of(BLOCK));
    for i in 0..len.div_ceil(BLOCK) as u64 {
        out.extend_from_slice(&iv[..8]);
        out.extend_from_slice(&first.wrapping_add(i).to_be_bytes());
    }
    out
}

/// Why a frame was not decrypted.
#[derive(Clone, Debug, PartialEq)]
pub enum CryptError {
    /// Nobody gave its key (yet).
    NoKey,
    Damaged(&'static str),
}

/// Decrypts the frames of one track.
#[cfg(windows)]
#[derive(Default)]
pub struct Decryptor {
    /// The last key, its id and the state of the keys it is from.
    current: Option<(Arc<[u8]>, u64, crate::sys::aes::Aes)>,
    /// The encrypted bytes of a frame that has clear ones too.
    joined: Vec<u8>,
    /// Counter blocks, or the encrypted text in front of each block.
    chain: Vec<u8>,
}

#[cfg(windows)]
impl Decryptor {
    fn key(&mut self, keys: &ContentKeys, id: &Arc<[u8]>) -> Result<(), CryptError> {
        let changes = keys.changes();
        if let Some((current, at, _)) = &self.current
            && *at == changes
            && current == id
        {
            return Ok(());
        }
        let key = keys.get(id).ok_or(CryptError::NoKey)?;
        let aes = crate::sys::aes::Aes::new(&key).ok_or(CryptError::Damaged("no AES"))?;
        self.current = Some((id.clone(), changes, aes));
        Ok(())
    }

    /// Decrypt `data` in place.
    pub fn decrypt(
        &mut self,
        keys: &ContentKeys,
        crypt: &Crypt,
        data: &mut [u8],
    ) -> Result<(), CryptError> {
        self.key(keys, &crypt.key_id)?;
        let parts = crypt
            .protected(data.len())
            .ok_or(CryptError::Damaged("subsamples do not match the frame"))?;
        if crypt.scheme == Scheme::Cbcs {
            for (start, end) in parts {
                self.decrypt_runs(crypt, data, &[(start, end)])?;
            }
            Ok(())
        } else {
            self.decrypt_runs(crypt, data, &parts)
        }
    }

    /// Decrypt the encrypted runs of `parts` as one text.
    fn decrypt_runs(
        &mut self,
        crypt: &Crypt,
        data: &mut [u8],
        parts: &[(usize, usize)],
    ) -> Result<(), CryptError> {
        let mut runs = Vec::new();
        for &(start, end) in parts {
            crypt.runs(start, end, |from, to| runs.push((from, to)));
        }
        let mut joined = std::mem::take(&mut self.joined);
        let result = match *runs {
            [] => Ok(()),
            [(from, to)] => self.decrypt_text(crypt, &mut data[from..to]),
            _ => {
                joined.clear();
                for &(from, to) in &runs {
                    joined.extend_from_slice(&data[from..to]);
                }
                let result = self.decrypt_text(crypt, &mut joined);
                let mut at = 0;
                for &(from, to) in &runs {
                    data[from..to].copy_from_slice(&joined[at..at + to - from]);
                    at += to - from;
                }
                result
            }
        };
        self.joined = joined;
        result
    }

    fn decrypt_text(&mut self, crypt: &Crypt, text: &mut [u8]) -> Result<(), CryptError> {
        let failed = CryptError::Damaged("AES failed");
        let Some((_, _, aes)) = &self.current else {
            return Err(CryptError::NoKey);
        };
        match crypt.scheme {
            Scheme::Cenc | Scheme::Cens => {
                self.chain = counters(&crypt.iv, text.len());
                if !aes.encrypt(&mut self.chain) {
                    return Err(failed);
                }
            }
            Scheme::Cbc1 | Scheme::Cbcs => {
                // (Runs have whole blocks but for a damaged `cbc1` subsample.)
                if !text.len().is_multiple_of(BLOCK) {
                    return Err(CryptError::Damaged("blocks that are not whole"));
                }
                self.chain.clear();
                self.chain.extend_from_slice(&crypt.iv);
                self.chain.extend_from_slice(&text[..text.len() - BLOCK]);
                if !aes.decrypt(text) {
                    return Err(failed);
                }
            }
        }
        for (byte, chained) in text.iter_mut().zip(&self.chain) {
            *byte ^= chained;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made with `openssl enc -aes-128-cbc`.
    #[test]
    #[cfg(windows)]
    fn whole_files() {
        let secret = "02f1afbd8373b1ba7a1268a85696accf2d6ca927b11a4dfdd6995f21d96b10ed";
        let secret: Vec<u8> = (0..32)
            .map(|i| u8::from_str_radix(&secret[2 * i..][..2], 16).unwrap())
            .collect();
        let iv = 9u128.to_be_bytes();
        let mut data = secret.clone();
        assert!(decrypt_file(b"sixteen byte key", iv, &mut data));
        assert_eq!(data, b"a part of a film");
        assert!(!decrypt_file(b"sixteen byte kex", iv, &mut secret.clone()));
        assert!(!decrypt_file(
            b"sixteen byte key",
            iv,
            &mut secret[..20].to_vec()
        ));
    }

    fn crypt(scheme: Scheme, pattern: (u8, u8), subsamples: &[(u32, u32)]) -> Crypt {
        Crypt {
            scheme,
            key_id: vec![1; 16].into(),
            iv: [7; 16],
            pattern,
            subsamples: subsamples
                .iter()
                .map(|&(clear, protected)| Subsample { clear, protected })
                .collect(),
        }
    }

    fn runs(crypt: &Crypt, len: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (start, end) in crypt.protected(len).expect("fits") {
            crypt.runs(start, end, |a, b| out.push((a, b)));
        }
        out
    }

    #[test]
    fn schemes_encrypt_their_blocks() {
        assert_eq!(runs(&crypt(Scheme::Cenc, (0, 0), &[]), 35), [(0, 35)]);
        assert_eq!(runs(&crypt(Scheme::Cbc1, (0, 0), &[]), 35), [(0, 32)]);
        assert_eq!(runs(&crypt(Scheme::Cbcs, (0, 0), &[]), 15), []);
        let film = crypt(Scheme::Cbcs, (1, 9), &[(10, 350), (4, 0), (6, 40)]);
        assert_eq!(
            runs(&film, 410),
            [(10, 26), (170, 186), (330, 346), (370, 386)]
        );
        // Two of three blocks: a last group of one is clear.
        let part = crypt(Scheme::Cens, (2, 1), &[(0, 64)]);
        assert_eq!(runs(&part, 64), [(0, 32)]);
    }

    #[test]
    fn subsamples_must_add_up() {
        let film = crypt(Scheme::Cenc, (0, 0), &[(10, 20)]);
        assert!(film.protected(29).is_none());
        assert!(film.protected(31).is_none());
        let wild = crypt(Scheme::Cenc, (0, 0), &[(u32::MAX, u32::MAX); 3]);
        assert!(wild.protected(31).is_none());
    }

    #[test]
    fn only_the_low_half_of_the_iv_counts() {
        let blocks = counters(&[0xFF; 16], 17);
        assert_eq!(blocks[..16], [0xFF; 16]);
        assert_eq!(blocks[16..], [[0xFF; 8], [0; 8]].concat());
    }

    /// NIST SP 800-38A, F.5.1 and F.2.2.
    #[cfg(windows)]
    #[test]
    fn standard_vectors_decrypt() {
        fn hex(text: &str) -> Vec<u8> {
            let digits = text.as_bytes().chunks(2);
            digits
                .map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap())
                .collect()
        }
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let plain = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let keys = ContentKeys::default();
        keys.insert(1, &[1; 16], key);
        let mut decryptor = Decryptor::default();
        for (scheme, iv, text) in [
            (
                Scheme::Cenc,
                "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
                "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff",
            ),
            (
                Scheme::Cbc1,
                "000102030405060708090a0b0c0d0e0f",
                "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2",
            ),
        ] {
            let sample = Crypt {
                iv: hex(iv).try_into().unwrap(),
                ..crypt(scheme, (0, 0), &[(3, 16), (1, 16)])
            };
            let text = hex(text);
            let mut data = [&[9, 9, 9][..], &text[..16], &[9], &text[16..]].concat();
            decryptor
                .decrypt(&keys, &sample, &mut data)
                .expect("decrypts");
            assert_eq!(
                data,
                [&[9, 9, 9][..], &plain[..16], &[9], &plain[16..]].concat()
            );
        }
        keys.close(1);
        let sample = crypt(Scheme::Cenc, (0, 0), &[]);
        let result = decryptor.decrypt(&keys, &sample, &mut [0; 4]);
        assert_eq!(result, Err(CryptError::NoKey));
    }
}
