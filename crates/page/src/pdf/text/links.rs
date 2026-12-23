//! Link annotations: web addresses and places in the document.

use std::rc::Rc;

use super::object::{Dict, Obj};
use super::{Reader, View};

/// Links read of one page, and nodes visited for a named destination.
const MAX_LINKS: usize = 4096;
const MAX_NAME_NODES: usize = 4096;
/// Longest web address (bytes).
const MAX_URL: usize = 16 << 10;

/// A clickable rectangle (units of [`super::Char`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub x0: u16,
    pub x1: u16,
    pub y0: u16,
    pub y1: u16,
    pub target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Url(Box<str>),
    /// A page (0-based) and how far down it (1/65535 of its height).
    Page {
        index: u32,
        top: u16,
    },
}

impl Link {
    pub fn bytes(&self) -> usize {
        let text = match &self.target {
            Target::Url(url) => url.len(),
            Target::Page { .. } => 0,
        };
        size_of::<Link>() + text
    }
}

/// `v` of `size` as a fraction of 65535.
pub(super) fn fraction(v: f64, size: f64) -> u16 {
    ((v / size).clamp(0.0, 1.0) * 65_535.0).round() as u16
}

impl Reader {
    /// The links of a page shown as `view`.
    pub(super) fn links(&self, page: &Dict, view: &View) -> Vec<Link> {
        let annotations = self.file.value(page, "Annots");
        let mut out = Vec::new();
        for o in annotations.array().iter().take(MAX_LINKS) {
            let o = self.file.resolve(o);
            if let Some(link) = o.dict().and_then(|d| self.link(d, view)) {
                out.push(link);
            }
        }
        out
    }

    fn link(&self, dict: &Dict, view: &View) -> Option<Link> {
        if !self.file.value(dict, "Subtype").is_name("Link") {
            return None;
        }
        let r = self.rect(dict)?;
        let target = self.target(dict)?;
        let (a, b) = (view.matrix.apply(r[0], r[1]), view.matrix.apply(r[2], r[3]));
        Some(Link {
            x0: fraction(a.0.min(b.0), view.width),
            x1: fraction(a.0.max(b.0), view.width),
            y0: fraction(view.height - a.1.max(b.1), view.height),
            y1: fraction(view.height - a.1.min(b.1), view.height),
            target,
        })
    }

    /// Where a link or an outline item leads.
    pub(super) fn target(&self, dict: &Dict) -> Option<Target> {
        let action = self.file.value(dict, "A");
        match action.dict() {
            Some(a) if self.file.value(a, "S").is_name("URI") => {
                let uri = self.file.value(a, "URI");
                let uri = uri.string().filter(|u| u.len() <= MAX_URL)?;
                let uri = String::from_utf8_lossy(uri).trim().to_owned();
                (!uri.is_empty() && self.keep(uri.len())).then(|| Target::Url(uri.into()))
            }
            Some(a) if self.file.value(a, "S").is_name("GoTo") => {
                self.destination(&self.file.value(a, "D"))
            }
            Some(_) => None,
            None => self.destination(&self.file.value(dict, "Dest")),
        }
    }

    /// A destination: an array, or the name of one.
    fn destination(&self, o: &Obj) -> Option<Target> {
        let mut found = match o {
            Obj::Name(n) => self.named(n)?,
            Obj::Str(s) => self.named(s)?,
            o => o.clone(),
        };
        if let Obj::Dict(d) = &found {
            found = self.file.value(d, "D");
        }
        let array = found.array();
        let index = match array.first()? {
            Obj::Ref(n) => *self.numbers.get(n)?,
            // Some writers give the page number.
            o => u32::try_from(o.index()?).ok()?,
        };
        let page = self.pages.get(index as usize)?;
        let view = self.view(page);
        let number = |i: usize| array.get(i).and_then(|o| self.file.resolve(o).num());
        let kind = array.get(1).and_then(Obj::name).unwrap_or_default();
        let (x, y) = match kind {
            b"XYZ" => (number(2), number(3)),
            b"FitH" | b"FitBH" => (None, number(2)),
            b"FitR" => (number(2), number(5)),
            _ => (None, None),
        };
        let top = y.map_or(0, |y| {
            let (_, y) = view.matrix.apply(x.unwrap_or(0.0), y);
            fraction(view.height - y, view.height)
        });
        Some(Target::Page { index, top })
    }

    /// The destination called `name`: in the catalog's `/Dests`, or its
    /// name tree.
    fn named(&self, name: &[u8]) -> Option<Obj> {
        let catalog = self.file.catalog()?;
        if let Some(d) = self.file.value(&catalog, "Dests").dict()
            && let Ok(key) = std::str::from_utf8(name)
            && *d.get(key) != Obj::Null
        {
            return Some(self.file.value(d, key));
        }
        let names = self.file.value(&catalog, "Names");
        let mut node = self.file.value(names.dict()?, "Dests");
        // Down the tree by the nodes' limits.
        let mut visited = 0;
        loop {
            let dict: Rc<Dict> = node.dict()?.clone();
            let leaf = self.file.value(&dict, "Names");
            if !self.file.charge(leaf.array().len()) {
                return None;
            }
            if let Some(pair) = leaf
                .array()
                .chunks_exact(2)
                .find(|p| self.file.resolve(&p[0]).string() == Some(name))
            {
                return Some(self.file.resolve(&pair[1]));
            }
            let kids = self.file.value(&dict, "Kids");
            node = kids.array().iter().find_map(|k| {
                visited += 1;
                if visited > MAX_NAME_NODES {
                    return None;
                }
                let kid = self.file.resolve(k);
                let limits = self.file.value(kid.dict()?, "Limits");
                let [low, high] = limits.array() else {
                    return None;
                };
                let (low, high) = (self.file.resolve(low), self.file.resolve(high));
                (low.string()? <= name && name <= high.string()?).then_some(kid)
            })?;
        }
    }
}
