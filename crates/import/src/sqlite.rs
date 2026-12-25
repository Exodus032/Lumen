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

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use lumen_common::{Error, Result};

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const WAL_MAGIC: &[u8; 4] = b"\x37\x7f\x06\x82";
/// Columns of a record (SQLite's own limit): a `NULL` takes one byte in the
/// file.
const MAX_COLUMNS: usize = 32_767;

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

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Real(n) => Some(*n),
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
    schema: Schema,
}

/// What a `CREATE TABLE` statement says that rows do not.
#[derive(Clone, Debug, Default, PartialEq)]
struct Schema {
    columns: Vec<Column>,
    /// The column that is another name of the rowid (`INTEGER PRIMARY KEY`):
    /// its value in a record is `NULL`.
    rowid: Option<usize>,
    /// `WITHOUT ROWID`: the rows are in an index.
    without_rowid: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Column {
    name: String,
    /// REAL affinity: whole numbers are stored as integers.
    real: bool,
    /// The value of rows written before the column was added.
    default: Value,
}

/// An open database.
#[derive(Debug)]
pub struct Db {
    file: File,
    page_size: usize,
    usable: usize,
    encoding: Encoding,
    wal: Option<Wal>,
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

/// Windows: another process opened the file without sharing it.
const ERROR_SHARING_VIOLATION: i32 = 32;
/// The end of the error for a file another program holds.
pub const IN_USE: &str = "in use by another program; close it and try again";

impl Db {
    /// Open `path` read-only, honouring a `-wal` sidecar next to it.
    pub fn open(path: &Path) -> Result<Db> {
        let mut file = File::open(path).map_err(|e| {
            // A running Chromium holds its cookie file exclusively.
            if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                Error::Io(format!("{}: {IN_USE}", path.display()))
            } else {
                Error::Io(format!("{}: {e}", path.display()))
            }
        })?;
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
        let mut out = Vec::new();
        self.walk(1, |_, record| {
            if let [kind, name, _, root, sql, ..] = record
                && kind.as_str() == Some("table")
                && let Some(name) = name.as_str().filter(|n| !n.starts_with("sqlite_"))
                && let Some(root) = root.as_i64().and_then(|r| u32::try_from(r).ok())
            {
                out.push(Table {
                    name: name.to_owned(),
                    root,
                    schema: sql.as_str().map(Schema::parse).unwrap_or_default(),
                });
            }
            true
        })?;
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
        if t.schema.without_rowid {
            return Err(Error::Decode(format!("{table} is WITHOUT ROWID")));
        }
        let columns = &t.schema.columns;
        let picks: Vec<Option<usize>> = wanted
            .iter()
            .map(|w| columns.iter().position(|c| c.name.eq_ignore_ascii_case(w)))
            .collect();
        let mut row = Vec::with_capacity(picks.len());
        self.walk(t.root, |rowid, record| {
            row.clear();
            row.extend(picks.iter().map(|pick| {
                let Some(i) = *pick else { return Value::Null };
                match record.get(i) {
                    Some(Value::Null) if t.schema.rowid == Some(i) => Value::Int(rowid),
                    Some(Value::Int(n)) if columns[i].real => Value::Real(*n as f64),
                    Some(value) => value.clone(),
                    None => columns[i].default.clone(),
                }
            }));
            f(&row)
        })
    }

    /// Call `f` for the rowid and record of every row of the table b-tree at
    /// `root`, in key order, until it returns `false`.
    fn walk(&mut self, root: u32, mut f: impl FnMut(i64, &[Value]) -> bool) -> Result<()> {
        // A page belongs to one place of one table, so a file that uses one
        // twice is corrupt: following it could go round in circles or read
        // the same bytes for every record.
        let mut seen = HashSet::from([root]);
        let mut stack = vec![root];
        while let Some(page_no) = stack.pop() {
            let base = base_of(page_no);
            let page = self.read_page(page_no)?;
            let (kind, ptrs) = self.page_header(&page, base)?;
            match kind {
                PageKind::InteriorTable => {
                    // Cells hold left children; the page's rightmost pointer
                    // follows the 12-byte header. Push back-to-front so the
                    // LIFO stack yields ascending key order.
                    let children = ptrs.into_iter().chain([base + 8]);
                    for at in children.rev() {
                        let child = page
                            .get(at..at + 4)
                            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                            .ok_or_else(|| Error::Decode("short interior cell".into()))?;
                        once(&mut seen, child)?;
                        stack.push(child);
                    }
                }
                PageKind::LeafTable => {
                    let mut free = page.len();
                    for cell in ptrs {
                        let (rowid, payload) = self.payload(&page, cell, &mut free, &mut seen)?;
                        if !f(rowid, &decode_record(&payload, self.encoding)?) {
                            return Ok(());
                        }
                    }
                }
                PageKind::InteriorIndex | PageKind::LeafIndex => {
                    return Err(Error::Decode("index page in a table".into()));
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
                let read = file
                    .stream_position()
                    .map_or(0, |p| p.saturating_sub(offset));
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

    /// The rowid and payload of the leaf cell at `cell` of `page`, with its overflow
    /// chain. `free`: bytes of the page no cell has used yet; `seen`: see
    /// [`Self::walk`].
    fn payload(
        &mut self,
        page: &[u8],
        cell: usize,
        free: &mut usize,
        seen: &mut HashSet<u32>,
    ) -> Result<(i64, Vec<u8>)> {
        if cell >= page.len() {
            return Err(Error::Decode("cell outside page".into()));
        }
        let (payload_len, n) = varint(&page[cell..])?;
        // Table leaf cells carry the rowid varint before the record.
        let (rowid, rowid_len) = varint(&page[cell + n..])?;
        let start = cell + n + rowid_len;
        let local = local_payload(payload_len, self.usable);
        let payload_len = payload_len as usize;
        let take = local.min(page.len() - start);
        *free = free
            .checked_sub(n + rowid_len + take)
            .ok_or_else(|| Error::Decode("overlapping cells".into()))?;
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
            once(seen, page_no)?;
            let page = self.read_page(page_no)?;
            // Overflow pages are a bare chain: leader + bytes.
            let want = (payload_len - payload.len()).min(self.usable - 4);
            payload.extend_from_slice(&page[4..4 + want]);
            next = Some(u32::from_be_bytes([page[0], page[1], page[2], page[3]]));
        }
        Ok((rowid as i64, payload))
    }
}

/// Note that page `page_no` is used, which it must not be yet.
fn once(seen: &mut HashSet<u32>, page_no: u32) -> Result<()> {
    if seen.insert(page_no) {
        Ok(())
    } else {
        Err(Error::Decode(format!("page {page_no} used twice")))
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
        let len = file.metadata().ok()?.len();
        let mut frames = HashMap::new();
        // Frames of a transaction whose commit frame has not been seen yet.
        let mut pending = Vec::new();
        let mut offset = 32u64;
        // Frame: 24-byte header (page no, db size, salts, checksum) + page.
        let frame_len = 24 + page_size as u64;
        let mut frame = [0u8; 24];
        while offset + frame_len <= len
            && file.seek(SeekFrom::Start(offset)).is_ok()
            && file.read_exact(&mut frame).is_ok()
        {
            let page_no = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
            if page_no == 0 || frame[8..16] != header[16..24] {
                break; // stale frames left over past a checkpoint
            }
            pending.push((page_no, offset + 24));
            // Only a transaction's last frame carries the database size.
            if frame[4..8] != [0; 4] {
                frames.extend(pending.drain(..));
            }
            offset += frame_len;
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
    if k <= max_local {
        k as usize
    } else {
        min_local as usize
    }
}

/// A word, name, string or sign of an SQL statement.
#[derive(Clone, Debug, PartialEq)]
struct Token {
    text: String,
    /// `"a"`, `[a]`, `` `a` `` or `'a'`: never a keyword.
    quoted: bool,
}

impl Token {
    fn is(&self, word: &str) -> bool {
        !self.quoted && self.text.eq_ignore_ascii_case(word)
    }
}

/// Split SQL into tokens, without its comments.
fn tokens(sql: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = sql;
    while let Some(first) = rest.chars().next() {
        let (text, len) = match first {
            '-' if rest.starts_with("--") => {
                rest = rest.split_once('\n').map_or("", |(_, r)| r);
                continue;
            }
            '/' if rest.starts_with("/*") => {
                rest = rest[2..].split_once("*/").map_or("", |(_, r)| r);
                continue;
            }
            '"' | '`' | '\'' | '[' => {
                let close = if first == '[' { ']' } else { first };
                let mut text = String::new();
                let mut inside = rest[1..].char_indices().peekable();
                let mut len = rest.len();
                while let Some((at, c)) = inside.next() {
                    if c != close {
                        text.push(c);
                    } else if first != '[' && inside.next_if(|(_, c)| *c == close).is_some() {
                        // Twice is once.
                        text.push(c);
                    } else {
                        len = at + 2;
                        break;
                    }
                }
                rest = &rest[len..];
                out.push(Token { text, quoted: true });
                continue;
            }
            c if c.is_ascii_whitespace() => {
                rest = &rest[1..];
                continue;
            }
            c if is_word(c) => {
                let len = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
                (&rest[..len], len)
            }
            c => (&rest[..c.len_utf8()], c.len_utf8()),
        };
        out.push(Token {
            text: text.to_owned(),
            quoted: false,
        });
        rest = &rest[len..];
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '.')
}

impl Schema {
    /// The columns of a `CREATE TABLE` statement in the order of the records.
    fn parse(sql: &str) -> Schema {
        let tokens = tokens(sql);
        let mut out = Schema::default();
        let Some(open) = tokens.iter().position(|t| t.is("(")) else {
            return out;
        };
        let mut depth = 0u32;
        let mut parts = vec![Vec::new()];
        let mut rest = tokens[open + 1..].iter();
        for token in rest.by_ref() {
            if token.is("(") {
                depth += 1;
            } else if token.is(")") {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if depth == 0 && token.is(",") {
                parts.push(Vec::new());
                continue;
            }
            parts.last_mut().expect("never empty").push(token);
        }
        // `WITHOUT ROWID`, `STRICT`: in any order.
        out.without_rowid = rest.any(|t| t.is("without"));

        let mut key = None;
        let mut whole = Vec::new();
        for part in &parts {
            let Some((name, about)) = part.split_first() else {
                continue;
            };
            let constraint = ["constraint", "primary", "unique", "check", "foreign"];
            if constraint.iter().any(|w| name.is(w)) {
                // `PRIMARY KEY (a)`: one column.
                let at = part.iter().position(|t| t.is("primary"));
                if let Some([_, _, open, column, close, ..]) = at.map(|at| &part[at..])
                    && open.is("(")
                    && (close.is(")") || close.is("asc") || close.is("desc"))
                {
                    key = Some(column.text.clone());
                }
                continue;
            }
            let kind: Vec<&str> = about
                .iter()
                .take_while(|t| {
                    let ends = [
                        "constraint",
                        "primary",
                        "not",
                        "null",
                        "unique",
                        "check",
                        "default",
                        "collate",
                        "references",
                        "generated",
                        "as",
                        "(",
                    ];
                    !ends.iter().any(|w| t.is(w))
                })
                .map(|t| t.text.as_str())
                .collect();
            let kind = kind.join(" ").to_ascii_uppercase();
            let has = |words: &[&str]| words.iter().any(|w| kind.contains(w));
            let own = about
                .windows(2)
                .position(|w| w[0].is("primary") && w[1].is("key"));
            if let Some(at) = own
                && kind == "INTEGER"
                && !about.get(at + 2).is_some_and(|t| t.is("desc"))
            {
                out.rowid = Some(out.columns.len());
            }
            whole.push(kind == "INTEGER");
            out.columns.push(Column {
                name: name.text.clone(),
                real: has(&["REAL", "FLOA", "DOUB"])
                    && !has(&["INT", "CHAR", "CLOB", "TEXT", "BLOB"]),
                default: default_value(about),
            });
        }
        if let Some(key) = key {
            let named = |c: &Column| c.name.eq_ignore_ascii_case(&key);
            out.rowid = out.columns.iter().position(named).filter(|&i| whole[i]);
        }
        out
    }
}

/// The literal behind `DEFAULT` in a column's definition.
fn default_value(about: &[&Token]) -> Value {
    let Some(at) = about.iter().position(|t| t.is("default")) else {
        return Value::Null;
    };
    let mut rest = about[at + 1..].iter().filter(|t| !t.is("(") && !t.is("+"));
    let Some(mut token) = rest.next() else {
        return Value::Null;
    };
    let negative = token.is("-");
    if negative {
        let Some(number) = rest.next() else {
            return Value::Null;
        };
        token = number;
    }
    if token.quoted {
        return Value::Text(token.text.clone());
    }
    let sign = if negative { "-" } else { "" };
    let text = format!("{sign}{}", token.text);
    if token.is("true") || token.is("false") {
        Value::Int(token.is("true").into())
    } else if let Ok(n) = text.parse() {
        Value::Int(n)
    } else if token
        .text
        .starts_with(|c: char| c.is_ascii_digit() || c == '.')
    {
        text.parse().map_or(Value::Null, Value::Real)
    } else {
        Value::Null
    }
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
        if kinds.len() == MAX_COLUMNS {
            return Err(Error::Decode("too many columns".into()));
        }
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
            1..=6 => Value::Int(integer(head)),
            // (SQLite has no NaN: it reads as NULL.)
            7 => match f64::from_be_bytes(pad8(head)) {
                n if n.is_nan() => Value::Null,
                n => Value::Real(n),
            },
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

/// A big-endian integer in two's complement.
fn integer(b: &[u8]) -> i64 {
    let first = if b.first().is_some_and(|b| b & 0x80 != 0) {
        -1
    } else {
        0
    };
    b.iter().fold(first, |acc, b| (acc << 8) | i64::from(*b))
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
