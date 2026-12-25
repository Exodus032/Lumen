//! The file structure: cross-reference tables and streams (newest update
//! first), object streams, and the page tree. A file whose cross-reference
//! data is missing or wrong is scanned for its objects instead.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use super::cid;
use super::crypt::{ObjectKey, Refusal, Security};
use super::filter;
use super::object::{Dict, Lexer, Obj, Stream, is_space};

/// Most a single stream may decode to.
pub(super) const MAX_STREAM: usize = 32 << 20;
/// Cross-reference sections followed.
const MAX_SECTIONS: usize = 1024;
/// Largest object number (Acrobat's limit).
const MAX_OBJECT: usize = 8_388_607;
/// Most objects known.
const MAX_ENTRIES: usize = 1 << 21;
/// Pages listed.
const MAX_PAGES: usize = 200_000;
/// Nesting of objects needed to load one object, and of the page tree.
const MAX_NESTING: u32 = 16;
/// Most bytes decoded, parsed and searched for one page (or to open the
/// file).
const MAX_WORK: usize = 256 << 20;
/// Source bytes of parsed objects kept.
const OBJECT_CACHE: usize = 4 << 20;
/// Bytes of decoded object streams kept.
const OBJECT_STREAM_CACHE: usize = 8 << 20;

/// Where an object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Free,
    At(usize),
    /// Entry `index` of object stream `stream`.
    In {
        stream: u32,
        index: u32,
    },
}

/// A decoded object stream: its data and its objects' (number, offset).
struct ObjectStream {
    data: Vec<u8>,
    objects: Vec<(u32, usize)>,
}

/// What a scan of the whole file found.
#[derive(Default)]
struct Scan {
    entries: HashMap<u32, Entry>,
    /// `trailer.root` is any catalog found when no trailer names one.
    trailer: Trailer,
}

/// What the newest trailer that has them says besides the catalog.
#[derive(Clone, Default)]
pub(super) struct Trailer {
    pub root: Obj,
    pub encrypt: Obj,
    pub id: Obj,
    pub info: Obj,
}

impl Trailer {
    fn fill(&mut self, dict: &Dict) {
        for (own, key) in [
            (&mut self.root, "Root"),
            (&mut self.encrypt, "Encrypt"),
            (&mut self.id, "ID"),
            (&mut self.info, "Info"),
        ] {
            if *own == Obj::Null {
                *own = dict.get(key).clone();
            }
        }
    }
}

/// Why a file has no text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    /// No page tree to be found.
    NoPdf,
    Encrypted(Refusal),
}

/// A page and the attributes it inherits.
#[derive(Clone)]
pub(super) struct Page {
    /// Object number (0: written inline in the tree).
    pub number: u32,
    dict: Option<Rc<Dict>>,
    inherited: Rc<Inherited>,
}

#[derive(Clone, Default)]
struct Inherited {
    resources: Obj,
    media_box: Obj,
    crop_box: Obj,
    rotate: Obj,
}

pub(super) struct File {
    bytes: Arc<Vec<u8>>,
    /// Offset of the `%PDF` header (offsets count from it).
    base: usize,
    entries: HashMap<u32, Entry>,
    trailer: Trailer,
    /// Where the newest cross-reference section is, if it was usable.
    sections_at: Option<usize>,
    security: Option<Security>,
    scanned: OnceCell<Scan>,
    scanning: Cell<bool>,
    cid_tables: cid::Tables,
    objects: RefCell<(HashMap<u32, Obj>, usize)>,
    object_streams: RefCell<(HashMap<u32, Rc<ObjectStream>>, usize)>,
    /// Objects being loaded right now (a cycle reads as null).
    loading: RefCell<Vec<u32>>,
    nesting: Cell<u32>,
    /// The last search for `endstream`: from where, and where it is.
    end_search: Cell<(usize, usize)>,
    /// Bytes decoded and searched since [`File::begin`].
    work: Cell<usize>,
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(i) = hay.get(from..)?.iter().position(|&b| b == first) {
        let at = from + i;
        if hay[at..].starts_with(needle) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

impl File {
    /// Read the structure of `bytes`, unlocked with `password`.
    pub fn open(bytes: Arc<Vec<u8>>, password: &str) -> Result<File, OpenError> {
        let head = &bytes[..bytes.len().min(1024)];
        let base = find(head, b"%PDF").unwrap_or(0);
        let mut file = File {
            bytes,
            base,
            entries: HashMap::new(),
            trailer: Trailer::default(),
            sections_at: None,
            security: None,
            scanned: OnceCell::new(),
            scanning: Cell::new(false),
            cid_tables: cid::Tables::default(),
            objects: RefCell::default(),
            object_streams: RefCell::default(),
            loading: RefCell::default(),
            nesting: Cell::new(0),
            end_search: Cell::new((usize::MAX, 0)),
            work: Cell::new(0),
        };
        file.sections_at = file.read_sections();
        file.unlock(password)?;
        if file.catalog().is_none() {
            // No usable cross-reference data.
            file.begin();
            file.sections_at = None;
            let scan = file.scan();
            let (trailer, found) = (scan.trailer.clone(), scan.entries.clone());
            file.trailer = trailer;
            file.entries.extend(found);
            file.unlock(password)?;
            if file.catalog().is_none() {
                // Object streams of an encrypted file could not be read
                // before it was unlocked.
                file.scanned = OnceCell::new();
                file.objects = RefCell::default();
                let found = file.scan().entries.clone();
                file.entries.extend(found);
                file.forget();
                file.catalog().ok_or(OpenError::NoPdf)?;
            }
        }
        Ok(file)
    }

    /// Drop what was read so far (with other keys or entries).
    fn forget(&mut self) {
        self.objects = RefCell::default();
        self.object_streams = RefCell::default();
    }

    /// Work out the keys of an encrypted file.
    fn unlock(&mut self, password: &str) -> Result<(), OpenError> {
        self.security = None;
        self.forget();
        let dict = self.resolve(&self.trailer.encrypt);
        let Some(dict) = dict.dict() else {
            return Ok(());
        };
        let id = self.resolve(&self.trailer.id);
        let id = id.array().first().map(|o| self.resolve(o));
        let id = id.as_ref().and_then(Obj::string).unwrap_or(&[]);
        let value = |d: &Dict, key: &str| self.value(d, key);
        let security = Security::unlock(dict, value, id, password).map_err(OpenError::Encrypted)?;
        self.security = Some(security);
        self.forget();
        Ok(())
    }

    /// The trailer, and the newest cross-reference section if it is of use:
    /// where it is and whether it is a stream.
    pub fn trailer(&self) -> (&Trailer, Option<(usize, bool)>) {
        let section = self.sections_at.map(|at| {
            let mut lexer = Lexer::new(self.data(), at);
            lexer.skip_space();
            (at, !self.data()[lexer.pos..].starts_with(b"xref"))
        });
        (&self.trailer, section)
    }

    /// A number no object has.
    pub fn first_free(&self) -> u32 {
        self.entries.keys().max().map_or(1, |n| n + 1)
    }

    /// The generation of object `number` (0 for a new one).
    pub fn generation(&self, number: u32) -> u32 {
        match self.entries.get(&number) {
            Some(&Entry::At(offset)) if self.charge(0) => {
                let mut lexer = Lexer::new(self.data(), offset);
                let own = lexer.object().and_then(|o| o.index()) == Some(number as usize);
                let generation = lexer.object().filter(|_| own).and_then(|o| o.index());
                // (Whatever is at a wrong offset can be long.)
                self.charge(lexer.pos.saturating_sub(offset));
                generation.map_or(0, |g| g.min(65_535) as u32)
            }
            _ => 0,
        }
    }

    /// Every object there is, with its generation.
    pub fn all_entries(&self) -> impl Iterator<Item = (u32, (Entry, u32))> + '_ {
        self.entries
            .iter()
            .filter(|(_, e)| **e != Entry::Free)
            .map(|(&n, &e)| (n, (e, self.generation(n))))
    }

    pub fn cid_tables(&self) -> &cid::Tables {
        &self.cid_tables
    }

    pub fn security(&self) -> Option<&Security> {
        self.security.as_ref()
    }

    /// Whether the file's own cross-reference data leads to its pages.
    pub fn sound(&self) -> bool {
        self.sections_at.is_some()
    }

    /// The raw data of `stream`, decrypted.
    pub fn stream_data(&self, stream: &Stream) -> Option<Cow<'_, [u8]>> {
        let raw = self.data().get(stream.start..stream.end)?;
        let Some(security) = &self.security else {
            return Some(raw.into());
        };
        let kind = stream.dict.get("Type");
        let own_filter = || {
            let filter = self.value(&stream.dict, "Filter");
            filter.is_name("Crypt") || filter.array().first().is_some_and(|f| f.is_name("Crypt"))
        };
        if kind.is_name("XRef")
            || kind.is_name("Metadata") && security.plain_metadata
            || own_filter()
        {
            return Some(raw.into());
        }
        let key = ObjectKey {
            security,
            number: stream.number,
            generation: stream.generation,
        };
        self.charge(raw.len()).then(|| key.stream(raw).into())
    }

    pub fn data(&self) -> &[u8] {
        &self.bytes[self.base..]
    }

    /// A new page: its work starts from zero.
    pub fn begin(&self) {
        self.work.set(0);
    }

    /// Count `bytes` of work; `false` once a page has used up its share.
    pub fn charge(&self, bytes: usize) -> bool {
        let work = self.work.get().saturating_add(bytes);
        self.work.set(work);
        work <= MAX_WORK
    }

    /// The document catalog, if it leads to pages.
    pub fn catalog(&self) -> Option<Rc<Dict>> {
        let root = self.resolve(&self.trailer.root);
        let root = root.dict()?;
        self.value(root, "Pages").dict()?;
        Some(root.clone())
    }

    /// `key` of `dict`, references followed.
    pub fn value(&self, dict: &Dict, key: &str) -> Obj {
        self.resolve(dict.get(key))
    }

    /// `obj`, references followed.
    pub fn resolve(&self, obj: &Obj) -> Obj {
        let mut obj = obj.clone();
        for _ in 0..MAX_NESTING {
            let Obj::Ref(n) = obj else { return obj };
            obj = self.object(n);
        }
        Obj::Null
    }

    fn object(&self, number: u32) -> Obj {
        if let Some(o) = self.objects.borrow().0.get(&number) {
            return o.clone();
        }
        if self.nesting.get() >= MAX_NESTING
            || self.loading.borrow().contains(&number)
            || !self.charge(0)
        {
            return Obj::Null;
        }
        self.nesting.set(self.nesting.get() + 1);
        self.loading.borrow_mut().push(number);
        let loaded = self
            .entries
            .get(&number)
            .and_then(|&e| self.load(number, e))
            .or_else(|| {
                // Wrong offsets: where the object really is.
                if self.scanning.get() {
                    return None;
                }
                let entry = *self.entries.get(&number)?;
                let found = *self.scan().entries.get(&number)?;
                (entry != Entry::Free && found != entry)
                    .then(|| self.load(number, found))
                    .flatten()
            });
        self.loading.borrow_mut().pop();
        self.nesting.set(self.nesting.get() - 1);
        let (object, size) = loaded.unwrap_or((Obj::Null, 0));
        // Without work left it may have read as missing: other pages try
        // again.
        if !self.charge(size) || self.scanning.get() {
            return object;
        }
        let mut cache = self.objects.borrow_mut();
        if cache.1 > OBJECT_CACHE {
            *cache = Default::default();
        }
        cache.1 += size + 64;
        cache.0.insert(number, object.clone());
        object
    }

    /// Object `number` at `entry` and the source bytes it takes.
    fn load(&self, number: u32, entry: Entry) -> Option<(Obj, usize)> {
        match entry {
            Entry::Free => None,
            Entry::At(offset) => {
                let (n, object, end) = self.indirect(offset)?;
                (n == number).then_some((object, end - offset))
            }
            Entry::In { stream, index } => {
                let stream = self.object_stream(stream)?;
                let at = stream
                    .objects
                    .get(index as usize)
                    .filter(|o| o.0 == number)
                    .or_else(|| {
                        self.charge(stream.objects.len());
                        stream.objects.iter().find(|o| o.0 == number)
                    })?
                    .1;
                let mut lexer = Lexer::new(&stream.data, at);
                let object = lexer.object()?;
                Some((object, lexer.pos.saturating_sub(at)))
            }
        }
    }

    /// The indirect object starting at `offset`: its number, value and end.
    fn indirect(&self, offset: usize) -> Option<(u32, Obj, usize)> {
        let data = self.data();
        if offset >= data.len() {
            return None;
        }
        let mut lexer = Lexer::new(data, offset);
        let mut header = || {
            let number = lexer.object()?.index().filter(|&n| n <= MAX_OBJECT)?;
            let generation = lexer.object()?.index()? as u32;
            (lexer.object()?.is_op("obj")).then_some((number, generation))
        };
        let Some((number, generation)) = header() else {
            // (Many entries may lead to the same long thing.)
            self.charge(lexer.pos - offset);
            return None;
        };
        lexer.key = self.security.as_ref().map(|security| ObjectKey {
            security,
            number: number as u32,
            generation,
        });
        let object = lexer.object()?;
        let Obj::Dict(dict) = object else {
            return Some((number as u32, object, lexer.pos));
        };
        lexer.skip_space();
        if !data[lexer.pos..].starts_with(b"stream") {
            return Some((number as u32, Obj::Dict(dict), lexer.pos));
        }
        let mut start = lexer.pos + 6;
        if data.get(start) == Some(&b'\r') {
            start += 1;
        }
        if data.get(start) == Some(&b'\n') {
            start += 1;
        }
        let end = self.stream_end(&dict, start);
        let stream = Stream {
            number: number as u32,
            generation,
            dict,
            start,
            end,
        };
        Some((number as u32, Obj::Stream(Rc::new(stream)), lexer.pos))
    }

    /// Where the stream data from `start` ends: `/Length` when `endstream`
    /// follows it, else the next `endstream`.
    fn stream_end(&self, dict: &Dict, start: usize) -> usize {
        let data = self.data();
        if let Some(end) = self
            .value(dict, "Length")
            .index()
            .and_then(|len| start.checked_add(len))
            && let Some(rest) = data.get(end..)
        {
            let space = rest.iter().take(4).take_while(|&&b| is_space(b)).count();
            if rest[space..].starts_with(b"endstream") || rest[space..].starts_with(b"endobj") {
                return end;
            }
        }
        let start = start.min(data.len());
        let (from, found) = self.end_search.get();
        let mut end = if (from..=found).contains(&start) {
            found
        } else if self.charge(0) {
            let end = find(&data[start..], b"endstream").map_or(data.len(), |i| start + i);
            self.charge(end - start);
            self.end_search.set((start, end));
            end
        } else {
            start
        };
        // The end of line before `endstream` is not data.
        if end > start && data[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && data[end - 1] == b'\r' {
            end -= 1;
        }
        end
    }

    fn object_stream(&self, number: u32) -> Option<Rc<ObjectStream>> {
        if let Some(s) = self.object_streams.borrow().0.get(&number) {
            return Some(s.clone());
        }
        let object = self.object(number);
        let stream = object.stream()?;
        let count = self.value(&stream.dict, "N").index()?;
        let first = self.value(&stream.dict, "First").index()?;
        let data = filter::decode(self, stream, MAX_STREAM)?;
        let mut objects = Vec::new();
        let mut lexer = Lexer::new(data.get(..first)?, 0);
        while objects.len() < count {
            let (Some(n), Some(at)) = (
                lexer.object().and_then(|o| o.index()),
                lexer.object().and_then(|o| o.index()),
            ) else {
                break;
            };
            objects.push((
                u32::try_from(n).unwrap_or(u32::MAX),
                first.saturating_add(at),
            ));
        }
        let decoded = Rc::new(ObjectStream { data, objects });
        let mut cache = self.object_streams.borrow_mut();
        if cache.1 > OBJECT_STREAM_CACHE {
            *cache = Default::default();
        }
        cache.1 += decoded.data.len();
        cache.0.insert(number, decoded.clone());
        Some(decoded)
    }

    // --- cross-reference sections ------------------------------------------

    /// Follow the sections from `startxref`; where the first one is.
    fn read_sections(&mut self) -> Option<usize> {
        let data = self.data();
        let tail = data.len().saturating_sub(4096);
        let start = data[tail..]
            .windows(9)
            .rposition(|w| w == b"startxref")
            .and_then(|i| Lexer::new(data, tail + i + 9).object())
            .and_then(|o| o.index())?;
        let mut queue = vec![start];
        let mut seen = HashSet::new();
        while let Some(offset) = queue.pop() {
            if !seen.insert(offset) || seen.len() > MAX_SECTIONS || !self.charge(0) {
                continue;
            }
            let Some(trailer) = self.read_section(offset) else {
                continue;
            };
            self.trailer.fill(&trailer);
            // The hybrid file's stream comes before the older sections.
            queue.extend(trailer.get("Prev").index());
            queue.extend(trailer.get("XRefStm").index());
        }
        (self.trailer.root != Obj::Null).then_some(start)
    }

    /// The section at `offset` (its entries fill gaps); its trailer.
    fn read_section(&mut self, offset: usize) -> Option<Rc<Dict>> {
        let bytes = self.bytes.clone();
        let data = &bytes[self.base..];
        let mut lexer = Lexer::new(data, offset);
        lexer.skip_space();
        if !data[lexer.pos..].starts_with(b"xref") {
            let (_, object, _) = self.indirect(lexer.pos)?;
            let stream = object.stream()?;
            self.read_xref_stream(stream)?;
            return Some(stream.dict.clone());
        }
        lexer.pos += 4;
        let trailer = self.read_table(&mut lexer);
        self.charge(lexer.pos.saturating_sub(offset));
        trailer
    }

    /// The table after `xref`; its trailer.
    fn read_table(&mut self, lexer: &mut Lexer) -> Option<Rc<Dict>> {
        loop {
            let head = lexer.object()?;
            if head.is_op("trailer") {
                return lexer.object()?.dict().cloned();
            }
            let first = head.index()?;
            let count = lexer.object()?.index()?;
            for i in 0..count {
                let at = lexer.pos;
                let (Some(offset), Some(_), Some(Obj::Op(kind))) = (
                    lexer.object()?.index(),
                    lexer.object()?.index(),
                    lexer.object(),
                ) else {
                    // Fewer entries than announced.
                    lexer.pos = at;
                    break;
                };
                let entry = match &*kind {
                    b"n" => Entry::At(offset),
                    b"f" => Entry::Free,
                    _ => {
                        lexer.pos = at;
                        break;
                    }
                };
                self.add(first.saturating_add(i), entry);
            }
        }
    }

    fn read_xref_stream(&mut self, stream: &Stream) -> Option<()> {
        let widths: Vec<usize> = self
            .value(&stream.dict, "W")
            .array()
            .iter()
            .map(|w| w.index().filter(|&w| w <= 8))
            .collect::<Option<_>>()?;
        let &[w0, w1, w2] = widths.as_slice() else {
            return None;
        };
        let row = w0 + w1 + w2;
        if row == 0 {
            return None;
        }
        let index = self.value(&stream.dict, "Index");
        let size = self.value(&stream.dict, "Size").index().unwrap_or(0);
        let sections: Vec<usize> = match index.array() {
            [] => vec![0, size],
            a => a.iter().map(|o| o.index().unwrap_or(0)).collect(),
        };
        let data = filter::decode(self, stream, MAX_STREAM)?;
        let mut rows = data.chunks_exact(row);
        let number = |b: &[u8]| b.iter().fold(0u64, |v, &b| v << 8 | u64::from(b));
        for pair in sections.chunks_exact(2) {
            for i in 0..pair[1] {
                let Some(r) = rows.next() else {
                    return Some(());
                };
                let kind = if w0 == 0 { 1 } else { number(&r[..w0]) };
                let a = number(&r[w0..w0 + w1]);
                let b = number(&r[w0 + w1..]);
                let entry = match kind {
                    0 => Entry::Free,
                    1 => Entry::At(usize::try_from(a).unwrap_or(usize::MAX)),
                    2 => Entry::In {
                        stream: u32::try_from(a).unwrap_or(u32::MAX),
                        index: u32::try_from(b).unwrap_or(u32::MAX),
                    },
                    _ => continue,
                };
                self.add(pair[0].saturating_add(i), entry);
            }
        }
        Some(())
    }

    /// Record an entry unless a newer section has one.
    fn add(&mut self, number: usize, entry: Entry) {
        if number <= MAX_OBJECT && self.entries.len() < MAX_ENTRIES {
            self.entries.entry(number as u32).or_insert(entry);
        }
    }

    /// Every `N G obj` of the file (the last definition of each number),
    /// the objects of its object streams and its trailer (once).
    fn scan(&self) -> &Scan {
        self.scanned.get_or_init(|| {
            self.scanning.set(true);
            let data = self.data();
            let mut scan = Scan::default();
            let mut streams = Vec::new();
            let mut from = 0;
            // The end of the last trailer: one inside it is part of it.
            let mut trailer_end = 0;
            while let Some(i) = data[from..].iter().position(|&b| b == b'o' || b == b't') {
                let at = from + i;
                from = at + 1;
                if data[at..].starts_with(b"trailer") {
                    if at >= trailer_end {
                        let mut lexer = Lexer::new(data, at + 7);
                        if let Some(o) = lexer.object()
                            && let Some(d) = o.dict()
                        {
                            scan.add_trailer(d);
                        }
                        trailer_end = lexer.pos;
                    }
                    continue;
                }
                if !data[at..].starts_with(b"obj") {
                    continue;
                }
                let Some((number, start)) = object_header(&data[..at]) else {
                    continue;
                };
                if scan.entries.len() < MAX_ENTRIES {
                    scan.entries.insert(number, Entry::At(start));
                }
                let mut lexer = Lexer::new(data, at + 3);
                lexer.skip_space();
                if !data[lexer.pos..].starts_with(b"<<") {
                    continue;
                }
                let Some(object) = lexer.object() else { break };
                from = lexer.pos.max(from);
                let Some(dict) = object.dict() else { continue };
                let kind = dict.get("Type");
                if kind.is_name("XRef") {
                    scan.add_trailer(dict);
                } else if kind.is_name("ObjStm") {
                    streams.push(number);
                } else if kind.is_name("Catalog") && scan.trailer.root == Obj::Null {
                    scan.trailer.root = Obj::Ref(number);
                }
            }
            for number in streams {
                let Some(&Entry::At(offset)) = scan.entries.get(&number) else {
                    continue;
                };
                // Only the header: the data is decoded when needed.
                let Some((_, Obj::Stream(stream), _)) = self.indirect(offset) else {
                    continue;
                };
                let first = stream.dict.get("First").index().unwrap_or(0);
                let Some(head) = filter::decode(self, &stream, first.min(MAX_STREAM)) else {
                    continue;
                };
                let mut lexer = Lexer::new(&head, 0);
                let mut index = 0;
                while let Some(n) = lexer.object().and_then(|o| o.index()) {
                    if lexer.object().is_none() {
                        break;
                    }
                    if n <= MAX_OBJECT && scan.entries.len() < MAX_ENTRIES {
                        let entry = Entry::In {
                            stream: number,
                            index,
                        };
                        scan.entries.entry(n as u32).or_insert(entry);
                    }
                    index += 1;
                }
            }
            self.scanning.set(false);
            scan
        })
    }

    // --- pages -----------------------------------------------------------------

    /// Every page in order.
    pub fn pages(&self) -> Vec<Page> {
        self.begin();
        let mut out = Vec::new();
        let Some(catalog) = self.catalog() else {
            return out;
        };
        let mut seen = HashSet::new();
        // Nodes still to visit, the next one last.
        let mut stack = vec![(
            catalog.get("Pages").clone(),
            Rc::new(Inherited::default()),
            0,
        )];
        while let Some((node, inherited, depth)) = stack.pop() {
            let number = match node {
                Obj::Ref(n) if !seen.insert(n) => continue,
                Obj::Ref(n) => n,
                _ => 0,
            };
            let object = self.resolve(&node);
            let Some(dict) = object.dict() else { continue };
            let kids = self.value(dict, "Kids");
            if kids.array().is_empty() || dict.get("Type").is_name("Page") {
                if dict.get("Type").is_name("Pages") {
                    continue;
                }
                out.push(Page {
                    number,
                    dict: (number == 0).then(|| dict.clone()),
                    inherited,
                });
                if out.len() >= MAX_PAGES {
                    break;
                }
                continue;
            }
            if depth >= 64 || stack.len() + kids.array().len() > MAX_PAGES * 2 {
                continue;
            }
            let own = |key: &str, from: &Obj| match dict.get(key) {
                Obj::Null => from.clone(),
                o => o.clone(),
            };
            let inherited = Rc::new(Inherited {
                resources: own("Resources", &inherited.resources),
                media_box: own("MediaBox", &inherited.media_box),
                crop_box: own("CropBox", &inherited.crop_box),
                rotate: own("Rotate", &inherited.rotate),
            });
            stack.extend(
                kids.array()
                    .iter()
                    .rev()
                    .map(|k| (k.clone(), inherited.clone(), depth + 1)),
            );
        }
        out
    }

    /// `page`'s own dictionary.
    pub fn page_dict(&self, page: &Page) -> Rc<Dict> {
        match &page.dict {
            Some(d) => d.clone(),
            None => self
                .resolve(&Obj::Ref(page.number))
                .dict()
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// `page`'s attribute `key`, its own or inherited.
    pub fn page_value(&self, page: &Page, key: &str) -> Obj {
        match self.value(&self.page_dict(page), key) {
            Obj::Null => self.resolve(match key {
                "Resources" => &page.inherited.resources,
                "MediaBox" => &page.inherited.media_box,
                "CropBox" => &page.inherited.crop_box,
                "Rotate" => &page.inherited.rotate,
                _ => &Obj::Null,
            }),
            own => own,
        }
    }
}

impl Scan {
    fn add_trailer(&mut self, dict: &Dict) {
        // The last one counts.
        let older = std::mem::take(&mut self.trailer);
        self.trailer.fill(dict);
        for (own, old) in [
            (&mut self.trailer.root, older.root),
            (&mut self.trailer.encrypt, older.encrypt),
            (&mut self.trailer.id, older.id),
            (&mut self.trailer.info, older.info),
        ] {
            if *own == Obj::Null {
                *own = old;
            }
        }
    }
}

/// The `N G ` before an `obj` keyword at the end of `before`: the number
/// and where it starts.
fn object_header(before: &[u8]) -> Option<(u32, usize)> {
    let back = |end: usize, f: &dyn Fn(u8) -> bool| {
        end - before[..end].iter().rev().take_while(|&&b| f(b)).count()
    };
    let digit = |b: u8| b.is_ascii_digit();
    let a = back(before.len(), &is_space);
    let b = back(a, &digit);
    let c = back(b, &is_space);
    let d = back(c, &digit);
    if b == a || c == b || d == c {
        return None;
    }
    let number: usize = std::str::from_utf8(&before[d..c]).ok()?.parse().ok()?;
    (number <= MAX_OBJECT).then_some((number as u32, d))
}
