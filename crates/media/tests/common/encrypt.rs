//! Encrypts media files with known keys (Common Encryption for MP4, WebM
//! encryption), for tests and the `encrypt` example. It shares no code with
//! the player: its AES is the textbook one.

pub const KEY: [u8; 16] = *b"0123456789abcdef";
pub const KEY_ID: [u8; 16] = [
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
];
/// The common key system of the `pssh` boxes.
const SYSTEM: [u8; 16] = [
    0x10, 0x77, 0xef, 0xec, 0xc0, 0xb2, 0x4d, 0x02, 0xac, 0xe3, 0x3c, 0x1e, 0x52, 0xe2, 0xfb, 0x4b,
];

/// Key and key id number `n` of rotating ones (0: [`KEY`]).
pub fn key(n: u8) -> ([u8; 16], [u8; 16]) {
    let (mut key, mut id) = (KEY, KEY_ID);
    key[0] ^= n;
    id[0] ^= n;
    (key, id)
}

/// Where the IVs and subsamples of a fragment or file go.
#[derive(Clone, Copy, PartialEq)]
pub enum Aux {
    Senc,
    /// `saiz` and `saio` only: the data is among the media data.
    Media,
}

#[derive(Clone, Copy)]
pub struct How {
    pub scheme: [u8; 4],
    /// Bytes of each sample's IV; 0: one for all.
    pub iv_size: u8,
    pub pattern: (u8, u8),
    pub aux: Aux,
    /// Every fragment has another key.
    pub rotate: bool,
    /// The first fragment is clear, with a sample entry of its own.
    pub clear_lead: bool,
    /// Leave the headers of pictures clear.
    pub subsamples: bool,
}

pub const CENC: How = How {
    scheme: *b"cenc",
    iv_size: 8,
    pattern: (0, 0),
    aux: Aux::Senc,
    rotate: false,
    clear_lead: false,
    subsamples: true,
};
pub const CENS: How = How {
    scheme: *b"cens",
    iv_size: 16,
    pattern: (1, 9),
    ..CENC
};
pub const CBC1: How = How {
    scheme: *b"cbc1",
    iv_size: 16,
    ..CENC
};
pub const CBCS: How = How {
    scheme: *b"cbcs",
    iv_size: 0,
    pattern: (1, 9),
    ..CENC
};

// --- AES ---------------------------------------------------------------------

struct Aes([[u8; 16]; 11]);

fn double(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

fn times(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        a = double(a);
        b >>= 1;
    }
    out
}

fn sbox(x: u8) -> u8 {
    // x^254 is the inverse.
    let inverse = (0..253).fold(x, |acc, _| times(acc, x));
    (0..5).fold(0x63, |acc, i| acc ^ inverse.rotate_left(i))
}

impl Aes {
    fn new(key: &[u8; 16]) -> Aes {
        let mut keys = [[0; 16]; 11];
        keys[0] = *key;
        let mut round = 1;
        for i in 1..11 {
            let last = keys[i - 1];
            let turned = [
                sbox(last[13]) ^ round,
                sbox(last[14]),
                sbox(last[15]),
                sbox(last[12]),
            ];
            for j in 0..16 {
                let left = if j < 4 { turned[j] } else { keys[i][j - 4] };
                keys[i][j] = last[j] ^ left;
            }
            round = double(round);
        }
        Aes(keys)
    }

    fn encrypt(&self, table: &[u8; 256], block: &mut [u8; 16]) {
        let add = |b: &mut [u8; 16], key: &[u8; 16]| {
            for (b, k) in b.iter_mut().zip(key) {
                *b ^= k;
            }
        };
        add(block, &self.0[0]);
        for (i, key) in self.0.iter().enumerate().skip(1) {
            let old = *block;
            for j in 0..16 {
                block[j] = table[old[(j + j % 4 * 4) % 16] as usize];
            }
            if i < 10 {
                for column in block.chunks_mut(4) {
                    let c = [column[0], column[1], column[2], column[3]];
                    for j in 0..4 {
                        column[j] = double(c[j])
                            ^ (double(c[(j + 1) % 4]) ^ c[(j + 1) % 4])
                            ^ c[(j + 2) % 4]
                            ^ c[(j + 3) % 4];
                    }
                }
            }
            add(block, key);
        }
    }
}

struct Cipher {
    aes: Aes,
    table: Box<[u8; 256]>,
}

impl Cipher {
    fn new(key: &[u8; 16]) -> Cipher {
        Cipher {
            aes: Aes::new(key),
            table: Box::new(std::array::from_fn(|i| sbox(i as u8))),
        }
    }

    /// Encrypt the `parts` (clear and protected bytes) of `data`.
    fn protect(&self, how: &How, iv: [u8; 16], parts: &[(usize, usize)], data: &mut [u8]) {
        let counter = matches!(&how.scheme, b"cenc" | b"cens");
        let mut chain = iv;
        let mut stream: Vec<u8> = Vec::new();
        let mut at = 0;
        for &(clear, protected) in parts {
            at += clear;
            let end = at + protected;
            if &how.scheme == b"cbcs" {
                chain = iv;
            }
            let whole = at + protected / 16 * 16;
            let mut number = 0;
            while at < end {
                let len = 16.min(end - at);
                let cycle = usize::from(how.pattern.0 + how.pattern.1);
                let chosen = cycle == 0 || number % cycle < usize::from(how.pattern.0);
                number += 1;
                if !chosen || (at >= whole && &how.scheme != b"cenc") {
                    at += len;
                    continue;
                }
                if counter {
                    for byte in &mut data[at..at + len] {
                        if stream.is_empty() {
                            let mut block = chain;
                            self.aes.encrypt(&self.table, &mut block);
                            stream.extend(block.iter().rev());
                            let low = u64::from_be_bytes(chain[8..].try_into().unwrap());
                            chain[8..].copy_from_slice(&low.wrapping_add(1).to_be_bytes());
                        }
                        *byte ^= stream.pop().unwrap();
                    }
                } else {
                    let block = &mut data[at..at + 16];
                    for (byte, c) in block.iter().zip(&mut chain) {
                        *c ^= byte;
                    }
                    self.aes.encrypt(&self.table, &mut chain);
                    block.copy_from_slice(&chain);
                }
                at += len;
            }
        }
    }
}

// --- MP4 ---------------------------------------------------------------------

#[derive(Clone)]
struct Node {
    kind: [u8; 4],
    body: Vec<u8>,
    children: Vec<Node>,
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

fn parse(data: &[u8]) -> Vec<Node> {
    let mut at = 0;
    let mut out = Vec::new();
    while at + 8 <= data.len() {
        let size = u32_at(data, at) as usize;
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap();
        let body = &data[at + 8..at + size];
        let within = matches!(
            &kind,
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"moof" | b"traf"
        );
        out.push(if within {
            node(&kind, Vec::new(), parse(body))
        } else {
            node(&kind, body.to_vec(), Vec::new())
        });
        at += size;
    }
    out
}

fn node(kind: &[u8; 4], body: Vec<u8>, children: Vec<Node>) -> Node {
    Node {
        kind: *kind,
        body,
        children,
    }
}

impl Node {
    fn bytes(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        out.extend(self.kind);
        out.extend(&self.body);
        self.children.iter().for_each(|c| out.extend(c.bytes()));
        let size = (out.len() as u32).to_be_bytes();
        out[..4].copy_from_slice(&size);
        out
    }

    fn find(&mut self, path: &[&[u8; 4]]) -> Option<&mut Node> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        self.children
            .iter_mut()
            .find(|c| c.kind == **first)?
            .find(rest)
    }
}

fn join(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    node(kind, parts.concat(), Vec::new()).bytes()
}

fn pssh(id: &[u8; 16]) -> Node {
    let body = join(&[&[1, 0, 0, 0], &SYSTEM, &[0, 0, 0, 1], id, &[0; 4]]);
    node(b"pssh", body, Vec::new())
}

/// The initialization data of the files.
pub fn init_data() -> Vec<u8> {
    pssh(&KEY_ID).bytes()
}

const CONSTANT_IV: [u8; 16] = [0x5a; 16];

/// Pattern, flag, IV size, key id and constant IV, as `tenc` and `seig` have
/// them behind a reserved byte.
fn defaults(how: &How, pattern: (u8, u8), id: &[u8; 16]) -> Vec<u8> {
    let mut out = vec![0, pattern.0 << 4 | pattern.1, 1, how.iv_size];
    out.extend(id);
    if how.iv_size == 0 {
        out.push(16);
        out.extend(CONSTANT_IV);
    }
    out
}

/// A pattern is for pictures: all blocks of sound are encrypted.
fn pattern(how: &How, video: bool) -> (u8, u8) {
    if video { how.pattern } else { (0, 0) }
}

/// Encrypt the sample entry of a track; whether it is a video.
fn protect_entry(stsd: &mut Node, how: &How) -> bool {
    let entry = stsd.body.split_off(8);
    let format = &entry[4..8];
    let video = !matches!(format, b"mp4a" | b"Opus" | b"fLaC");
    let version = u8::from(how.pattern != (0, 0) || how.iv_size == 0);
    let tenc = boxed(
        b"tenc",
        &[
            &[version, 0, 0, 0],
            &defaults(how, pattern(how, video), &KEY_ID),
        ],
    );
    let sinf = boxed(
        b"sinf",
        &[
            &boxed(b"frma", &[format]),
            &boxed(b"schm", &[&[0; 4], &how.scheme, &[0, 1, 0, 0]]),
            &boxed(b"schi", &[&tenc]),
        ],
    );
    let kind = if video { b"encv" } else { b"enca" };
    let encrypted = boxed(kind, &[&entry[8..], &sinf]);
    stsd.body.extend(&encrypted);
    if how.clear_lead {
        stsd.body.extend(&entry);
        stsd.body[7] = 2;
    }
    video
}

/// The clear and protected bytes of a sample.
fn parts(how: &How, video: bool, nal: bool, data: &[u8]) -> Vec<(usize, usize)> {
    if !video || !how.subsamples {
        return Vec::new();
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut add = |clear: usize, protected: usize| match out.last_mut() {
        Some(last) if last.1 == 0 => *last = (last.0 + clear, protected),
        _ => out.push((clear, protected)),
    };
    let head = 36;
    if !nal {
        let protected = data.len().saturating_sub(head) / 16 * 16;
        add(data.len() - protected, protected);
        return out;
    }
    let mut at = 0;
    while at < data.len() {
        let len = 4 + u32_at(data, at) as usize;
        let protected = match &how.scheme {
            // (Any number of bytes.)
            b"cbcs" => len.saturating_sub(head),
            _ => len.saturating_sub(head) / 16 * 16,
        };
        add(len - protected, protected);
        at += len;
    }
    out
}

/// Encrypts samples and collects their auxiliary data.
struct Track<'a> {
    how: &'a How,
    video: bool,
    nal: bool,
    cipher: Cipher,
    count: u64,
    /// One entry per sample.
    aux: Vec<Vec<u8>>,
}

impl Track<'_> {
    fn sample(&mut self, data: &mut [u8]) {
        let how = How {
            pattern: pattern(self.how, self.video),
            ..*self.how
        };
        self.count += 1;
        let mut iv = [0; 16];
        match how.iv_size {
            0 => iv = CONSTANT_IV,
            size => iv[usize::from(size) - 8..usize::from(size)]
                .copy_from_slice(&(self.count << 32).to_be_bytes()),
        }
        let parts = parts(&how, self.video, self.nal, data);
        let whole = [(0, data.len())];
        let used = if parts.is_empty() { &whole[..] } else { &parts };
        self.cipher.protect(&how, iv, used, data);
        let mut aux = iv[..usize::from(how.iv_size)].to_vec();
        if self.video && how.subsamples {
            aux.extend((parts.len() as u16).to_be_bytes());
            for (clear, protected) in parts {
                aux.extend((clear as u16).to_be_bytes());
                aux.extend((protected as u32).to_be_bytes());
            }
        }
        self.aux.push(aux);
    }

    /// The boxes for the samples so far, with `offset` for `saio`.
    fn boxes(&mut self, offset: u32) -> (Vec<Node>, Vec<u8>) {
        let aux = std::mem::take(&mut self.aux);
        let data = aux.concat();
        let count = (aux.len() as u32).to_be_bytes();
        let flags = [
            0,
            0,
            0,
            if self.video && self.how.subsamples {
                2
            } else {
                0
            },
        ];
        if self.how.aux == Aux::Senc {
            let body = join(&[&flags, &count, &data]);
            return (vec![node(b"senc", body, Vec::new())], data);
        }
        if data.is_empty() {
            return (Vec::new(), data);
        }
        let sizes: Vec<u8> = aux.iter().map(|a| a.len() as u8).collect();
        let saiz = join(&[&[0; 5], &count, &sizes]);
        let saio = join(&[&[0, 0, 0, 0, 0, 0, 0, 1], &offset.to_be_bytes()]);
        let boxes = [(b"saiz", saiz), (b"saio", saio)];
        let boxes = boxes.map(|(kind, body)| node(kind, body, Vec::new()));
        (boxes.into(), data)
    }
}

/// Encrypt a fragmented file with one track, or a file whose `moov` comes
/// first.
pub fn mp4(input: &[u8], how: &How) -> Vec<u8> {
    let mut nodes = parse(input);
    let moov = nodes.iter_mut().find(|n| &n.kind == b"moov").expect("moov");
    let mut tracks = Vec::new();
    for trak in moov.children.iter_mut().filter(|n| &n.kind == b"trak") {
        let stsd = trak.find(&[b"mdia", b"minf", b"stbl", b"stsd"]).unwrap();
        let nal = matches!(&stsd.body[12..16], b"avc1" | b"hvc1" | b"hev1");
        tracks.push(Track {
            how,
            video: protect_entry(stsd, how),
            nal,
            cipher: Cipher::new(&KEY),
            count: 0,
            aux: Vec::new(),
        });
    }
    moov.children.push(pssh(&KEY_ID));
    if nodes.iter().any(|n| &n.kind == b"moof") {
        fragments(nodes, tracks.remove(0))
    } else {
        whole(input, nodes, tracks)
    }
}

fn fragments(mut nodes: Vec<Node>, mut track: Track<'_>) -> Vec<u8> {
    let how = track.how;
    let mut out = Vec::new();
    let mut number = 0;
    for i in 0..nodes.len() {
        if &nodes[i].kind != b"moof" || (how.clear_lead && number == 0) {
            if &nodes[i].kind == b"moof" {
                number += 1;
                clear_entry(&mut nodes[i]);
            }
            out.extend(nodes[i].bytes());
            continue;
        }
        let (moofs, rest) = nodes.split_at_mut(i + 1);
        let (moof, mdat) = (&mut moofs[i], &mut rest[0]);
        let before = moof.bytes().len();
        let (secret, id) = key(if how.rotate { number } else { 0 });
        number += 1;
        track.cipher = Cipher::new(&secret);
        let traf = moof.find(&[b"traf"]).unwrap();
        let tfhd = traf.find(&[b"tfhd"]).unwrap().body.clone();
        let flags = u32_at(&tfhd, 0);
        let skip = |bit: u32| if flags & bit != 0 { 4 } else { 0 };
        let default = if flags & 0x10 != 0 {
            u32_at(&tfhd, 8 + 2 * skip(1) + skip(2) + skip(8)) as usize
        } else {
            0
        };
        for trun in traf.children.iter().filter(|n| &n.kind == b"trun") {
            let flags = u32_at(&trun.body, 0);
            let mut at = u32_at(&trun.body, 8) as usize - before - 8;
            let mut entry = 12 + if flags & 4 != 0 { 4 } else { 0 };
            for _ in 0..u32_at(&trun.body, 4) {
                let field = |bit: u32| if flags & bit != 0 { 4 } else { 0 };
                let size = match field(0x200) {
                    0 => default,
                    _ => u32_at(&trun.body, entry + field(0x100)) as usize,
                };
                entry += [0x100, 0x200, 0x400, 0x800]
                    .map(field)
                    .iter()
                    .sum::<usize>();
                track.sample(&mut mdat.body[at..at + size]);
                at += size;
            }
        }
        if how.rotate {
            let count = (track.aux.len() as u32).to_be_bytes();
            let entry = defaults(how, pattern(how, track.video), &id);
            let length = (entry.len() as u32).to_be_bytes();
            let head: &[u8] = &[1, 0, 0, 0, b's', b'e', b'i', b'g'];
            let sgpd = join(&[head, &length, &[0, 0, 0, 1], &entry]);
            let head = [&[0; 4], &head[4..], &[0, 0, 0, 1]].concat();
            let sbgp = join(&[&head, &count, &[0, 1, 0, 1]]);
            traf.children.push(node(b"sgpd", sgpd, Vec::new()));
            traf.children.push(node(b"sbgp", sbgp, Vec::new()));
        }
        let place = traf.children.len();
        let (boxes, data) = track.boxes(0);
        traf.children.extend(boxes);
        if how.rotate {
            moof.children.push(pssh(&id));
        }
        let size = moof.bytes().len();
        let mut shift = size - before;
        let traf = moof.find(&[b"traf"]).unwrap();
        if how.aux == Aux::Media {
            shift += data.len();
            mdat.body = [data, std::mem::take(&mut mdat.body)].concat();
            if let Some(saio) = traf.children[place..]
                .iter_mut()
                .find(|n| &n.kind == b"saio")
            {
                saio.body[8..].copy_from_slice(&(size as u32 + 8).to_be_bytes());
            }
        }
        for trun in traf.children.iter_mut().filter(|n| &n.kind == b"trun") {
            let offset = u32_at(&trun.body, 8) + shift as u32;
            trun.body[8..12].copy_from_slice(&offset.to_be_bytes());
        }
        out.extend(moof.bytes());
    }
    out
}

/// The samples of `moof` have the second, clear sample entry.
fn clear_entry(moof: &mut Node) {
    let traf = moof.find(&[b"traf"]).unwrap();
    let tfhd = &mut traf.find(&[b"tfhd"]).unwrap().body;
    assert_eq!(tfhd[3] & 3, 0, "no base offset, no entry");
    tfhd[3] |= 2;
    tfhd.splice(8..8, [0, 0, 0, 2]);
    for trun in traf.children.iter_mut().filter(|n| &n.kind == b"trun") {
        let offset = u32_at(&trun.body, 8) + 4;
        trun.body[8..12].copy_from_slice(&offset.to_be_bytes());
    }
}

fn whole(input: &[u8], mut nodes: Vec<Node>, mut tracks: Vec<Track<'_>>) -> Vec<u8> {
    let mut data = input.to_vec();
    let moov = nodes.iter_mut().find(|n| &n.kind == b"moov").unwrap();
    let traks = moov.children.iter_mut().filter(|n| &n.kind == b"trak");
    let mut tail = Vec::new();
    let mut places = Vec::new();
    for (trak, track) in traks.zip(&mut tracks) {
        let stbl = trak.find(&[b"mdia", b"minf", b"stbl"]).unwrap();
        let mut table = |kind: &[u8; 4]| stbl.find(&[kind]).unwrap().body.clone();
        let (stsz, stsc, stco) = (table(b"stsz"), table(b"stsc"), table(b"stco"));
        let mut sample = 0;
        for chunk in 0..u32_at(&stco, 4) as usize {
            let mut at = u32_at(&stco, 8 + chunk * 4) as usize;
            let runs = (0..u32_at(&stsc, 4) as usize).map(|i| 8 + i * 12);
            let run = runs.rev().find(|&r| u32_at(&stsc, r) as usize <= chunk + 1);
            for _ in 0..u32_at(&stsc, run.unwrap() + 4) {
                let size = u32_at(&stsz, 12 + sample * 4) as usize;
                track.sample(&mut data[at..at + size]);
                at += size;
                sample += 1;
            }
        }
        let (boxes, aux) = track.boxes(tail.len() as u32);
        places.push(!boxes.is_empty() && track.how.aux == Aux::Media);
        if track.how.aux == Aux::Media {
            tail.extend(aux);
        }
        stbl.children.extend(boxes);
    }
    let before = parse(input);
    let old = before.iter().find(|n| &n.kind == b"moov").unwrap();
    let shift = (moov.bytes().len() - old.bytes().len()) as u32;
    let end = input.len() as u32 + shift + 8;
    let traks = moov.children.iter_mut().filter(|n| &n.kind == b"trak");
    for (trak, outside) in traks.zip(places) {
        let stbl = trak.find(&[b"mdia", b"minf", b"stbl"]).unwrap();
        let stco = &mut stbl.find(&[b"stco"]).unwrap().body;
        for place in stco[8..].chunks_mut(4) {
            let moved = u32_at(place, 0) + shift;
            place.copy_from_slice(&moved.to_be_bytes());
        }
        if outside {
            let saio = &mut stbl.find(&[b"saio"]).unwrap().body;
            let place = u32_at(saio, 8) + end;
            saio[8..].copy_from_slice(&place.to_be_bytes());
        }
    }
    let mut at = 0;
    let mut out = Vec::new();
    for (node, old) in nodes.iter().zip(&before) {
        let size = old.bytes().len();
        if &node.kind == b"moov" {
            out.extend(node.bytes());
        } else {
            out.extend(&data[at..at + size]);
        }
        at += size;
    }
    out.extend(boxed(b"free", &[&tail]));
    out
}

// --- WebM --------------------------------------------------------------------

fn vint(data: &[u8], at: usize, keep: bool) -> (u64, usize) {
    let len = data[at].leading_zeros() as usize + 1;
    let first = if keep {
        data[at]
    } else {
        data[at] & (0xFFu16 >> len) as u8
    };
    let rest = &data[at + 1..at + len];
    let value = rest
        .iter()
        .fold(first.into(), |v, &b| v << 8 | u64::from(b));
    (value, len)
}

/// The elements in `data`: id and payload. (An unknown size goes on to the
/// end.)
fn elements(data: &[u8]) -> Vec<(u32, &[u8])> {
    let mut at = 0;
    let mut out = Vec::new();
    while at < data.len() {
        let (id, id_len) = vint(data, at, true);
        let (size, size_len) = vint(data, at + id_len, false);
        let start = at + id_len + size_len;
        let unknown = size + 1 == 1 << (7 * size_len);
        let end = if unknown {
            data.len()
        } else {
            start + size as usize
        };
        out.push((id as u32, &data[start..end]));
        at = end;
    }
    out
}

fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let skip = id.iter().take_while(|&&b| b == 0).count();
    let size = (payload.len() as u64 | 1 << 56).to_be_bytes();
    [&id[skip..], &size, payload].concat()
}

/// Encrypt all tracks of a WebM file (without its index). `parts`: leave the
/// first bytes of large frames clear.
pub fn webm(input: &[u8], parts: bool) -> Vec<u8> {
    let cipher = Cipher::new(&KEY);
    let mut count = 0u64;
    let mut block = |data: &[u8]| {
        let head = vint(data, 0, false).1 + 3;
        let mut frame = data[head..].to_vec();
        count += 1;
        let mut iv = [0; 16];
        iv[..8].copy_from_slice(&count.to_be_bytes());
        let clear = if parts && frame.len() > 64 { 21 } else { 0 };
        let len = frame.len();
        cipher.protect(&CENC, iv, &[(clear, len - clear)], &mut frame);
        let mut signal = vec![1];
        signal.extend(&iv[..8]);
        if clear > 0 {
            signal[0] = 3;
            signal.push(1);
            signal.extend((clear as u32).to_be_bytes());
        }
        [&data[..head], &signal, &frame].concat()
    };
    let mut segment = Vec::new();
    let mut head = Vec::new();
    for (id, payload) in elements(input) {
        if id != 0x1853_8067 {
            head.extend(element(id, payload));
            continue;
        }
        for (id, payload) in elements(payload) {
            match id {
                0x1549_A966 => segment.extend(element(id, payload)),
                0x1654_AE6B => {
                    let algorithm = [element(0x47E1, &[5]), element(0x47E2, &KEY_ID)].concat();
                    let mode = element(0x47E7, &element(0x47E8, &[1]));
                    let encryption = element(0x5035, &[algorithm, mode].concat());
                    let encoding = [element(0x5033, &[1]), encryption].concat();
                    let encodings = element(0x6D80, &element(0x6240, &encoding));
                    let tracks: Vec<u8> = elements(payload)
                        .into_iter()
                        .flat_map(|(id, track)| element(id, &[track, &encodings].concat()))
                        .collect();
                    segment.extend(element(id, &tracks));
                }
                0x1F43_B675 => {
                    let mut cluster = Vec::new();
                    for (id, payload) in elements(payload) {
                        let new = match id {
                            0xA3 => block(payload),
                            0xA0 => elements(payload)
                                .into_iter()
                                .flat_map(|(id, p)| match id {
                                    0xA1 => element(id, &block(p)),
                                    _ => element(id, p),
                                })
                                .collect(),
                            _ => payload.to_vec(),
                        };
                        cluster.extend(element(id, &new));
                    }
                    segment.extend(element(id, &cluster));
                }
                _ => {}
            }
        }
    }
    head.extend(element(0x1853_8067, &segment));
    head
}
