//! Read-only SQLite reader for other browsers' databases.
//!
//! Only what the importer needs: schema discovery and full-table scans from a
//! `sqlite_master` root page. Values are decoded per the record format; the
//! caller maps columns by name.
//!
//! The files belong to a running browser, so pages are read **on demand** from
//! a shared `File` handle: no copy and no multi-hundred-MB buffer. A `-wal`
//! sidecar is honoured (frame map built once, newest committed frame per page
//! wins) so a freshly written visit or cookie is visible without checkpointing.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use lumen_common::{Error, Result};

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const WAL_MAGIC: &[u8; 4] = b"\x37\x7f\x06\x82";
/// Upper bound on pages visited in one scan (cycle guard for corrupt files).
const MAX_PAGES: u64 = 1 << 22;

/// A column value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl Value {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Blob(b) => Some(b),
            Value::Text(s) => Some(s.as_bytes()),
            _ => None,
        }
    }
}

/// One table's columns and root page, from `sqlite_master`.
#[derive(Clone, Debug)]
struct Table {
    name: String,
    root: u32,
    columns: Vec<String>,
}

/// An open database.
#[derive(Debug)]
pub struct Db {
    file: File,
    page_size: usize,
    usable: usize,
    encoding: Encoding,
    wal: Option<Wal>,
    pages_read: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

#[derive(Clone, Copy, PartialEq)]
enum PageKind {
    InteriorIndex,
    InteriorTable,
    LeafIndex,
    LeafTable,
}

impl PageKind {
    fn from_byte(b: u8) -> Option<PageKind> {
        Some(match b {
            0x02 => PageKind::InteriorIndex,
            0x05 => PageKind::InteriorTable,
            0x0a => PageKind::LeafIndex,
            0x0d => PageKind::LeafTable,
            _ => return None,
        })
    }

    fn header_len(self) -> usize {
        match self {
            PageKind::InteriorIndex | PageKind::InteriorTable => 12,
            PageKind::LeafIndex | PageKind::LeafTable => 8,
        }
    }
}

#[derive(Debug)]
struct Wal {
    file: File,
    page_size: usize,
    /// Page number → byte offset of its newest committed frame's page image.
    frames: HashMap<u32, u64>,
}

impl Db {
    /// Open `path` read-only, honouring a `-wal` sidecar next to it.
    pub fn open(path: &Path) -> Result<Db> {
        let mut file = File::open(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        let mut header = [0u8; 100];
        file.read_exact(&mut header)
            .map_err(|_| Error::Decode("truncated SQLite header".into()))?;
        if &header[..16] != MAGIC {
            return Err(Error::Decode("not a SQLite database".into()));
        }
        let page_size = match u16::from_be_bytes([header[16], header[17]]) {
            1 => 65536,
            p @ 512..=32768 if p.is_power_of_two() => p as usize,
            _ => return Err(Error::Decode("bad page size".into())),
        };
        let usable = page_size - header[20] as usize;
        if usable < 480 {
            return Err(Error::Decode("bad reserved space".into()));
        }
        let encoding = match u32::from_be_bytes([header[56], header[57], header[58], header[59]]) {
            0 | 1 => Encoding::Utf8,
            2 => Encoding::Utf16Le,
            3 => Encoding::Utf16Be,
            _ => return Err(Error::Decode("bad text encoding".into())),
        };
        let mut wal_path = path.as_os_str().to_owned();
        wal_path.push("-wal");
        let wal = Wal::open(Path::new(&wal_path), page_size);
        Ok(Db {
            file,
            page_size,
            usable,
            encoding,
            wal,
            pages_read: 0,
        })
    }

    /// Table names in the schema.
    pub fn table_names(&mut self) -> Vec<String> {
        self.tables()
            .map(|t| t.into_iter().map(|t| t.name).collect())
            .unwrap_or_default()
    }

    /// Every table in the schema.
    fn tables(&mut self) -> Result<Vec<Table>> {
        let page = self.read_page_shared(1)?;
        let mut out = Vec::new();
        for record in self.cell_records(&page, 100)? {
            let (Some(kind), Some(name), Some(root), Some(sql)) =
                (record.first(), record.get(1), record.get(3), record.get(4))
            else {
                continue;
            };
            if kind.as_str() != Some("table") {
                continue;
            }
            let Some(name) = name.as_str().filter(|n| !n.starts_with("sqlite_")) else {
                continue;
            };
            let Some(root) = root.as_i64().filter(|r| *r > 0) else {
                continue;
            };
            out.push(Table {
                name: name.to_owned(),
                root: root as u32,
                columns: sql
                    .as_str()
                    .map(|s| create_table_columns(s, name))
                    .unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// Call `f` for every row of `table` with the wanted columns (by name).
    /// Missing columns come back as `Value::Null`. Returns `false` from `f`
    /// to stop the scan early.
    pub fn scan<F>(&mut self, table: &str, wanted: &[&str], mut f: F) -> Result<()>
    where
        F: FnMut(&[Value]) -> bool,
    {
        let Some(t) = self
            .tables()?
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(table))
        else {
            return Ok(());
        };
        let picks: Vec<Option<usize>> = wanted
            .iter()
            .map(|w| t.columns.iter().position(|c| c.eq_ignore_ascii_case(w)))
            .collect();
        self.pages_read = 0;
        let mut stack = vec![t.root];
        while let Some(page_no) = stack.pop() {
            if self.pages_read > MAX_PAGES {
                return Err(Error::Decode("page cycle".into()));
            }
            let base = base_of(page_no);
            let page = self.read_page(page_no)?;
            let (kind, ptrs) = self.page_header(&page, base)?;
            if kind == PageKind::InteriorTable {
                // Cells hold left children; the page's rightmost pointer
                // follows the 12-byte header. Push back-to-front so the
                // LIFO stack yields ascending key order.
                let at = base + 8;
                if let Some(b) = page.get(at..at + 4) {
                    stack.push(u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                }
                let mut children = Vec::with_capacity(ptrs.len());
                for cell in ptrs {
                    if cell + 4 > page.len() {
                        return Err(Error::Decode("short interior cell".into()));
                    }
                    children.push(u32::from_be_bytes([
                        page[cell],
                        page[cell + 1],
                        page[cell + 2],
                        page[cell + 3],
                    ]));
                }
                children.reverse();
                stack.extend(children);
            } else {
                for record in self.cell_records(&page, base_of(page_no))? {
                    let mut row = Vec::with_capacity(picks.len());
                    for pick in &picks {
                        row.push(pick.and_then(|i| record.get(i).cloned()).unwrap_or(Value::Null));
                    }
                    if !f(&row) {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    fn read_page_shared(&self, page_no: u32) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; self.page_size];
        let offset = (page_no as u64 - 1) * self.page_size as u64;
        let mut file = &self.file;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| Error::Io(e.to_string()))?;
        match file.read_exact(&mut buf) {
            Ok(()) => Ok(buf),
            // A file shorter than its schema claims: pad the tail with zeros.
            Err(_) => {
                let read = file.stream_position().map_or(0, |p| p.saturating_sub(offset));
                buf.truncate(read as usize);
                buf.resize(self.page_size, 0);
                Ok(buf)
            }
        }
    }

    fn read_page(&mut self, page_no: u32) -> Result<Vec<u8>> {
        if page_no == 0 {
            return Err(Error::Decode("page 0".into()));
        }
        self.pages_read += 1;
        if let Some(wal) = &mut self.wal
            && let Some(page) = wal.page(page_no)?
        {
            return Ok(page);
        }
        self.read_page_shared(page_no)
    }

    fn page_header(&self, page: &[u8], base: usize) -> Result<(PageKind, Vec<usize>)> {
        if page.len() < base + 8 {
            return Err(Error::Decode("short page".into()));
        }
        let kind = PageKind::from_byte(page[base])
            .ok_or_else(|| Error::Decode(format!("bad page type {}", page[0])))?;
        let count = u16::from_be_bytes([page[base + 3], page[base + 4]]) as usize;
        let base = base + kind.header_len();
        let end = base + count * 2;
        if end > self.usable || end > page.len() {
            return Err(Error::Decode("cell pointer overflow".into()));
        }
        Ok((
            kind,
            (0..count)
                .map(|i| u16::from_be_bytes([page[base + i * 2], page[base + i * 2 + 1]]) as usize)
                .collect(),
        ))
    }

    /// Records of the leaf cells in `page`, following overflow chains.
    fn cell_records(&mut self, page: &[u8], base: usize) -> Result<Vec<Vec<Value>>> {
        let (kind, ptrs) = self.page_header(page, base)?;
        if kind != PageKind::LeafTable {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(ptrs.len());
        for cell in ptrs {
            if cell >= page.len() {
                return Err(Error::Decode("cell outside page".into()));
            }
            let (payload_len, n) = varint(&page[cell..])?;
            let payload_len = payload_len as usize;
            // Table leaf cells carry the rowid varint before the record.
            let (_, rowid_len) = varint(&page[cell + n..])?;
            let start = cell + n + rowid_len;
            let local = local_payload(payload_len as u64, self.usable);
            let take = local.min(page.len().saturating_sub(start));
            let mut payload = page[start..start + take].to_vec();
            let mut next = if local < payload_len && take == local {
                let at = start + local;
                page.get(at..at + 4)
                    .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            } else {
                None
            };
            while payload.len() < payload_len {
                let Some(page_no) = next.filter(|p| *p != 0) else {
                    break;
                };
                let page = self.read_page(page_no)?;
                // Overflow pages are a bare chain: leader + bytes.
                let room = self.usable - 4;
                let want = (payload_len - payload.len()).min(room);
                let avail = want.min(page.len().saturating_sub(4));
                payload.extend_from_slice(&page[4..4 + avail]);
                next = page
                    .get(0..4)
                    .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            }
            out.push(decode_record(&payload, self.encoding)?);
        }
        Ok(out)
    }
}

impl Wal {
    fn open(path: &Path, page_size: usize) -> Option<Wal> {
        let mut file = File::open(path).ok()?;
        let mut header = [0u8; 32];
        file.read_exact(&mut header).ok()?;
        if &header[..4] != WAL_MAGIC
            || u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize
                != page_size
        {
            return None;
        }
        let salt = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
        let mut frames = HashMap::new();
        let mut offset = 32u64;
        // Frame: 24-byte header (page no, db size, salt1, salt2, checksum) + page.
        let mut frame = [0u8; 24];
        while file.seek(SeekFrom::Start(offset)).is_ok() && file.read_exact(&mut frame).is_ok() {
            let page_no = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
            let s1 = u32::from_be_bytes([frame[8], frame[9], frame[10], frame[11]]);
            if page_no == 0 || s1 != salt {
                break; // stale cells left over past a checkpoint
            }
            frames.insert(page_no, offset + 24);
            offset += 24 + page_size as u64;
        }
        (!frames.is_empty()).then_some(Wal {
            file,
            page_size,
            frames,
        })
    }

    fn page(&mut self, page_no: u32) -> Result<Option<Vec<u8>>> {
        let Some(&at) = self.frames.get(&page_no) else {
            return Ok(None);
        };
        let mut buf = vec![0u8; self.page_size];
        self.file
            .seek(SeekFrom::Start(at))
            .map_err(|e| Error::Io(e.to_string()))?;
        self.file
            .read_exact(&mut buf)
            .map_err(|e| Error::Io(e.to_string()))?;
        Ok(Some(buf))
    }
}

/// B-tree header offset within a page: page 1 keeps the 100-byte file header.
fn base_of(page_no: u32) -> usize {
    if page_no == 1 { 100 } else { 0 }
}

/// Number of payload bytes stored on the leaf page itself (rest overflows).
fn local_payload(payload: u64, usable: usize) -> usize {
    let u = usable as u64;
    let max_local = u - 35;
    if payload <= max_local {
        return payload as usize;
    }
    let min_local = ((usable as u64 - 12) * 32 / 255) - 23;
    let k = min_local + (payload - min_local) % (u - 4);
    if k <= max_local { k as usize } else { min_local as usize }
}

/// `CREATE TABLE` statement → column names in declaration order.
fn create_table_columns(sql: &str, _table: &str) -> Vec<String> {
    let Some(start) = sql.find('(') else {
        return Vec::new();
    };
    let Some(end) = sql.rfind(')') else {
        return Vec::new();
    };
    let Some(body) = sql.get(start + 1..end) else {
        return Vec::new();
    };
    body.split(',')
        .filter_map(|part| {
            let part = part.trim_start();
            // Skip table constraints.
            let word_end = part.find(char::is_whitespace).unwrap_or(part.len());
            let first = &part[..word_end];
            if ["constraint", "primary", "unique", "check", "foreign"]
                .iter()
                .any(|w| first.eq_ignore_ascii_case(w))
            {
                return None;
            }
            let name = first.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']');
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

/// SQLite varint at `b`; returns (value, length).
fn varint(b: &[u8]) -> Result<(u64, usize)> {
    let mut value: u64 = 0;
    for (i, byte) in b.iter().take(9).enumerate() {
        if i == 8 {
            return Ok(((value << 8) | *byte as u64, 9));
        }
        value = (value << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    Err(Error::Decode("truncated varint".into()))
}

/// Decode a record body into values.
///
/// A record is `header_length` || serial types || body; `header_length`
/// includes its own varint and the serial-type list.
fn decode_record(body: &[u8], encoding: Encoding) -> Result<Vec<Value>> {
    let (header_len, n) = varint(body)?;
    let header_len = header_len as usize;
    if header_len < n || header_len > body.len() {
        return Err(Error::Decode("bad record header".into()));
    }
    let mut kinds = Vec::new();
    let mut at = n;
    while at < header_len {
        let (kind, k) = varint(&body[at..header_len])?;
        kinds.push(kind);
        at += k;
    }
    if at != header_len {
        return Err(Error::Decode("record header overruns".into()));
    }
    let mut rest = &body[header_len..];
    let mut out = Vec::with_capacity(kinds.len());
    for kind in kinds {
        // Serial type → length: fixed for 1..=9, (N-13)/2 for text (odd),
        // (N-14)/2 for blob (even, ≥ 12).
        let len = match kind {
            0 | 8 | 9 => 0,
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5 => 6,
            6 | 7 => 8,
            n if n >= 12 => ((n - 12) / 2) as usize,
            _ => return Err(Error::Decode(format!("serial type {kind}"))),
        };
        let head = rest.get(..len).unwrap_or(rest);
        rest = rest.get(len..).unwrap_or(&[]);
        out.push(match kind {
            0 => Value::Null,
            1..=6 => Value::Int(head.iter().fold(0i64, |acc, b| (acc << 8) | *b as i64)),
            7 => Value::Real(i64::from_be_bytes(pad8(head)) as f64),
            8 => Value::Int(0),
            9 => Value::Int(1),
            n if n % 2 == 1 => match String::from_utf8(decode_text(head, encoding)) {
                Ok(s) => Value::Text(s),
                Err(_) => Value::Blob(head.to_vec()),
            },
            _ => Value::Blob(head.to_vec()),
        });
    }
    Ok(out)
}

fn pad8(b: &[u8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    let n = b.len().min(8);
    out[..n].copy_from_slice(&b[..n]);
    out
}

fn decode_text(b: &[u8], encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => b.to_vec(),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let be = encoding == Encoding::Utf16Be;
            let units = b.chunks_exact(2).map(|c| {
                if be {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            });
            char::decode_utf16(units)
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
                .into_bytes()
        }
    }
}
