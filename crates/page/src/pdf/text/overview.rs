//! What the viewer shows about a document beside its pages: the outline,
//! the attached files and the document properties.

use std::collections::HashSet;

use super::file::MAX_STREAM;
use super::links::Target;
use super::object::{Dict, Obj};
use super::{Reader, filter, text_string};

/// Outline entries read, and their nesting.
const MAX_ITEMS: usize = 20_000;
const MAX_DEPTH: u16 = 64;
/// Longest text of a title or property (characters).
const MAX_TEXT: usize = 4096;
/// Attached files listed, and nodes visited for them.
const MAX_FILES: usize = 1000;
const MAX_NODES: usize = 4096;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OutlineItem {
    pub title: String,
    /// 0 at the top; an item's children follow it one deeper.
    pub depth: u16,
    pub target: Option<Target>,
}

/// Everything about the document but its pages.
#[derive(Debug, Default)]
pub(crate) struct Overview {
    pub outline: Vec<OutlineItem>,
    /// Names of the attached files.
    pub files: Vec<String>,
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub created: String,
    pub modified: String,
    pub creator: String,
    pub producer: String,
    pub version: String,
    /// "Fast web view".
    pub linearized: bool,
}

fn clean(raw: &[u8]) -> String {
    let text = text_string(&raw[..raw.len().min(4 * MAX_TEXT)]);
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ").chars().take(MAX_TEXT).collect()
}

/// `D:20240102030405+01'00'` as `1/2/24, 3:04:05 AM`, in the time zone it
/// was written in; as it is when it is no date.
fn date(raw: &str) -> String {
    let digits = raw.strip_prefix("D:").unwrap_or(raw).as_bytes();
    let number = |at: usize, len: usize, default: u32| -> Option<u32> {
        let Some(part) = digits.get(at..at + len) else {
            return Some(default);
        };
        if !part[0].is_ascii_digit() {
            return Some(default);
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let read = || {
        let year = digits
            .first_chunk::<4>()
            .filter(|y| y.iter().all(u8::is_ascii_digit))
            .and_then(|_| number(0, 4, 0))?;
        let (month, day) = (number(4, 2, 1)?, number(6, 2, 1)?);
        let (hour, minute, second) = (number(8, 2, 0)?, number(10, 2, 0)?, number(12, 2, 0)?);
        ((1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60)
            .then(|| {
                format!(
                    "{month}/{day}/{:02}, {}:{minute:02}:{second:02} {}",
                    year % 100,
                    (hour + 11) % 12 + 1,
                    if hour < 12 { "AM" } else { "PM" }
                )
            })
    };
    read().unwrap_or_else(|| raw.to_owned())
}

impl Reader {
    pub fn overview(&self) -> Overview {
        self.begin();
        let info = self.file.resolve(&self.file.trailer().0.info);
        let empty = Dict::default();
        let info = info.dict().map_or(&empty, |d| d);
        let text = |key: &str| {
            let value = self.file.value(info, key);
            value.string().map(clean).unwrap_or_default()
        };
        let catalog = self.file.catalog();
        // An update may have raised the version of the header.
        let version = catalog
            .as_ref()
            .and_then(|c| Some(self.file.value(c, "Version").name()?.to_vec()))
            .or_else(|| {
                let line = self.file.data().get(..8)?.strip_prefix(b"%PDF-")?;
                Some(line.to_vec())
            })
            .filter(|v| matches!(v.as_slice(), [b'1'..=b'2', b'.', b'0'..=b'9']))
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_default();
        let head = &self.file.data()[..self.file.data().len().min(1024)];
        Overview {
            outline: self.outline(),
            files: self.files().into_iter().map(|f| f.0).collect(),
            title: text("Title"),
            author: text("Author"),
            subject: text("Subject"),
            keywords: text("Keywords"),
            created: date(&text("CreationDate")),
            modified: date(&text("ModDate")),
            creator: text("Creator"),
            producer: text("Producer"),
            version,
            linearized: head.windows(11).any(|w| w == b"/Linearized"),
        }
    }

    fn outline(&self) -> Vec<OutlineItem> {
        let mut out = Vec::new();
        let Some(catalog) = self.file.catalog() else {
            return out;
        };
        let outlines = self.file.value(&catalog, "Outlines");
        let Some(root) = outlines.dict() else {
            return out;
        };
        let mut seen = HashSet::new();
        // Items still to visit, the next one last.
        let mut stack = vec![(root.get("First").clone(), 0u16)];
        while let Some((node, depth)) = stack.pop() {
            if out.len() >= MAX_ITEMS {
                break;
            }
            // Only references can lead back.
            if let Obj::Ref(n) = node
                && !seen.insert(n)
            {
                continue;
            }
            let object = self.file.resolve(&node);
            let Some(item) = object.dict() else { continue };
            let title = self.file.value(item, "Title");
            let title = title.string().map(clean).unwrap_or_default();
            if !self.keep(64 + title.len()) {
                break;
            }
            stack.push((item.get("Next").clone(), depth));
            if depth < MAX_DEPTH {
                stack.push((item.get("First").clone(), depth + 1));
            }
            out.push(OutlineItem {
                title,
                depth,
                target: self.target(item),
            });
        }
        out
    }

    /// The attached files: names and file specifications.
    fn files(&self) -> Vec<(String, Obj)> {
        let mut out = Vec::new();
        let Some(catalog) = self.file.catalog() else {
            return out;
        };
        let names = self.file.value(&catalog, "Names");
        let Some(names) = names.dict() else {
            return out;
        };
        let mut stack = vec![names.get("EmbeddedFiles").clone()];
        let mut visited = 0;
        while let Some(node) = stack.pop() {
            visited += 1;
            if visited > MAX_NODES || out.len() >= MAX_FILES {
                break;
            }
            let node = self.file.resolve(&node);
            let Some(dict) = node.dict() else { continue };
            let kids = self.file.value(dict, "Kids");
            stack.extend(kids.array().iter().rev().take(MAX_NODES).cloned());
            let leaf = self.file.value(dict, "Names");
            for pair in leaf.array().chunks_exact(2).take(MAX_FILES) {
                let spec = self.file.resolve(&pair[1]);
                let Some(d) = spec.dict() else { continue };
                let name = ["UF", "F"]
                    .iter()
                    .find_map(|key| {
                        let name = self.file.value(d, key);
                        name.string().map(clean).filter(|n| !n.is_empty())
                    })
                    .or_else(|| self.file.resolve(&pair[0]).string().map(clean))
                    .filter(|n| self.keep(n.len()));
                out.push((name.unwrap_or_default(), spec));
            }
        }
        out.truncate(MAX_FILES);
        out
    }

    /// Attached file `index` ([`Overview::files`]); `None` if it is not
    /// there or too large.
    pub fn attachment(&self, index: usize) -> Option<Vec<u8>> {
        self.begin();
        let (_, spec) = self.files().into_iter().nth(index)?;
        let versions = self.file.value(spec.dict()?, "EF");
        let versions = versions.dict()?;
        let stream = ["UF", "F"]
            .iter()
            .map(|key| self.file.value(versions, key))
            .find_map(|o| o.stream().cloned())?;
        let data = filter::decode(&self.file, &stream, MAX_ATTACHMENT)?;
        (data.len() < MAX_ATTACHMENT).then_some(data)
    }
}

/// Largest attached file that is saved.
const MAX_ATTACHMENT: usize = 100_000_000;
const _: () = assert!(MAX_ATTACHMENT > MAX_STREAM);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_as_chrome_shows_them() {
        assert_eq!(date("D:20240102030405+01'00'"), "1/2/24, 3:04:05 AM");
        assert_eq!(date("D:20061231125959Z"), "12/31/06, 12:59:59 PM");
        assert_eq!(date("20240607"), "6/7/24, 12:00:00 AM");
        assert_eq!(date("D:2024"), "1/1/24, 12:00:00 AM");
        assert_eq!(date("yesterday"), "yesterday");
        assert_eq!(date("D:20249902"), "D:20249902");
        assert_eq!(date(""), "");
        assert_eq!(date("D:20é4"), "D:20é4");
    }
}
