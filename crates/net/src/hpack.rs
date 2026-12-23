//! HPACK header compression for HTTP/2 (RFC 7541): the request encoder and
//! the response decoder of `h2.rs`.
//!
//! The encoder follows Chrome's (quiche `HpackEncoder`) choices so the bytes
//! on the wire look like Chrome's: pseudo-headers other than `:authority` are
//! never inserted into the dynamic table, every regular header is (literal
//! with incremental indexing), and a string is Huffman-coded only when that
//! is strictly shorter. Prefixed integers and the Huffman code are shared
//! with QPACK (`h3.rs`, `huffman.rs`).

use std::collections::VecDeque;

use crate::h3::{read_prefixed_int, write_prefixed_int};
use crate::huffman;

/// RFC 7541 Appendix A (index 1 is the first entry).
static STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Per-entry overhead in the table size accounting (RFC 7541 §4.1).
const ENTRY_OVERHEAD: usize = 32;
/// A header block this many times over the size limit is not decoded to its
/// end.
const GIVE_UP: usize = 64;

/// The dynamic table (RFC 7541 §2.3.2): newest entry first.
#[derive(Debug, Default)]
struct DynamicTable {
    entries: VecDeque<(String, String)>,
    size: usize,
    max_size: usize,
}

impl DynamicTable {
    fn new(max_size: usize) -> DynamicTable {
        DynamicTable {
            max_size,
            ..DynamicTable::default()
        }
    }

    fn set_max_size(&mut self, max_size: usize) {
        self.max_size = max_size;
        self.evict(0);
    }

    /// Evict the oldest entries until `extra` more bytes fit.
    fn evict(&mut self, extra: usize) {
        while self.size + extra > self.max_size {
            let Some((name, value)) = self.entries.pop_back() else {
                break;
            };
            self.size -= name.len() + value.len() + ENTRY_OVERHEAD;
        }
    }

    fn insert(&mut self, name: String, value: String) {
        let size = name.len() + value.len() + ENTRY_OVERHEAD;
        self.evict(size);
        // An entry larger than the table empties it and is not added.
        if size <= self.max_size {
            self.size += size;
            self.entries.push_front((name, value));
        }
    }

    /// Entry at an HPACK index (`1..=61` static, then dynamic).
    fn get(&self, index: usize) -> Option<(&str, &str)> {
        match index {
            0 => None,
            1..=61 => Some(STATIC_TABLE[index - 1]),
            _ => self
                .entries
                .get(index - 62)
                .map(|(n, v)| (n.as_str(), v.as_str())),
        }
    }
}

/// Which headers the encoder inserts into the dynamic table.
pub(crate) type IndexPolicy = fn(&str) -> bool;

/// Chrome's policy: `:authority` and every regular header are indexed, the
/// other pseudo-headers are sent as literals without indexing.
pub(crate) fn chrome_policy(name: &str) -> bool {
    !name.starts_with(':') || name == ":authority"
}

/// Request header encoder (one per connection, used in stream order).
#[derive(Debug)]
pub(crate) struct Encoder {
    table: DynamicTable,
    /// Table size changes (from the peer's `SETTINGS_HEADER_TABLE_SIZE`) to
    /// announce at the start of the next header block: the smallest one
    /// since the last block, then the final one (RFC 7541 §4.2).
    pending: Option<(usize, usize)>,
    policy: IndexPolicy,
    huffman: bool,
}

impl Encoder {
    /// An encoder whose table starts at `max_size` (4096 = the protocol
    /// default, needing no size update).
    pub(crate) fn new(max_size: usize) -> Encoder {
        Encoder {
            table: DynamicTable::new(max_size),
            pending: None,
            policy: chrome_policy,
            huffman: true,
        }
    }

    #[cfg(test)]
    fn with_policy(max_size: usize, policy: IndexPolicy, huffman: bool) -> Encoder {
        Encoder {
            policy,
            huffman,
            ..Encoder::new(max_size)
        }
    }

    /// Apply a new table size limit; the update goes out with the next block.
    pub(crate) fn set_max_size(&mut self, max_size: usize) {
        if max_size == self.table.max_size && self.pending.is_none() {
            return;
        }
        let smallest = self
            .pending
            .map_or(max_size, |(low, _)| low.min(max_size))
            .min(self.table.max_size);
        self.pending = Some((smallest, max_size));
        self.table.set_max_size(max_size);
    }

    /// Append the header block for `fields` (lowercase names) to `out`.
    pub(crate) fn encode<'a>(
        &mut self,
        fields: impl IntoIterator<Item = (&'a str, &'a str)>,
        out: &mut Vec<u8>,
    ) {
        if let Some((smallest, last)) = self.pending.take() {
            if smallest < last {
                write_prefixed_int(0x20, 5, smallest as u64, out);
            }
            write_prefixed_int(0x20, 5, last as u64, out);
        }
        for (name, value) in fields {
            self.encode_field(name, value, out);
        }
    }

    fn encode_field(&mut self, name: &str, value: &str, out: &mut Vec<u8>) {
        let mut name_index = None;
        for (i, (n, v)) in STATIC_TABLE.iter().enumerate() {
            if *n == name {
                if *v == value {
                    write_prefixed_int(0x80, 7, i as u64 + 1, out);
                    return;
                }
                name_index.get_or_insert(i + 1);
            }
        }
        for (i, (n, v)) in self.table.entries.iter().enumerate() {
            if n == name {
                if v == value {
                    write_prefixed_int(0x80, 7, i as u64 + 62, out);
                    return;
                }
                name_index.get_or_insert(i + 62);
            }
        }
        let index = (self.policy)(name);
        let (prefix, bits) = if index { (0x40, 6) } else { (0x00, 4) };
        match name_index {
            Some(i) => write_prefixed_int(prefix, bits, i as u64, out),
            None => {
                out.push(prefix);
                self.write_string(name, out);
            }
        }
        self.write_string(value, out);
        if index {
            self.table.insert(name.to_owned(), value.to_owned());
        }
    }

    fn write_string(&self, s: &str, out: &mut Vec<u8>) {
        let bytes = s.as_bytes();
        let coded = if self.huffman {
            huffman::encoded_len(bytes)
        } else {
            usize::MAX
        };
        if coded < bytes.len() {
            write_prefixed_int(0x80, 7, coded as u64, out);
            huffman::encode(bytes, out);
        } else {
            write_prefixed_int(0x00, 7, bytes.len() as u64, out);
            out.extend_from_slice(bytes);
        }
    }
}

/// A header block that does not decode (a connection error,
/// `COMPRESSION_ERROR`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DecodeError;

/// Response header decoder (one per connection, used in frame order).
#[derive(Debug)]
pub(crate) struct Decoder {
    table: DynamicTable,
    /// The largest table the peer may ask for: our `SETTINGS_HEADER_TABLE_SIZE`.
    limit: usize,
}

impl Decoder {
    pub(crate) fn new(limit: usize) -> Decoder {
        Decoder {
            // The peer starts from the protocol default until it announces
            // otherwise with a size update.
            table: DynamicTable::new(limit.min(4096)),
            limit,
        }
    }

    /// Decode one complete header block. Returns the fields and the header
    /// list size (RFC 9113 §6.5.2: name + value + 32 per field).
    ///
    /// Fields past `max_list` are only applied to the table, not kept: one
    /// byte can name an entry of 64 KiB.
    pub(crate) fn decode(
        &mut self,
        block: &[u8],
        max_list: usize,
    ) -> Result<(Vec<(String, String)>, usize), DecodeError> {
        let mut fields = Vec::new();
        let mut list_size = 0;
        let mut pos = 0;
        while pos < block.len() {
            if list_size / GIVE_UP > max_list {
                return Err(DecodeError);
            }
            let first = block[pos];
            if first & 0x80 != 0 {
                let index = int(block, &mut pos, 7)?;
                let (name, value) = self.table.get(index).ok_or(DecodeError)?;
                list_size += name.len() + value.len() + ENTRY_OVERHEAD;
                if list_size <= max_list {
                    fields.push((name.to_owned(), value.to_owned()));
                }
                continue;
            }
            if first & 0xe0 == 0x20 {
                // Dynamic table size update: only before the first field.
                if list_size > 0 {
                    return Err(DecodeError);
                }
                let size = int(block, &mut pos, 5)?;
                if size > self.limit {
                    return Err(DecodeError);
                }
                self.table.set_max_size(size);
                continue;
            }
            let (bits, indexed) = if first & 0x40 != 0 {
                (6, true)
            } else {
                (4, false)
            };
            let name_index = int(block, &mut pos, bits)?;
            let name = if name_index == 0 {
                string(block, &mut pos)?
            } else {
                self.table.get(name_index).ok_or(DecodeError)?.0.to_owned()
            };
            let value = string(block, &mut pos)?;
            list_size += name.len() + value.len() + ENTRY_OVERHEAD;
            if indexed {
                self.table.insert(name.clone(), value.clone());
            }
            if list_size <= max_list {
                fields.push((name, value));
            }
        }
        Ok((fields, list_size))
    }
}

fn int(block: &[u8], pos: &mut usize, bits: u8) -> Result<usize, DecodeError> {
    read_prefixed_int(block, pos, bits)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(DecodeError)
}

fn string(block: &[u8], pos: &mut usize) -> Result<String, DecodeError> {
    let huffman_coded = block.get(*pos).ok_or(DecodeError)? & 0x80 != 0;
    let len = int(block, pos, 7)?;
    let end = pos.checked_add(len).ok_or(DecodeError)?;
    let raw = block.get(*pos..end).ok_or(DecodeError)?;
    *pos = end;
    let bytes = if huffman_coded {
        huffman::decode(raw).ok_or(DecodeError)?
    } else {
        raw.to_vec()
    };
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: usize = 1 << 18;

    /// A block that names a large table entry again and again: fields stop
    /// being kept at the limit, the table still follows, and a block without
    /// end is an error.
    #[test]
    fn repeated_references_to_a_large_entry_are_bounded() {
        let mut encoder = Encoder::new(65_536);
        let mut decoder = Decoder::new(65_536);
        let value = "v".repeat(60_000);
        let mut block = Vec::new();
        write_prefixed_int(0x20, 5, 65_536, &mut block);
        encoder.encode([("n", value.as_str())], &mut block);
        block.extend([0xbe; 9]);
        let (fields, size) = decoder.decode(&block, LIST).unwrap();
        assert_eq!((fields.len(), size), (4, 10 * 60_033));
        let mut next = vec![0xbe; 5];
        encoder.encode([("late", "1")], &mut next);
        let (fields, _) = decoder.decode(&next, LIST).unwrap();
        assert_eq!(fields.len(), 4);
        assert_eq!(table(&decoder)[0], ("late", "1"));
        assert_eq!(decoder.decode(&[0xbf; 16_384], LIST), Err(DecodeError));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn table(decoder: &Decoder) -> Vec<(&str, &str)> {
        decoder
            .table
            .entries
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect()
    }

    const REQUESTS: [&[(&str, &str)]; 3] = [
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
        ],
        &[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/"),
            (":authority", "www.example.com"),
            ("cache-control", "no-cache"),
        ],
        &[
            (":method", "GET"),
            (":scheme", "https"),
            (":path", "/index.html"),
            (":authority", "www.example.com"),
            ("custom-key", "custom-value"),
        ],
    ];

    const RESPONSES: [&[(&str, &str)]; 3] = [
        &[
            (":status", "302"),
            ("cache-control", "private"),
            ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
            ("location", "https://www.example.com"),
        ],
        &[
            (":status", "307"),
            ("cache-control", "private"),
            ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
            ("location", "https://www.example.com"),
        ],
        &[
            (":status", "200"),
            ("cache-control", "private"),
            ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
            ("location", "https://www.example.com"),
            ("content-encoding", "gzip"),
            (
                "set-cookie",
                "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
            ),
        ],
    ];

    /// RFC 7541 C.3 (requests, no Huffman) and C.4 (requests, Huffman).
    const C3: [&str; 3] = [
        "828684410f7777772e6578616d706c652e636f6d",
        "828684be58086e6f2d6361636865",
        "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
    ];
    const C4: [&str; 3] = [
        "828684418cf1e3c2e5f23a6ba0ab90f4ff",
        "828684be5886a8eb10649cbf",
        "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
    ];
    /// RFC 7541 C.5 (responses, no Huffman) and C.6 (responses, Huffman),
    /// both with a 256-byte table.
    const C5: [&str; 3] = [
        "4803333032580770726976617465611d4d6f6e2c203231204f637420323031332032303a31333a323120474d546e1768747470733a2f2f7777772e6578616d706c652e636f6d",
        "4803333037c1c0bf",
        "88c1611d4d6f6e2c203231204f637420323031332032303a31333a323220474d54c05a04677a69707738666f6f3d4153444a4b48514b425a584f5157454f50495541585157454f49553b206d61782d6167653d333630303b2076657273696f6e3d31",
    ];
    const C6: [&str; 3] = [
        "488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3",
        "4883640effc1c0bf",
        "88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f9587316065c003ed4ee5b1063d5007",
    ];

    #[test]
    fn decodes_rfc_field_representations() {
        // C.2.1 literal with indexing.
        let mut d = Decoder::new(4096);
        let (fields, size) = d
            .decode(
                &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572"),
                LIST,
            )
            .unwrap();
        assert_eq!(fields, pairs(&[("custom-key", "custom-header")]));
        assert_eq!(size, 55);
        assert_eq!(table(&d), [("custom-key", "custom-header")]);
        // C.2.2 without indexing, C.2.3 never indexed: the table is unchanged.
        let mut d = Decoder::new(4096);
        let (fields, _) = d
            .decode(&hex("040c2f73616d706c652f70617468"), LIST)
            .unwrap();
        assert_eq!(fields, pairs(&[(":path", "/sample/path")]));
        let (fields, _) = d
            .decode(&hex("100870617373776f726406736563726574"), LIST)
            .unwrap();
        assert_eq!(fields, pairs(&[("password", "secret")]));
        assert!(table(&d).is_empty());
        // C.2.4 indexed.
        let (fields, _) = d.decode(&[0x82], LIST).unwrap();
        assert_eq!(fields, pairs(&[(":method", "GET")]));
    }

    #[test]
    fn rfc_request_examples() {
        for (examples, huffman) in [(C3, false), (C4, true)] {
            let mut encoder = Encoder::with_policy(4096, |_| true, huffman);
            let mut decoder = Decoder::new(4096);
            for (fields, expected) in REQUESTS.iter().zip(examples) {
                let mut out = Vec::new();
                encoder.encode(fields.iter().copied(), &mut out);
                assert_eq!(out, hex(expected), "encoder, huffman={huffman}");
                let (decoded, _) = decoder.decode(&hex(expected), LIST).unwrap();
                assert_eq!(decoded, pairs(fields), "decoder, huffman={huffman}");
            }
            // C.3.3/C.4.3: the final dynamic table, 164 bytes.
            assert_eq!(
                table(&decoder),
                [
                    ("custom-key", "custom-value"),
                    ("cache-control", "no-cache"),
                    (":authority", "www.example.com"),
                ]
            );
            assert_eq!(decoder.table.size, 164);
            assert_eq!(encoder.table.size, 164);
        }
    }

    #[test]
    fn rfc_response_examples_with_eviction() {
        for (examples, huffman) in [(C5, false), (C6, true)] {
            let mut encoder = Encoder::with_policy(256, |_| true, huffman);
            let mut decoder = Decoder::new(256);
            for (i, (fields, expected)) in RESPONSES.iter().zip(examples).enumerate() {
                let (decoded, _) = decoder.decode(&hex(expected), LIST).unwrap();
                assert_eq!(decoded, pairs(fields), "decoder, huffman={huffman}");
                let mut out = Vec::new();
                encoder.encode(fields.iter().copied(), &mut out);
                // C.6.2 Huffman-codes "307" at equal length; Chrome's rule
                // (and ours) keeps such a string literal.
                if !(huffman && i == 1) {
                    assert_eq!(out, hex(expected), "encoder, huffman={huffman}");
                }
            }
            assert_eq!(
                table(&decoder),
                [
                    (
                        "set-cookie",
                        "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"
                    ),
                    ("content-encoding", "gzip"),
                    ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                ]
            );
            assert_eq!(decoder.table.size, 215);
            assert_eq!(encoder.table.size, 215);
        }
    }

    #[test]
    fn chrome_policy_indexes_only_authority_among_pseudo_headers() {
        let mut encoder = Encoder::new(4096);
        let fields = [
            (":method", "GET"),
            (":authority", "example.com"),
            (":scheme", "https"),
            (":path", "/a"),
            ("user-agent", "x"),
        ];
        let mut first = Vec::new();
        encoder.encode(fields, &mut first);
        let mut second = Vec::new();
        encoder.encode(fields, &mut second);
        // Second time: :method/:scheme static, :authority and user-agent from
        // the dynamic table, :path a literal without indexing again.
        assert_eq!(second, [0x82, 0xbf, 0x87, 0x04, 0x02, b'/', b'a', 0xbe]);
        let mut decoder = Decoder::new(65_536);
        assert_eq!(decoder.decode(&first, LIST).unwrap().0, pairs(&fields));
        assert_eq!(decoder.decode(&second, LIST).unwrap().0, pairs(&fields));
    }

    #[test]
    fn table_size_updates() {
        let mut encoder = Encoder::new(4096);
        encoder.set_max_size(0);
        encoder.set_max_size(65_536);
        let mut out = Vec::new();
        encoder.encode([("a", "b")], &mut out);
        // Smallest (0) then final (65536) size, then the field.
        assert_eq!(&out[..1], [0x20]);
        let mut decoder = Decoder::new(65_536);
        assert_eq!(decoder.decode(&out, LIST).unwrap().0, pairs(&[("a", "b")]));
        assert_eq!(decoder.table.max_size, 65_536);
        // A size update after a field, or above our limit, is an error.
        assert_eq!(
            Decoder::new(4096).decode(&[0x82, 0x20], LIST),
            Err(DecodeError)
        );
        let mut big = Vec::new();
        write_prefixed_int(0x20, 5, 70_000, &mut big);
        assert_eq!(Decoder::new(65_536).decode(&big, LIST), Err(DecodeError));
        // Index 0 and indices past the table are errors.
        assert_eq!(Decoder::new(4096).decode(&[0x80], LIST), Err(DecodeError));
        assert_eq!(Decoder::new(4096).decode(&[0xbe], LIST), Err(DecodeError));
    }
}
