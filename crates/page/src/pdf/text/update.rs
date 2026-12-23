//! Incremental updates: objects appended to a file with a cross-reference
//! section of their own, the original bytes untouched. What the viewer
//! changes (form values) is saved this way, and Windows' renderer gets
//! what it cannot do itself the same way: a damaged file's rebuilt
//! cross-reference data, and AES-256 keys in the form it knows.

use std::collections::BTreeMap;
use std::rc::Rc;

use super::crypt::ObjectKey;
use super::file::{Entry, File};
use super::object::{Dict, Obj};

/// A new or changed object.
enum Body {
    /// Written as it is.
    Raw(Vec<u8>),
    Object(Obj),
    /// A stream: dictionary entries besides `/Length`, and its data.
    Stream(String, Vec<u8>),
}

pub(super) struct Update<'a> {
    file: &'a File,
    objects: BTreeMap<u32, Body>,
    next: u32,
    /// Replaces the trailer's `/Encrypt`.
    encrypt: Option<Vec<u8>>,
}

impl<'a> Update<'a> {
    pub fn new(file: &'a File) -> Update<'a> {
        Update {
            file,
            objects: BTreeMap::new(),
            next: file.first_free(),
            encrypt: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.encrypt.is_none()
    }

    fn number(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// Replace object `number`.
    pub fn set(&mut self, number: u32, object: Obj) {
        self.objects.insert(number, Body::Object(object));
    }

    /// Object `number` as this update leaves it.
    pub fn get(&self, number: u32) -> Obj {
        match self.objects.get(&number) {
            Some(Body::Object(o)) => o.clone(),
            _ => self.file.resolve(&Obj::Ref(number)),
        }
    }

    pub fn add_raw(&mut self, text: String) -> u32 {
        let number = self.number();
        self.objects.insert(number, Body::Raw(text.into_bytes()));
        number
    }

    pub fn add_object(&mut self, object: Obj) -> Obj {
        let number = self.number();
        self.objects.insert(number, Body::Object(object));
        Obj::Ref(number)
    }

    pub fn add_stream(&mut self, dict: String, data: Vec<u8>) -> u32 {
        let number = self.number();
        self.objects.insert(number, Body::Stream(dict, data));
        number
    }

    pub fn set_encrypt(&mut self, dict: String) {
        self.encrypt = Some(dict.into_bytes());
    }

    /// The bytes to append to the file. With `whole` the cross-reference
    /// section lists every object, for a file whose own is of no use.
    pub fn finish(self, whole: bool) -> Vec<u8> {
        let file = self.file;
        let start = file.data().len();
        let mut out = b"\n".to_vec();
        let mut entries: BTreeMap<u32, (Entry, u32)> = BTreeMap::new();
        if whole {
            entries.extend(file.all_entries());
        }
        for (&number, body) in &self.objects {
            let generation = file.generation(number);
            entries.insert(number, (Entry::At(start + out.len()), generation));
            out.extend(format!("{number} {generation} obj\n").bytes());
            let key = file.security().map(|security| ObjectKey {
                security,
                number,
                generation,
            });
            match body {
                Body::Raw(b) => out.extend_from_slice(b),
                Body::Object(o) => write(file, o, key.as_ref(), 0, &mut out),
                Body::Stream(dict, data) => {
                    let data = match &key {
                        Some(key) => key.encrypt_stream(data),
                        None => data.clone(),
                    };
                    out.extend(
                        format!("<< {dict} /Length {} >>\nstream\n", data.len()).bytes(),
                    );
                    out.extend(data);
                    out.extend_from_slice(b"\nendstream");
                }
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let (trailer, previous) = file.trailer();
        let mut tail = Vec::new();
        for (key, value) in [
            ("Root", &trailer.root),
            ("Info", &trailer.info),
            ("ID", &trailer.id),
            ("Encrypt", &trailer.encrypt),
        ] {
            let replaced = self.encrypt.as_ref().filter(|_| key == "Encrypt");
            if *value == Obj::Null && replaced.is_none() {
                continue;
            }
            tail.extend(format!(" /{key} ").bytes());
            match replaced {
                Some(dict) => tail.extend_from_slice(dict),
                None => write(file, value, None, 0, &mut tail),
            }
        }
        if let Some((at, _)) = previous.filter(|_| !whole) {
            tail.extend(format!(" /Prev {at}").bytes());
        }
        // The same form as the file's own.
        let packed = entries.values().any(|e| matches!(e.0, Entry::In { .. }));
        let stream = packed || !whole && previous.is_some_and(|p| p.1);
        let at = start + out.len();
        if stream {
            let number = self.next;
            entries.insert(number, (Entry::At(at), 0));
            let (mut index, mut rows) = (String::new(), Vec::new());
            for run in runs(&entries) {
                index += &format!("{} {} ", run[0].0, run.len());
                for (_, (entry, generation)) in run {
                    let (kind, a, b) = match entry {
                        Entry::Free => (0u8, 0, 65_535),
                        Entry::At(at) => (1, at as u64, generation),
                        Entry::In { stream, index } => (2, u64::from(stream), index),
                    };
                    rows.push(kind);
                    rows.extend(&a.to_be_bytes()[3..]);
                    rows.extend(&b.to_be_bytes()[1..]);
                }
            }
            out.extend(
                format!(
                    "{number} 0 obj\n<< /Type /XRef /Size {} /W [1 5 3] /Index [{index}] \
                     /Length {}",
                    number + 1,
                    rows.len()
                )
                .bytes(),
            );
            out.extend(tail);
            out.extend_from_slice(b" >>\nstream\n");
            out.extend(rows);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        } else {
            out.extend_from_slice(b"xref\n");
            if whole {
                entries.insert(0, (Entry::Free, 65_535));
            }
            for run in runs(&entries) {
                out.extend(format!("{} {}\n", run[0].0, run.len()).bytes());
                for (_, (entry, generation)) in run {
                    let (at, kind) = match entry {
                        Entry::At(at) => (at, 'n'),
                        _ => (0, 'f'),
                    };
                    out.extend(format!("{at:010} {generation:05} {kind} \n").bytes());
                }
            }
            out.extend(format!("trailer\n<< /Size {}", self.next).bytes());
            out.extend(tail);
            out.extend_from_slice(b" >>\n");
        }
        out.extend(format!("startxref\n{at}\n%%EOF\n").bytes());
        out
    }
}

/// Runs of consecutive object numbers.
fn runs(entries: &BTreeMap<u32, (Entry, u32)>) -> Vec<Vec<(u32, (Entry, u32))>> {
    let mut out: Vec<Vec<(u32, (Entry, u32))>> = Vec::new();
    for (&number, &entry) in entries {
        match out.last_mut() {
            Some(run) if run.last().is_some_and(|l| l.0 + 1 == number) => run.push((number, entry)),
            _ => out.push(vec![(number, entry)]),
        }
    }
    out
}

/// `dict` with the entries `changes` (`Null` removes one).
pub(super) fn with(dict: &Dict, changes: &[(&str, Obj)]) -> Obj {
    let mut entries: Vec<(Rc<[u8]>, Obj)> = dict
        .0
        .iter()
        .filter(|(k, _)| !changes.iter().any(|(c, _)| c.as_bytes() == &**k))
        .cloned()
        .collect();
    entries.extend(
        changes
            .iter()
            .filter(|(_, v)| *v != Obj::Null)
            .map(|(k, v)| (k.as_bytes().into(), v.clone())),
    );
    Obj::Dict(Rc::new(Dict(entries)))
}

/// `text` as a PDF text string: PDFDocEncoding when ASCII, else UTF-16BE.
pub(super) fn text_object(text: &str) -> Obj {
    if text.bytes().all(|b| (0x20..0x7F).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t')) {
        return Obj::Str(text.as_bytes().into());
    }
    let units = std::iter::once(0xFEFF).chain(text.encode_utf16());
    Obj::Str(units.flat_map(u16::to_be_bytes).collect())
}

pub(super) fn number(n: f64) -> String {
    let s = format!("{n:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn write_name(name: &[u8], out: &mut Vec<u8>) {
    out.push(b'/');
    for &b in name {
        if b.is_ascii_alphanumeric() || b"-_.+:*,".contains(&b) {
            out.push(b);
        } else {
            out.extend(format!("#{b:02X}").bytes());
        }
    }
}

/// Write `object`, its strings encrypted with `key`.
fn write(file: &File, object: &Obj, key: Option<&ObjectKey>, depth: u32, out: &mut Vec<u8>) {
    // The parser nests no deeper.
    if depth > 80 {
        out.extend_from_slice(b"null");
        return;
    }
    match object {
        Obj::Null | Obj::Op(_) => out.extend_from_slice(b"null"),
        Obj::Bool(b) => out.extend(b.to_string().bytes()),
        Obj::Num(n) => out.extend(number(*n).bytes()),
        Obj::Str(s) => {
            let encrypted = key.map(|k| k.encrypt_string(s));
            out.push(b'<');
            for b in encrypted.as_deref().unwrap_or(s) {
                out.extend(format!("{b:02X}").bytes());
            }
            out.push(b'>');
        }
        Obj::Name(n) => write_name(n, out),
        Obj::Array(a) => {
            out.push(b'[');
            for o in a.iter() {
                write(file, o, key, depth + 1, out);
                out.push(b' ');
            }
            out.push(b']');
        }
        Obj::Dict(d) => {
            out.extend_from_slice(b"<<");
            for (k, o) in &d.0 {
                write_name(k, out);
                out.push(b' ');
                write(file, o, key, depth + 1, out);
                out.push(b'\n');
            }
            out.extend_from_slice(b">>");
        }
        // Streams are objects of their own.
        Obj::Stream(s) => out.extend(format!("{} {} R", s.number, s.generation).bytes()),
        Obj::Ref(n) => out.extend(format!("{n} {} R", file.generation(*n)).bytes()),
    }
}
