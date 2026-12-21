//! HTTP/3 (RFC 9114) framing and QPACK (RFC 9204), including the peer's
//! dynamic table. The fetcher advertises Chrome's
//! `SETTINGS_QPACK_MAX_TABLE_CAPACITY = 65536`; the server's encoder stream
//! (unidirectional stream type 2) is decoded into a per-connection table, and
//! field sections may reference dynamic entries. A field section that
//! references entries not yet inserted is reported as blocked and retried
//! once the encoder stream catches up. We never insert into the peer's table
//! and send no encoder instructions, so no section acknowledgements are
//! needed for the one-request connections this client opens. Huffman-coded
//! strings are decoded with [`crate::huffman`].

use crate::huffman;
use crate::quic::{read_varint, write_varint};

/// HTTP/3 frame types we care about (RFC 9114 §7.2).
pub(crate) const FRAME_DATA: u64 = 0x00;
pub(crate) const FRAME_HEADERS: u64 = 0x01;
pub(crate) const FRAME_SETTINGS: u64 = 0x04;
pub(crate) const FRAME_GOAWAY: u64 = 0x07;

/// SETTINGS identifiers (RFC 9114 §7.2.4, RFC 9204 §5).
pub(crate) const SETTINGS_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub(crate) const SETTINGS_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub(crate) const SETTINGS_QPACK_BLOCKED_STREAMS: u64 = 0x07;

/// The QPACK static table (RFC 9204 Appendix A): 99 `(name, value)` entries.
pub(crate) static STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000;includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000;includesubdomains;preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// One HTTP/3 frame borrowed from the stream buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum H3Frame<'a> {
    Data(&'a [u8]),
    Headers(&'a [u8]),
    Settings(&'a [u8]),
    GoAway(u64),
    Other { kind: u64, payload: &'a [u8] },
}

/// Try to take one complete HTTP/3 frame off the front of `buf`.
/// Returns the frame and its total encoded length.
pub(crate) fn read_frame(buf: &[u8]) -> Option<(H3Frame<'_>, usize)> {
    let mut pos = 0;
    let kind = read_varint(buf, &mut pos)?;
    let len = read_varint(buf, &mut pos)? as usize;
    let start = pos;
    let end = start.checked_add(len)?;
    if end > buf.len() {
        return None;
    }
    let payload = &buf[start..end];
    let frame = match kind {
        FRAME_DATA => H3Frame::Data(payload),
        FRAME_HEADERS => H3Frame::Headers(payload),
        FRAME_SETTINGS => H3Frame::Settings(payload),
        FRAME_GOAWAY => {
            let mut p = 0;
            H3Frame::GoAway(read_varint(payload, &mut p)?)
        }
        _ => H3Frame::Other { kind, payload },
    };
    Some((frame, end))
}

/// Encode one HTTP/3 frame (type, length, payload).
pub(crate) fn write_frame(kind: u64, payload: &[u8], out: &mut Vec<u8>) {
    write_varint(kind, out);
    write_varint(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

/// Our control-stream SETTINGS payload: Chromium's exact values, including a
/// 64 KiB dynamic QPACK table that [`QpackDecoder`] decodes.
pub(crate) fn settings_payload() -> Vec<u8> {
    let mut out = Vec::new();
    for (id, value) in [
        (SETTINGS_QPACK_MAX_TABLE_CAPACITY, 65_536),
        (SETTINGS_MAX_FIELD_SECTION_SIZE, 256 * 1024),
        (SETTINGS_QPACK_BLOCKED_STREAMS, 100),
        // Chromium also sends these; they do not force behaviour on us (we
        // never issue extended CONNECT or request HTTP datagrams).
        (0x08, 1), // SETTINGS_ENABLE_CONNECT_PROTOCOL
        (0x33, 1), // SETTINGS_H3_DATAGRAM
        // RFC 9114 §7.2.8: a reserved ("GREASE") setting id, value ignored.
        (0x1f * 3 + 0x21, 0x2a),
    ] {
        write_varint(id, &mut out);
        write_varint(value, &mut out);
    }
    out
}

/// A field section: pseudo-headers first, then regular header fields.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct FieldSection {
    pub fields: Vec<(String, String)>,
}

impl FieldSection {
    pub fn status(&self) -> Option<u16> {
        self.fields.iter().find_map(|(name, value)| {
            (name == ":status")
                .then(|| value.trim().parse::<u16>().ok())
                .flatten()
        })
    }

    /// Regular (non-pseudo) fields, names as sent by the server.
    pub fn headers(&self) -> impl Iterator<Item = &(String, String)> {
        self.fields
            .iter()
            .filter(|(name, _)| !name.starts_with(':'))
    }
}

/// The peer's QPACK dynamic table (RFC 9204 §3.2) plus the insert state from
/// its encoder stream.
#[derive(Default)]
pub(crate) struct QpackDecoder {
    /// Entries, oldest first. `first_abs` is the absolute index of `entries[0]`.
    entries: std::collections::VecDeque<(String, String)>,
    first_abs: u64,
    /// Number of inserts performed by the encoder so far (absolute insert count).
    inserts: u64,
    /// Approximate size of all entries (name + value + 32, RFC 9204 §3.2.1).
    size: usize,
    capacity: usize,
}

/// Result of decoding a field section.
pub(crate) enum Section {
    Decoded(FieldSection),
    /// The section references dynamic entries the encoder stream has not
    /// delivered yet; retry it once more inserts arrive.
    Blocked,
}

impl QpackDecoder {
    pub(crate) fn new(capacity: usize) -> QpackDecoder {
        QpackDecoder {
            capacity,
            ..QpackDecoder::default()
        }
    }

    fn max_entries(&self) -> u64 {
        (self.capacity / 32) as u64
    }

    fn entry_size(name: &str, value: &str) -> usize {
        name.len() + value.len() + 32
    }

    fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.evict();
    }

    fn evict(&mut self) {
        while self.size > self.capacity {
            match self.entries.pop_front() {
                Some((name, value)) => {
                    self.size -= Self::entry_size(&name, &value);
                    self.first_abs += 1;
                }
                None => {
                    self.size = 0;
                    break;
                }
            }
        }
    }

    fn insert(&mut self, name: String, value: String) {
        let size = Self::entry_size(&name, &value);
        while self.size + size > self.capacity {
            let Some((old_name, old_value)) = self.entries.pop_front() else {
                break;
            };
            self.size -= Self::entry_size(&old_name, &old_value);
            self.first_abs += 1;
        }
        self.entries.push_back((name, value));
        self.size += size;
        self.inserts += 1;
    }

    fn get_abs(&self, abs: u64) -> Option<(&str, &str)> {
        if abs < self.first_abs || abs >= self.inserts {
            return None;
        }
        self.entries
            .get((abs - self.first_abs) as usize)
            .map(|(n, v)| (n.as_str(), v.as_str()))
    }

    /// Decode a field section that may reference the dynamic table.
    pub(crate) fn decode(&self, bytes: &[u8]) -> Result<Section, ()> {
        let mut pos = 0;
        let encoded = read_prefixed_int(bytes, &mut pos, 8).ok_or(())?;
        let required = if encoded == 0 {
            0
        } else {
            let max_entries = self.max_entries();
            let full_range = max_entries.checked_mul(2).ok_or(())?;
            if max_entries == 0 || encoded > full_range {
                return Err(());
            }
            let max_value = self.inserts + max_entries;
            let max_wrapped = (max_value / full_range) * full_range;
            let mut required = max_wrapped + encoded - 1;
            if required > max_value {
                required = required.checked_sub(full_range).ok_or(())?;
            }
            if required == 0 {
                return Err(());
            }
            required
        };
        if required > self.inserts {
            return Ok(Section::Blocked);
        }
        let negative = bytes.get(pos).is_some_and(|b| b & 0x80 != 0);
        let delta = read_prefixed_int(bytes, &mut pos, 7).ok_or(())?;
        // RFC 9204 §4.5.1.2: S=1 => Base = RIC - Delta - 1; S=0 =>
        // Base = RIC + Delta. (S=0/Delta=0 gives Base 0 when RIC is 0.)
        let base = if negative {
            required.checked_sub(delta + 1).ok_or(())?
        } else {
            required.checked_add(delta).ok_or(())?
        };

        let mut fields = Vec::new();
        while pos < bytes.len() {
            let first = bytes[pos];
            if first & 0x80 != 0 {
                // Indexed Field Line: 1 T index(6+).
                let static_ref = first & 0x40 != 0;
                let index = read_prefixed_int(bytes, &mut pos, 6).ok_or(())?;
                let (name, value) = if static_ref {
                    let (n, v) = STATIC_TABLE.get(index as usize).ok_or(())?;
                    ((*n).to_owned(), (*v).to_owned())
                } else {
                    let abs = base.checked_sub(index + 1).ok_or(())?;
                    let (n, v) = self.get_abs(abs).ok_or(())?;
                    (n.to_owned(), v.to_owned())
                };
                fields.push((name, value));
            } else if first & 0xC0 == 0x40 {
                // Literal Field Line With Name Reference: 01 N T index(4+).
                let static_ref = first & 0x10 != 0;
                let index = read_prefixed_int(bytes, &mut pos, 4).ok_or(())?;
                let name = if static_ref {
                    STATIC_TABLE.get(index as usize).ok_or(())?.0.to_owned()
                } else {
                    let abs = base.checked_sub(index + 1).ok_or(())?;
                    self.get_abs(abs).ok_or(())?.0.to_owned()
                };
                let value = read_string(bytes, &mut pos).ok_or(())?;
                fields.push((name, value));
            } else if first & 0xE0 == 0x20 {
                // Literal Field Line With Literal Name: 001 N H name-len(3+).
                let huffman_name = first & 0x08 != 0;
                let name_len = read_prefixed_int(bytes, &mut pos, 3).ok_or(())? as usize;
                let raw = read_bytes(bytes, &mut pos, name_len).ok_or(())?;
                let decoded = if huffman_name {
                    huffman::decode(raw).ok_or(())?
                } else {
                    raw.to_vec()
                };
                let name = String::from_utf8_lossy(&decoded).into_owned();
                let value = read_string(bytes, &mut pos).ok_or(())?;
                fields.push((name, value));
            } else if first & 0xF0 == 0x10 {
                // Indexed Field Line With Post-Base Index: 0001 index(4+).
                let index = read_prefixed_int(bytes, &mut pos, 4).ok_or(())?;
                let abs = base.checked_add(index).ok_or(())?;
                let (n, v) = self.get_abs(abs).ok_or(())?;
                fields.push((n.to_owned(), v.to_owned()));
            } else {
                // Literal Field Line With Post-Base Name Reference:
                // 0000 N index(3+).
                let index = read_prefixed_int(bytes, &mut pos, 3).ok_or(())?;
                let abs = base.checked_add(index).ok_or(())?;
                let name = self.get_abs(abs).ok_or(())?.0.to_owned();
                let value = read_string(bytes, &mut pos).ok_or(())?;
                fields.push((name, value));
            }
        }
        Ok(Section::Decoded(FieldSection { fields }))
    }

    /// Consume complete encoder-stream instructions from `buffer` (partial
    /// trailing instructions stay for the next chunk).
    pub(crate) fn feed_encoder(&mut self, buffer: &mut Vec<u8>) -> Result<(), ()> {
        let mut pos = 0;
        while pos < buffer.len() {
            let Some(used) = self.instruction(&buffer[pos..])? else {
                break;
            };
            pos += used;
        }
        buffer.drain(..pos);
        Ok(())
    }

    fn instruction(&mut self, b: &[u8]) -> Result<Option<usize>, ()> {
        let first = match b.first() {
            Some(first) => *first,
            None => return Ok(None),
        };
        let mut pos = 0;
        if first & 0x80 != 0 {
            // Insert With Name Reference: 1 T index(6+), value; T=1 means
            // the static table.
            let static_ref = first & 0x40 != 0;
            let index = match read_prefixed_int(b, &mut pos, 6) {
                Some(index) => index,
                None => return Ok(None),
            };
            let name = if static_ref {
                match STATIC_TABLE.get(index as usize) {
                    Some((name, _)) => (*name).to_owned(),
                    None => return Err(()),
                }
            } else {
                let abs = match self.inserts.checked_sub(index + 1) {
                    Some(abs) => abs,
                    None => return Err(()),
                };
                match self.get_abs(abs) {
                    Some((name, _)) => name.to_owned(),
                    None => return Err(()),
                }
            };
            let value = match read_string(b, &mut pos) {
                Some(value) => value,
                None => return Ok(None),
            };
            self.insert(name, value);
        } else if first & 0x40 != 0 {
            // Insert With Literal Name: 01 H name-len(5+), name, value.
            let huffman_name = first & 0x20 != 0;
            let name_len = match read_prefixed_int(b, &mut pos, 5) {
                Some(len) => len as usize,
                None => return Ok(None),
            };
            let raw = match read_bytes(b, &mut pos, name_len) {
                Some(raw) => raw,
                None => return Ok(None),
            };
            let decoded = if huffman_name {
                match huffman::decode(raw) {
                    Some(decoded) => decoded,
                    None => return Ok(None),
                }
            } else {
                raw.to_vec()
            };
            let name = String::from_utf8_lossy(&decoded).into_owned();
            let value = match read_string(b, &mut pos) {
                Some(value) => value,
                None => return Ok(None),
            };
            self.insert(name, value);
        } else if first & 0x20 != 0 {
            // Set Dynamic Table Capacity: 001 capacity(5+).
            let capacity = match read_prefixed_int(b, &mut pos, 5) {
                Some(capacity) => capacity,
                None => return Ok(None),
            };
            self.set_capacity(capacity as usize);
        } else {
            // Duplicate: 000 index(5+).
            let index = match read_prefixed_int(b, &mut pos, 5) {
                Some(index) => index,
                None => return Ok(None),
            };
            let abs = match self.inserts.checked_sub(index + 1) {
                Some(abs) => abs,
                None => return Err(()),
            };
            let (name, value) = match self.get_abs(abs) {
                Some((name, value)) => (name.to_owned(), value.to_owned()),
                None => return Err(()),
            };
            self.insert(name, value);
        }
        Ok(Some(pos))
    }
}

/// Encode a field section with the required-insert-count / base prefix of
/// zero and static-table references where possible.
pub(crate) fn encode_field_section(fields: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(fields.len() * 16);
    // Required Insert Count = 0; S=0, Delta Base = 0 (Base = 0).
    out.push(0);
    out.push(0x00);
    for (name, value) in fields {
        let name = name.to_ascii_lowercase();
        if let Some(index) = STATIC_TABLE
            .iter()
            .position(|(n, v)| *n == name && *v == value.as_str())
        {
            // Indexed Field Line: 1 T index(6+); T=1 means the static table.
            write_prefixed_int(0xC0, 6, index as u64, &mut out);
            continue;
        }
        if let Some(index) = STATIC_TABLE.iter().position(|(n, _)| *n == name) {
            // Literal Field Line With Name Reference: 01 N T index(4+);
            // N=0, T=1 (static table).
            write_prefixed_int(0x50, 4, index as u64, &mut out);
            write_string(value, &mut out);
            continue;
        }
        // Literal Field Line With Literal Name: 001 N H name-len(3+).
        write_prefixed_int(0x20, 3, name.len() as u64, &mut out);
        out.extend_from_slice(name.as_bytes());
        write_string(value, &mut out);
    }
    out
}

/// Integer encoding with an `n`-bit prefix (RFC 7541 §5.1).
pub(crate) fn write_prefixed_int(prefix: u8, n: u8, value: u64, out: &mut Vec<u8>) {
    let max = if n >= 8 {
        u8::MAX as u64
    } else {
        (1u64 << n) - 1
    };
    if value < max {
        out.push(prefix | value as u8);
        return;
    }
    out.push(prefix | max as u8);
    let mut rest = value - max;
    while rest >= 128 {
        out.push((rest as u8 & 0x7f) | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
}

pub(crate) fn read_prefixed_int(bytes: &[u8], pos: &mut usize, n: u8) -> Option<u64> {
    let first = *bytes.get(*pos)?;
    *pos += 1;
    let max = if n >= 8 {
        u8::MAX as u64
    } else {
        (1u64 << n) - 1
    };
    let mut value = (first as u64) & max;
    if value < max {
        return Some(value);
    }
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*pos)?;
        *pos += 1;
        value = value.checked_add(((byte & 0x7f) as u64) << shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 56 {
            return None;
        }
    }
}

/// A QPACK string literal (length has a 7-bit prefix, `H` bit 0x80).
fn write_string(value: &str, out: &mut Vec<u8>) {
    write_prefixed_int(0x00, 7, value.len() as u64, out);
    out.extend_from_slice(value.as_bytes());
}

fn read_string(bytes: &[u8], pos: &mut usize) -> Option<String> {
    let first = *bytes.get(*pos)?;
    let huffman_coded = first & 0x80 != 0;
    let len = read_prefixed_int(bytes, pos, 7)? as usize;
    let raw = read_bytes(bytes, pos, len)?;
    let decoded = if huffman_coded {
        huffman::decode(raw)?
    } else {
        raw.to_vec()
    };
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

fn read_bytes<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
    let start = *pos;
    let end = start.checked_add(len)?;
    if end > bytes.len() {
        return None;
    }
    *pos = end;
    Some(&bytes[start..end])
}

/// Encoded size of a frame with this type and payload length (tests).
#[cfg(test)]
pub(crate) fn frame_len(kind: u64, payload_len: usize) -> usize {
    crate::quic::varint_len(kind) + crate::quic::varint_len(payload_len as u64) + payload_len
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(section: &[u8]) -> FieldSection {
        match QpackDecoder::new(65_536).decode(section).expect("decode") {
            Section::Decoded(section) => section,
            Section::Blocked => panic!("static section cannot be blocked"),
        }
    }

    #[test]
    fn field_section_round_trip() {
        let fields = vec![
            (":method".to_owned(), "GET".to_owned()),
            (":scheme".to_owned(), "https".to_owned()),
            (":authority".to_owned(), "www.google.com".to_owned()),
            (":path".to_owned(), "/search?q=rust".to_owned()),
            ("user-agent".to_owned(), "Lumen/0.1".to_owned()),
            ("x-custom-header".to_owned(), "value".to_owned()),
            ("cookie".to_owned(), "A=1; B=2".to_owned()),
        ];
        let encoded = encode_field_section(&fields);
        let decoder = QpackDecoder::new(65_536);
        let decoded = match decoder.decode(&encoded).expect("decode") {
            Section::Decoded(section) => section,
            Section::Blocked => panic!("static section cannot be blocked"),
        };
        let mut expected = fields.clone();
        expected.sort();
        let mut actual = decoded.fields;
        actual.sort();
        assert_eq!(actual, expected);
    }

    /// Request fields reach the wire with RFC 9204 Appendix A indices, in
    /// the order given (a peer decodes them with its own table, so an
    /// encoder/decoder pair sharing a wrong table would still round-trip):
    /// a Chrome-ordered font request with `origin` first.
    #[test]
    fn request_fields_use_rfc_static_indices_in_order() {
        let fields: Vec<(String, String)> = [
            ("origin", "https://a.test"),
            ("user-agent", "UA"),
            ("accept", "*/*"),
            ("accept-language", "en"),
            ("upgrade-insecure-requests", "1"),
            ("content-type", "text/html; charset=utf-8"),
            ("x-a", "b"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let encoded = encode_field_section(&fields);
        let mut expected = vec![0x00, 0x00];
        // origin: literal with static name reference 90 (0x50 | 15, 90 - 15).
        expected.extend_from_slice(&[0x5f, 75, 14]);
        expected.extend_from_slice(b"https://a.test");
        // user-agent: name reference 95.
        expected.extend_from_slice(&[0x5f, 80, 2, b'U', b'A']);
        // accept: */*: indexed 29.
        expected.push(0xc0 | 29);
        // accept-language: name reference 72.
        expected.extend_from_slice(&[0x5f, 57, 2, b'e', b'n']);
        // upgrade-insecure-requests: 1: indexed 94 (0xc0 | 63, 94 - 63).
        expected.extend_from_slice(&[0xff, 31]);
        // content-type: text/html; charset=utf-8: indexed 52.
        expected.push(0xc0 | 52);
        // x-a: literal name.
        expected.extend_from_slice(&[0x23, b'x', b'-', b'a', 1, b'b']);
        assert_eq!(encoded, expected);
        assert_eq!(decode(&encoded).fields, fields);
        assert_eq!(STATIC_TABLE[85].0, "content-security-policy");
        assert_eq!(
            STATIC_TABLE[85].1,
            "script-src 'none'; object-src 'none'; base-uri 'none'"
        );
    }

    #[test]
    fn static_indexed_values_decode() {
        // Index 25 is ":status 200"; a single indexed field line + prefix.
        let section = [0x00, 0x00, 0xC0 | 25];
        let decoded = decode(&section);
        assert_eq!(decoded.status(), Some(200));
        let section = [0x00, 0x00, 0xC0 | 1];
        assert_eq!(
            decode(&section).fields[0],
            (":path".to_owned(), "/".to_owned())
        );
    }

    #[test]
    fn literal_name_and_large_index() {
        let mut out = vec![0x00, 0x00];
        write_prefixed_int(0x20, 3, 6, &mut out);
        out.extend_from_slice(b"x-test");
        write_string("abc", &mut out);
        let decoded = decode(&out);
        assert_eq!(
            decoded.fields,
            vec![("x-test".to_owned(), "abc".to_owned())]
        );
        // Static name index 72 (accept-language), 4-bit prefix with extension.
        let mut out = vec![0x00, 0x00];
        write_prefixed_int(0x50, 4, 72, &mut out);
        write_string("fr", &mut out);
        let decoded = decode(&out);
        assert_eq!(
            decoded.fields,
            vec![("accept-language".to_owned(), "fr".to_owned())]
        );
    }

    #[test]
    fn frame_round_trip() {
        let mut buf = Vec::new();
        write_frame(FRAME_DATA, b"hello", &mut buf);
        write_frame(FRAME_HEADERS, b"\x00\x00", &mut buf);
        write_frame(FRAME_SETTINGS, b"\x01\x00", &mut buf);
        let (first, used) = read_frame(&buf).unwrap();
        assert_eq!(first, H3Frame::Data(b"hello"));
        assert_eq!(used, frame_len(FRAME_DATA, 5));
        let (second, used2) = read_frame(&buf[used..]).unwrap();
        assert_eq!(second, H3Frame::Headers(b"\x00\x00"));
        let (third, _) = read_frame(&buf[used + used2..]).unwrap();
        assert_eq!(third, H3Frame::Settings(b"\x01\x00"));
        // An incomplete frame is not consumed.
        assert_eq!(read_frame(&buf[..3]), None);
    }

    /// Encoder-stream bytes: Insert With Literal Name "x-a" = "1".
    fn insert_x_a() -> Vec<u8> {
        let mut out = vec![0x40 | 3];
        out.extend_from_slice(b"x-a");
        out.push(1);
        out.push(b'1');
        out
    }

    /// Field section: RIC=1, S=0 delta=0 (Base = 1), indexed dynamic
    /// relative index 0 (T=0).
    fn dynamic_section() -> Vec<u8> {
        vec![0x02, 0x00, 0x80]
    }

    #[test]
    fn dynamic_table_field_section() {
        let mut decoder = QpackDecoder::new(65_536);
        assert!(matches!(
            decoder.decode(&dynamic_section()),
            Ok(Section::Blocked)
        ));
        let mut stream = insert_x_a();
        decoder.feed_encoder(&mut stream).unwrap();
        assert!(stream.is_empty());
        match decoder.decode(&dynamic_section()).unwrap() {
            Section::Decoded(section) => {
                assert_eq!(section.fields, vec![("x-a".to_owned(), "1".to_owned())]);
            }
            Section::Blocked => panic!("still blocked after the insert"),
        }
    }

    #[test]
    fn encoder_stream_partial_instruction_is_kept() {
        let mut decoder = QpackDecoder::new(65_536);
        let mut stream = insert_x_a();
        // Only the first three bytes arrive: the incomplete instruction stays
        // in the stream buffer for the next chunk.
        let tail = stream.split_off(3);
        decoder.feed_encoder(&mut stream).unwrap();
        assert_eq!(stream, [0x43, b'x', b'-']);
        stream.extend_from_slice(&tail);
        decoder.feed_encoder(&mut stream).unwrap();
        assert!(stream.is_empty());
        assert!(matches!(
            decoder.decode(&dynamic_section()),
            Ok(Section::Decoded(_))
        ));
    }

    #[test]
    fn settings_encoding() {
        let payload = settings_payload();
        let mut pos = 0;
        let mut seen = Vec::new();
        while pos < payload.len() {
            let id = read_varint(&payload, &mut pos).unwrap();
            let value = read_varint(&payload, &mut pos).unwrap();
            seen.push((id, value));
        }
        assert_eq!(
            &seen[..3],
            &[
                (SETTINGS_QPACK_MAX_TABLE_CAPACITY, 65_536),
                (SETTINGS_MAX_FIELD_SECTION_SIZE, 256 * 1024),
                (SETTINGS_QPACK_BLOCKED_STREAMS, 100),
            ]
        );
        assert!(seen.iter().any(|(id, value)| *id == 0x08 && *value == 1));
        assert!(seen.iter().any(|(id, value)| *id == 0x33 && *value == 1));
    }
}
