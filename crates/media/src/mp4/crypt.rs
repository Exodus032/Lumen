//! Common Encryption boxes: `sinf` of a sample entry (`schm`, `tenc`), the
//! sample groups with other keys (`sgpd`, `sbgp`) and what single samples
//! need (`senc`, or `saiz` and `saio`).

use std::collections::HashMap;
use std::sync::Arc;

use super::boxes::{self, Reader};
use crate::crypt::{Crypt, Scheme, Subsample};

/// A `tenc` box or `seig` group: how the samples it is for are encrypted.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyInfo {
    /// `false`: they are not.
    pub protected: bool,
    pub key_id: Arc<[u8]>,
    /// Bytes of a sample's own IV; 0: all have this one.
    iv_size: u8,
    constant_iv: [u8; 16],
    pattern: (u8, u8),
}

impl KeyInfo {
    /// The common part: a reserved byte, the pattern, the flag, IV size, key
    /// id and constant IV.
    fn parse(body: &[u8], patterns: bool) -> Option<KeyInfo> {
        let mut r = Reader::new(body);
        r.skip(1)?;
        let pattern = r.u8()?;
        let protected = r.u8()?;
        let iv_size = r.u8()?;
        let key_id: Arc<[u8]> = body.get(r.pos..r.pos + 16)?.into();
        r.skip(16)?;
        let mut constant_iv = [0; 16];
        let flag = protected == 1;
        if protected > 1 || !matches!(iv_size, 0 | 8 | 16) {
            return None;
        }
        if flag && iv_size == 0 {
            let len = usize::from(r.u8()?);
            if len != 8 && len != 16 {
                return None;
            }
            constant_iv[..len].copy_from_slice(body.get(r.pos..r.pos + len)?);
        }
        Some(KeyInfo {
            protected: flag,
            key_id,
            iv_size,
            constant_iv,
            pattern: if patterns {
                (pattern >> 4, pattern & 15)
            } else {
                (0, 0)
            },
        })
    }

    /// The encryption of one sample, from its entry of the auxiliary data
    /// (IV and subsamples).
    fn crypt(&self, scheme: Scheme, aux: &[u8]) -> Option<Crypt> {
        let (mut iv, own) = (self.constant_iv, usize::from(self.iv_size));
        if own > 0 {
            iv = [0; 16];
            iv[..own].copy_from_slice(aux.get(..own)?);
        }
        let mut r = Reader::new(aux.get(own..)?);
        Some(Crypt {
            scheme,
            key_id: self.key_id.clone(),
            iv,
            pattern: self.pattern,
            subsamples: if r.remaining() > 0 {
                read_subsamples(&mut r)?
            } else {
                Vec::new()
            },
        })
    }
}

fn read_subsamples(r: &mut Reader<'_>) -> Option<Vec<Subsample>> {
    let count = usize::from(r.u16()?);
    if r.remaining() < count * 6 {
        return None;
    }
    (0..count)
        .map(|_| {
            Some(Subsample {
                clear: r.u16()?.into(),
                protected: r.u32()?,
            })
        })
        .collect()
}

/// The encryption of one sample entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Protection {
    pub scheme: Scheme,
    pub info: KeyInfo,
}

/// The encryption of a track.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackCrypt {
    /// One per sample entry; `None`: a clear one.
    pub entries: Vec<Option<Protection>>,
    /// The groups its `sgpd` box describes.
    pub groups: Vec<KeyInfo>,
}

impl TrackCrypt {
    /// The encryption of the samples of sample entry `index` (from 1 on), as
    /// long as no group says otherwise.
    pub fn entry(&self, index: u32) -> Option<&Protection> {
        let index = (index as usize).checked_sub(1)?;
        self.entries.get(index)?.as_ref()
    }

    /// Whether the track needs keys (Chrome: what its first encrypted entry
    /// says).
    pub fn encrypted(&self) -> bool {
        self.entries.iter().flatten().any(|p| p.info.protected)
    }
}

/// An `encv` or `enca` sample entry: its real format and encryption, from the
/// first `sinf` box with a known scheme among `children` (the boxes behind
/// the entry's fixed fields).
pub fn parse_sinf(children: &[u8]) -> Result<([u8; 4], Protection), String> {
    for (header, sinf) in boxes::children(children, 0, children.len()) {
        if &header.kind != b"sinf" {
            continue;
        }
        let child = |name| boxes::child(sinf, 0, sinf.len(), name);
        let code = |body: Option<&[u8]>, at: usize| -> Option<[u8; 4]> {
            body?.get(at..at + 4)?.try_into().ok()
        };
        let format = code(child(b"frma"), 0).ok_or("sinf without frma")?;
        let Some(scheme) = code(child(b"schm"), 4).and_then(|c| Scheme::from_code(&c)) else {
            continue;
        };
        let info = child(b"schi")
            .and_then(|schi| boxes::child(schi, 0, schi.len(), b"tenc"))
            .and_then(|tenc| {
                // (Version 0 has a reserved byte instead of the pattern.)
                KeyInfo::parse(tenc.get(4..)?, *tenc.first()? > 0)
            })
            .ok_or("bad tenc")?;
        return Ok((format, Protection { scheme, info }));
    }
    Err("unsupported protection scheme".to_owned())
}

/// The `seig` groups of an `sgpd` box; `None`: it is about something else.
pub fn parse_sgpd(body: &[u8]) -> Result<Option<Vec<KeyInfo>>, String> {
    let read = || {
        let mut r = Reader::new(body);
        let version = r.u8()?;
        r.skip(3)?;
        if &r.u32()?.to_be_bytes() != b"seig" {
            return Some(None);
        }
        // (Version 0 is deprecated: nothing says how long an entry is.)
        let length = if version >= 1 { r.u32()? } else { return None };
        if version >= 2 {
            r.skip(4)?;
        }
        let count = r.u32()?;
        let mut groups = Vec::new();
        for _ in 0..count {
            let len = if length > 0 { length } else { r.u32()? } as usize;
            let entry = body.get(r.pos..r.pos.checked_add(len)?)?;
            r.skip(len)?;
            groups.push(KeyInfo::parse(entry, true)?);
        }
        Some(Some(groups))
    };
    read().ok_or_else(|| "bad sgpd".to_owned())
}

/// The runs of a `seig` `sbgp` box: samples and their group. Indexes above
/// 0x10000 name the groups of the fragment, 0 none.
pub fn parse_sbgp(body: &[u8]) -> Result<Option<Vec<(u32, u32)>>, String> {
    let read = || {
        let mut r = Reader::new(body);
        let version = r.u8()?;
        r.skip(3)?;
        if &r.u32()?.to_be_bytes() != b"seig" {
            return Some(None);
        }
        if version == 1 {
            r.skip(4)?;
        }
        let count = r.u32()? as usize;
        if r.remaining() < count.checked_mul(8)? {
            return None;
        }
        let runs = (0..count).map(|_| Some((r.u32()?, r.u32()?)));
        Some(Some(runs.collect::<Option<Vec<_>>>()?))
    };
    read().ok_or_else(|| "bad sbgp".to_owned())
}

/// The group index of each sample in turn.
struct Runs<'a> {
    runs: std::slice::Iter<'a, (u32, u32)>,
    left: u32,
    group: u32,
}

impl Runs<'_> {
    fn next(&mut self) -> u32 {
        while self.left == 0 {
            let Some(&(count, group)) = self.runs.next() else {
                return 0;
            };
            (self.left, self.group) = (count, group);
        }
        self.left -= 1;
        self.group
    }
}

/// How the samples of a fragment, or of a whole track, are encrypted. (Few
/// bytes each: a film has hundreds of thousands.)
#[derive(Clone, Debug)]
pub struct CryptTable {
    keys: Vec<Protection>,
    samples: Vec<Aux>,
    /// What the entries point into; `None`: the file.
    data: Option<Arc<[u8]>>,
}

/// The auxiliary data of one sample.
#[derive(Clone, Copy, Debug)]
struct Aux {
    at: u64,
    len: u32,
    /// Its key's number in the table, from 1 on; 0: a clear sample.
    key: u32,
}

/// What [`CryptTable::look`] knows.
pub enum Look<'a> {
    Clear,
    Known(Crypt),
    /// It takes these bytes of the file ([`with_aux`]).
    Aux {
        protection: &'a Protection,
        at: u64,
        len: usize,
    },
}

/// The encryption of a sample that has this auxiliary data.
pub fn with_aux(protection: &Protection, aux: &[u8]) -> Result<Crypt, String> {
    let crypt = protection.info.crypt(protection.scheme, aux);
    crypt.ok_or_else(|| "bad auxiliary data".to_owned())
}

impl CryptTable {
    pub fn look(&self, index: usize) -> Result<Look<'_>, String> {
        let Some(sample) = self.samples.get(index) else {
            return Ok(Look::Clear);
        };
        let Some(key) = (sample.key as usize).checked_sub(1) else {
            return Ok(Look::Clear);
        };
        let (protection, len) = (&self.keys[key], sample.len as usize);
        if len == 0 {
            return with_aux(protection, &[]).map(Look::Known);
        }
        let Some(data) = &self.data else {
            return Ok(Look::Aux {
                protection,
                at: sample.at,
                len,
            });
        };
        let at = usize::try_from(sample.at).unwrap_or(usize::MAX);
        let aux = data.get(at..at.saturating_add(len));
        with_aux(protection, aux.ok_or("auxiliary data truncated")?).map(Look::Known)
    }

    /// The part of the file with the auxiliary data, when that is not here:
    /// its position and length.
    pub fn outside(&self) -> Option<(u64, u64)> {
        if self.data.is_some() {
            return None;
        }
        let needed = || self.samples.iter().filter(|s| s.key > 0 && s.len > 0);
        let start = needed().map(|s| s.at).min()?;
        let end = needed().map(|s| s.at.saturating_add(s.len.into())).max()?;
        Some((start, end - start))
    }

    /// `data` is [`Self::outside`], from `start` on.
    pub fn load(&mut self, start: u64, data: Vec<u8>) {
        for sample in &mut self.samples {
            sample.at = sample.at.saturating_sub(start);
        }
        self.data = Some(data.into());
    }

    /// The auxiliary data is in `moof` when it says so (positions count from
    /// there).
    /// All tables of a `moof` share the one copy in `shared`.
    pub fn within(&mut self, moof: &[u8], shared: &mut Option<Arc<[u8]>>) {
        let inside = |s: &Aux| {
            let end = s.at.checked_add(s.len.into());
            end.is_some_and(|end| end <= moof.len() as u64)
        };
        if self.data.is_none() && self.samples.iter().all(inside) {
            self.data = Some(shared.get_or_insert_with(|| moof.into()).clone());
        }
    }
}

/// What the boxes of a fragment (`traf`) or a whole track (`stbl`) say about
/// the encryption of its samples.
#[derive(Default)]
pub struct SampleInfo<'a> {
    senc: Option<&'a [u8]>,
    /// Sizes of the auxiliary data: all alike, or one by one.
    size: u8,
    sizes: &'a [u8],
    offsets: Vec<u64>,
    runs: Vec<(u32, u32)>,
    groups: Vec<KeyInfo>,
}

impl<'a> SampleInfo<'a> {
    /// Look at a child box.
    pub fn read(&mut self, kind: &[u8; 4], body: &'a [u8]) -> Result<(), String> {
        match kind {
            b"senc" => self.senc = Some(body),
            b"saiz" => self.read_saiz(body).ok_or("bad saiz")?,
            b"saio" => self.read_saio(body).ok_or("bad saio")?,
            b"sbgp" => {
                if let Some(runs) = parse_sbgp(body)? {
                    self.runs = runs;
                }
            }
            b"sgpd" => {
                if let Some(groups) = parse_sgpd(body)? {
                    self.groups = groups;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn read_saiz(&mut self, body: &'a [u8]) -> Option<()> {
        let mut r = Reader::new(body);
        if auxiliary(&mut r)? {
            self.size = r.u8()?;
            let count = r.u32()? as usize;
            self.sizes = match self.size {
                0 => body.get(r.pos..r.pos.checked_add(count)?)?,
                _ => &[],
            };
        }
        Some(())
    }

    fn read_saio(&mut self, body: &'a [u8]) -> Option<()> {
        let mut r = Reader::new(body);
        let long = *body.first()? > 0;
        if auxiliary(&mut r)? {
            let count = r.u32()? as usize;
            let bytes = count.checked_mul(if long { 8 } else { 4 })?;
            if r.remaining() < bytes {
                return None;
            }
            let offset = |_| {
                if long {
                    r.u64()
                } else {
                    r.u32().map(u64::from)
                }
            };
            self.offsets = (0..count).map(offset).collect::<Option<_>>()?;
        }
        Some(())
    }

    pub fn take_groups(&mut self) -> Vec<KeyInfo> {
        std::mem::take(&mut self.groups)
    }

    /// The encryption of the samples of `runs`: how many there are at a
    /// stretch, and which sample entry they have. `None`: all are clear.
    pub fn table(
        &self,
        track: &TrackCrypt,
        runs: impl Iterator<Item = (u32, u32)>,
    ) -> Result<Option<CryptTable>, String> {
        let mut groups = Runs {
            runs: self.runs.iter(),
            left: 0,
            group: 0,
        };
        let mut senc = Reader::new(self.senc.unwrap_or(&[]));
        let mut subsamples = false;
        if self.senc.is_some() {
            senc.skip(1).ok_or("senc truncated")?;
            subsamples = senc.u24().ok_or("senc truncated")? & 2 != 0;
            senc.skip(4).ok_or("senc truncated")?;
        }
        let mut keys: Vec<Protection> = Vec::new();
        // By sample group and sample entry.
        let mut numbers: HashMap<(u32, u32), u32> = HashMap::new();
        let mut samples: Vec<Aux> = Vec::new();
        // One place for all samples, or one per run.
        let mut at = self.offsets.first().copied();
        for (run, (count, entry)) in runs.enumerate() {
            if run > 0
                && let Some(&offset) = self.offsets.get(run)
            {
                at = Some(offset);
            }
            let default = track.entry(entry);
            for _ in 0..count {
                let group = groups.next();
                let info = match group {
                    0 => default.map(|p| &p.info),
                    _ => {
                        let own = group.checked_sub(0x10001).map(|i| (&self.groups, i));
                        let (list, i) = own.unwrap_or((&track.groups, group - 1));
                        let missing = "sample group without a description";
                        Some(list.get(i as usize).ok_or(missing)?)
                    }
                };
                let mut aux = Aux {
                    at: at.unwrap_or(0),
                    len: match self.size {
                        0 => self.sizes.get(samples.len()).copied().unwrap_or(0),
                        size => size,
                    }
                    .into(),
                    key: 0,
                };
                if let Some(at) = &mut at {
                    *at = at.saturating_add(aux.len.into());
                }
                let Some((info, default)) = info.zip(default) else {
                    samples.push(aux);
                    continue;
                };
                if self.senc.is_some() {
                    let start = senc.pos;
                    senc.skip(info.iv_size.into()).ok_or("senc truncated")?;
                    if subsamples {
                        let count = usize::from(senc.u16().ok_or("senc truncated")?);
                        senc.skip(count * 6).ok_or("senc truncated")?;
                    }
                    (aux.at, aux.len) = (start as u64, (senc.pos - start) as u32);
                }
                if info.protected {
                    if at.is_none() && self.senc.is_none() {
                        aux.len = 0;
                    }
                    if aux.len < info.iv_size.into() {
                        return Err("encrypted samples without auxiliary data".to_owned());
                    }
                    aux.key = *numbers.entry((group, entry)).or_insert_with(|| {
                        keys.push(Protection {
                            scheme: default.scheme,
                            info: info.clone(),
                        });
                        keys.len() as u32
                    });
                }
                samples.push(aux);
            }
        }
        Ok((!keys.is_empty()).then(|| CryptTable {
            keys,
            samples,
            data: self.senc.map(Arc::from),
        }))
    }
}

/// Behind version and flags of `saiz` and `saio`: whether they are about
/// Common Encryption.
fn auxiliary(r: &mut Reader<'_>) -> Option<bool> {
    r.skip(1)?;
    if r.u24()? & 1 == 0 {
        return Some(true);
    }
    let kind = r.u32()?.to_be_bytes();
    let parameter = r.u32()?;
    Some(Scheme::from_code(&kind).is_some() && parameter == 0)
}

/// A whole `pssh` box again, from its payload.
pub fn pssh_box(body: &[u8]) -> Vec<u8> {
    let size = (body.len() as u32 + 8).to_be_bytes();
    [&size[..], b"pssh", body].concat()
}
