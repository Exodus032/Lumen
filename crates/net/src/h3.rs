//! HTTP/3 (RFC 9114) framing and QPACK (RFC 9204), including the peer's
//! dynamic table. The fetcher advertises Chrome's
//! `SETTINGS_QPACK_MAX_TABLE_CAPACITY = 65536`; the server's encoder stream
//! (unidirectional stream type 2) is decoded into a per-connection table, and
//! field sections may reference dynamic entries. A field section that
//! references entries not yet inserted is reported as blocked and retried
//! once the encoder stream catches up; whoever decodes one that references
//! entries has to acknowledge it ([`FieldSection::referenced`]). We never
//! insert into the peer's table and send no encoder instructions. Huffman-coded
//! strings are decoded with [`crate::huffman`].

use crate::huffman;
use crate::quic::write_varint;

/// HTTP/3 frame types we care about (RFC 9114 §7.2).
pub(crate) const FRAME_DATA: u64 = 0x00;
pub(crate) const FRAME_HEADERS: u64 = 0x01;
pub(crate) const FRAME_SETTINGS: u64 = 0x04;
pub(crate) const FRAME_GOAWAY: u64 = 0x07;

/// SETTINGS identifiers (RFC 9114 §7.2.4, RFC 9204 §5).
pub(crate) const SETTINGS_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub(crate) const SETTINGS_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub(crate) const SETTINGS_QPACK_BLOCKED_STREAMS: u64 = 0x07;

/// The largest header list we accept, as [`settings_payload`] announces.
pub(crate) const MAX_FIELD_SECTION: usize = 256 * 1024;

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
        (SETTINGS_MAX_FIELD_SECTION_SIZE, MAX_FIELD_SECTION as u64),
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
    /// It used the dynamic table.
    pub referenced: bool,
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
    /// The capacity we advertised, which `capacity` never exceeds.
    max_capacity: usize,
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
            max_capacity: capacity,
            ..QpackDecoder::default()
        }
    }

    /// Whether the server ever put something into the table.
    pub(crate) fn is_used(&self) -> bool {
        self.inserts > 0
    }

    fn max_entries(&self) -> u64 {
        (self.max_capacity / 32) as u64
    }

    fn entry_size(name: &str, value: &str) -> usize {
        name.len() + value.len() + 32
    }

    fn set_capacity(&mut self, capacity: u64) -> Result<(), ()> {
        self.capacity = usize::try_from(capacity)
            .ok()
            .filter(|c| *c <= self.max_capacity)
            .ok_or(())?;
        self.evict(0);
        Ok(())
    }

    /// Evict the oldest entries until `extra` more bytes fit.
    fn evict(&mut self, extra: usize) {
        while self.size + extra > self.capacity {
            let Some((name, value)) = self.entries.pop_front() else {
                break;
            };
            self.size -= Self::entry_size(&name, &value);
            self.first_abs += 1;
        }
    }

    /// An entry larger than the table is an error (RFC 9204 §3.2.2).
    fn insert(&mut self, name: String, value: String) -> Result<(), ()> {
        let size = Self::entry_size(&name, &value);
        if size > self.capacity {
            return Err(());
        }
        self.evict(size);
        self.entries.push_back((name, value));
        self.size += size;
        self.inserts += 1;
        Ok(())
    }

    fn get_abs(&self, abs: u64) -> Option<(&str, &str)> {
        if abs < self.first_abs || abs >= self.inserts {
            return None;
        }
        self.entries
            .get((abs - self.first_abs) as usize)
            .map(|(n, v)| (n.as_str(), v.as_str()))
    }

    /// Decode a field section that may reference the dynamic table; one of
    /// more than [`MAX_FIELD_SECTION`] is an error.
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
        let mut size = 0;
        // Before anything is copied: one byte can name an entry of 64 KiB.
        let mut fits = |name: &str, value: &str| {
            size += Self::entry_size(name, value);
            if size > MAX_FIELD_SECTION {
                Err(())
            } else {
                Ok(())
            }
        };
        while pos < bytes.len() {
            let first = bytes[pos];
            if first & 0x80 != 0 {
                // Indexed Field Line: 1 T index(6+).
                let static_ref = first & 0x40 != 0;
                let index = read_prefixed_int(bytes, &mut pos, 6).ok_or(())?;
                let (name, value) = if static_ref {
                    *STATIC_TABLE.get(index as usize).ok_or(())?
                } else {
                    let abs = base.checked_sub(index + 1).ok_or(())?;
                    self.get_abs(abs).ok_or(())?
                };
                fits(name, value)?;
                fields.push((name.to_owned(), value.to_owned()));
            } else if first & 0xC0 == 0x40 {
                // Literal Field Line With Name Reference: 01 N T index(4+).
                let static_ref = first & 0x10 != 0;
                let index = read_prefixed_int(bytes, &mut pos, 4).ok_or(())?;
                let name = if static_ref {
                    STATIC_TABLE.get(index as usize).ok_or(())?.0
                } else {
                    let abs = base.checked_sub(index + 1).ok_or(())?;
                    self.get_abs(abs).ok_or(())?.0
                };
                let value = read_string(bytes, &mut pos)?.ok_or(())?;
                fits(name, &value)?;
                fields.push((name.to_owned(), value));
            } else if first & 0xE0 == 0x20 {
                // Literal Field Line With Literal Name: 001 N H name-len(3+).
                let name = read_coded(bytes, &mut pos, 3, first & 0x08 != 0)?.ok_or(())?;
                let value = read_string(bytes, &mut pos)?.ok_or(())?;
                fits(&name, &value)?;
                fields.push((name, value));
            } else if first & 0xF0 == 0x10 {
                // Indexed Field Line With Post-Base Index: 0001 index(4+).
                let index = read_prefixed_int(bytes, &mut pos, 4).ok_or(())?;
                let abs = base.checked_add(index).ok_or(())?;
                let (name, value) = self.get_abs(abs).ok_or(())?;
                fits(name, value)?;
                fields.push((name.to_owned(), value.to_owned()));
            } else {
                // Literal Field Line With Post-Base Name Reference:
                // 0000 N index(3+).
                let index = read_prefixed_int(bytes, &mut pos, 3).ok_or(())?;
                let abs = base.checked_add(index).ok_or(())?;
                let name = self.get_abs(abs).ok_or(())?.0;
                let value = read_string(bytes, &mut pos)?.ok_or(())?;
                fits(name, &value)?;
                fields.push((name.to_owned(), value));
            }
        }
        Ok(Section::Decoded(FieldSection {
            fields,
            referenced: required > 0,
        }))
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
        // No instruction that fits the table is this long.
        if buffer.len() > 4 * self.max_capacity {
            return Err(());
        }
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
            let value = match read_string(b, &mut pos)? {
                Some(value) => value,
                None => return Ok(None),
            };
            self.insert(name, value)?;
        } else if first & 0x40 != 0 {
            // Insert With Literal Name: 01 H name-len(5+), name, value.
            let name = match read_coded(b, &mut pos, 5, first & 0x20 != 0)? {
                Some(name) => name,
                None => return Ok(None),
            };
            let value = match read_string(b, &mut pos)? {
                Some(value) => value,
                None => return Ok(None),
            };
            self.insert(name, value)?;
        } else if first & 0x20 != 0 {
            // Set Dynamic Table Capacity: 001 capacity(5+).
            let capacity = match read_prefixed_int(b, &mut pos, 5) {
                Some(capacity) => capacity,
                None => return Ok(None),
            };
            self.set_capacity(capacity)?;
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
            self.insert(name, value)?;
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

fn read_string(bytes: &[u8], pos: &mut usize) -> Result<Option<String>, ()> {
    let huffman_coded = bytes.get(*pos).is_some_and(|first| first & 0x80 != 0);
    read_coded(bytes, pos, 7, huffman_coded)
}

/// A string whose length has an `n`-bit prefix: `Ok(None)` when it is cut
/// off, `Err` when it does not decode.
fn read_coded(
    bytes: &[u8],
    pos: &mut usize,
    n: u8,
    huffman_coded: bool,
) -> Result<Option<String>, ()> {
    let Some(raw) = read_prefixed_int(bytes, pos, n)
        .and_then(|len| read_bytes(bytes, pos, usize::try_from(len).ok()?))
    else {
        return Ok(None);
    };
    Ok(Some(if huffman_coded {
        String::from_utf8_lossy(&huffman::decode(raw).ok_or(())?).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quic::read_varint;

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

    /// Encoder-stream bytes inserting an entry of `size` table bytes.
    fn insert_large(size: usize) -> Vec<u8> {
        let mut out = vec![0x40 | 1, b'n'];
        write_string(&"v".repeat(size - 33), &mut out);
        out
    }

    /// One byte can name a large table entry: the decoded size counts.
    #[test]
    fn field_sections_are_limited_by_their_decoded_size() {
        let mut decoder = QpackDecoder::new(65_536);
        decoder.feed_encoder(&mut insert_large(60_000)).unwrap();
        let section = |references: usize| {
            let mut bytes = vec![0x02, 0x00];
            bytes.resize(2 + references, 0x80);
            bytes
        };
        assert!(matches!(
            decoder.decode(&section(4)),
            Ok(Section::Decoded(section)) if section.fields.len() == 4
        ));
        assert!(decoder.decode(&section(5)).is_err());
    }

    #[test]
    fn the_table_never_exceeds_the_advertised_capacity() {
        let capacity = |bytes: u64| {
            let mut out = Vec::new();
            write_prefixed_int(0x20, 5, bytes, &mut out);
            out
        };
        let feed = |mut bytes: Vec<u8>| QpackDecoder::new(65_536).feed_encoder(&mut bytes);
        assert!(feed(capacity(65_536)).is_ok());
        assert!(feed(capacity(65_537)).is_err());
        // An entry that does not fit is an error, not a silent insert.
        assert!(feed(insert_large(65_536)).is_ok());
        assert!(feed(insert_large(65_537)).is_err());
        // Duplicates evict what they replace.
        let mut decoder = QpackDecoder::new(65_536);
        decoder.feed_encoder(&mut insert_large(60_000)).unwrap();
        decoder.feed_encoder(&mut vec![0; 1000]).unwrap();
        assert_eq!((decoder.entries.len(), decoder.size), (1, 60_000));
        // The required insert count is encoded with the advertised maximum,
        // whatever the encoder uses of it (RFC 9204 §4.5.1.1).
        let mut decoder = QpackDecoder::new(65_536);
        decoder.feed_encoder(&mut capacity(64)).unwrap();
        for _ in 0..5 {
            decoder.feed_encoder(&mut insert_x_a()).unwrap();
        }
        assert!(matches!(
            decoder.decode(&[0x06, 0x00, 0x80]),
            Ok(Section::Decoded(_))
        ));
    }

    #[test]
    fn encoder_streams_with_endless_or_broken_strings_fail() {
        let mut decoder = QpackDecoder::new(65_536);
        let mut endless = Vec::new();
        write_prefixed_int(0x40, 5, 1 << 40, &mut endless);
        assert!(decoder.feed_encoder(&mut endless.clone()).is_ok());
        endless.resize(300_000, b'a');
        assert!(decoder.feed_encoder(&mut endless).is_err());
        // 32 one bits are not Huffman code.
        let mut broken = vec![0x40 | 0x20 | 4, 0xff, 0xff, 0xff, 0xff, 0];
        assert!(decoder.feed_encoder(&mut broken).is_err());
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
