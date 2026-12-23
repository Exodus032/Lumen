//! Generated content: CSS counters (incl. the implicit `list-item`
//! counter), quotes and list-marker strings, resolved in tree order while
//! the box tree is built.

use std::sync::Arc;

use lumen_common::dom::{ElementData, Namespace, NodeId as DomId};
use lumen_common::style::{ComputedStyle, ContentItem, CounterChange, Display, ListStyleType};

/// The implicit list counter.
const LIST_ITEM: &str = "list-item";

/// One counter instance (CSS Lists 3 §4.4): visible to its originating
/// element, the element's descendants, its following siblings and their
/// descendants — i.e. until `scope_parent` (the originator's parent) closes.
#[derive(Debug)]
struct Counter {
    name: Arc<str>,
    value: i32,
    scope_parent: DomId,
}

/// Counter scopes and quote depth during the tree-order box-tree build.
/// Lives only for one `layout()` call.
#[derive(Debug, Default)]
pub(crate) struct Generated {
    /// Instances in scope, outermost first (a stack: scopes nest in tree order).
    counters: Vec<Counter>,
    quote_depth: u32,
    /// Element boxes being built, outermost first: the instance count when
    /// the box was entered and whether its subtree read or changed an
    /// instance created before that, or a quote ([`Self::open_box`]).
    frames: Vec<(usize, bool)>,
    /// An operation found no instance of its counter (or read every
    /// instance of one: `counters()`). In a box built on its own an outer
    /// instance could have been in scope ([`crate::memo`]).
    pub missed: bool,
}

/// The element's name if it is an HTML element (list defaults apply).
fn html_name(e: &ElementData) -> Option<&str> {
    (e.namespace == Namespace::Html).then_some(e.name.as_str())
}

fn mentions(changes: &Option<Arc<[CounterChange]>>, name: &str) -> bool {
    changes
        .as_ref()
        .is_some_and(|c| c.iter().any(|c| &*c.name == name))
}

impl Generated {
    /// An element box starts (before its element's own counter
    /// properties apply).
    pub fn open_box(&mut self) {
        self.frames.push((self.counters.len(), false));
    }

    /// The element box opened last ends (after [`Self::leave`]): whether
    /// counters cross its edge — its subtree read or changed an instance
    /// created before it, or an instance it created stays in scope after
    /// it (for its following siblings) — or quotes do: it has some, whose
    /// marks depend on the depth outside.
    pub fn close_box(&mut self) -> bool {
        let (len, touched) = self.frames.pop().expect("open box");
        touched || self.counters.len() > len
    }

    /// A quote (`open-quote`, `no-close-quote`, …) is used: every open box
    /// depends on the quote depth it is entered with.
    fn quoted(&mut self) {
        for f in &mut self.frames {
            f.1 = true;
        }
    }

    /// Instance `i` is read or changed: every open box entered after it
    /// was created depends on it.
    fn touch(&mut self, i: usize) {
        for f in &mut self.frames {
            if f.0 > i {
                f.1 = true;
            }
        }
    }

    /// The innermost instance of `name` (touched), or `None` (missed).
    fn find(&mut self, name: &str) -> Option<usize> {
        match self.counters.iter().rposition(|c| &*c.name == name) {
            Some(i) => {
                self.touch(i);
                Some(i)
            }
            None => {
                self.missed = true;
                None
            }
        }
    }

    /// `counter-reset`: a new instance, replacing one created by a previous
    /// sibling (counters do not nest among siblings).
    fn reset(&mut self, name: &Arc<str>, value: i32, scope_parent: DomId) {
        if let Some(i) = self.counters.iter().rposition(|c| c.name == *name)
            && self.counters[i].scope_parent == scope_parent
        {
            self.touch(i);
            self.counters[i].value = value;
            return;
        }
        self.counters.push(Counter {
            name: name.clone(),
            value,
            scope_parent,
        });
    }

    fn increment(&mut self, name: &Arc<str>, by: i32, scope_parent: DomId) {
        match self.find(name) {
            Some(i) => self.counters[i].value = self.counters[i].value.saturating_add(by),
            None => self.counters.push(Counter {
                name: name.clone(),
                value: by,
                scope_parent,
            }),
        }
    }

    fn set(&mut self, name: &Arc<str>, value: i32, scope_parent: DomId) {
        match self.find(name) {
            Some(i) => self.counters[i].value = value,
            None => self.counters.push(Counter {
                name: name.clone(),
                value,
                scope_parent,
            }),
        }
    }

    /// Apply an element's counter properties (reset, increment, set — in
    /// that order), including the HTML list defaults (`ol`/`ul`/`menu` reset
    /// `list-item`, `<ol start>`, `<li value>`) and the implicit `list-item`
    /// increment of `display: list-item`. `parent` is the element's parent
    /// (the scope of instances it creates).
    pub fn enter(&mut self, e: &ElementData, style: &ComputedStyle, parent: DomId) {
        let name = html_name(e);
        let is_list = matches!(name, Some("ol" | "ul" | "menu"));
        let list_item = style.display == Display::ListItem || style.inline_list_item;
        if style.counter_reset.is_none()
            && style.counter_increment.is_none()
            && style.counter_set.is_none()
            && !is_list
            && !list_item
        {
            return;
        }
        let li_name: Arc<str> = Arc::from(LIST_ITEM);
        if let Some(resets) = &style.counter_reset {
            for c in resets.iter() {
                self.reset(&c.name, c.value, parent);
            }
        }
        if is_list {
            let start = (name == Some("ol"))
                .then(|| e.attr("start").and_then(|v| v.trim().parse::<i32>().ok()))
                .flatten();
            let explicit = style
                .counter_reset
                .as_ref()
                .and_then(|r| r.iter().find(|c| &*c.name == LIST_ITEM).map(|c| c.value));
            match (explicit, start) {
                (None, s) => self.reset(&li_name, s.map_or(0, |s| s.saturating_sub(1)), parent),
                // `<ol start>` is a presentational hint over the UA reset of 0.
                (Some(0), Some(s)) => self.reset(&li_name, s.saturating_sub(1), parent),
                _ => {}
            }
        }
        if let Some(incs) = &style.counter_increment {
            for c in incs.iter() {
                self.increment(&c.name, c.value, parent);
            }
        }
        if list_item && !mentions(&style.counter_increment, LIST_ITEM) {
            self.increment(&li_name, 1, parent);
        }
        if let Some(sets) = &style.counter_set {
            for c in sets.iter() {
                self.set(&c.name, c.value, parent);
            }
        }
        if list_item
            && name == Some("li")
            && !mentions(&style.counter_set, LIST_ITEM)
            && let Some(v) = e.attr("value").and_then(|v| v.trim().parse::<i32>().ok())
        {
            self.set(&li_name, v, parent);
        }
    }

    /// Apply a pseudo-element's counter properties; its instances are
    /// scoped to the originating element `element`.
    pub fn enter_pseudo(&mut self, style: &ComputedStyle, element: DomId) {
        if let Some(resets) = &style.counter_reset {
            for c in resets.iter() {
                self.reset(&c.name, c.value, element);
            }
        }
        if let Some(incs) = &style.counter_increment {
            for c in incs.iter() {
                self.increment(&c.name, c.value, element);
            }
        }
        if let Some(sets) = &style.counter_set {
            for c in sets.iter() {
                self.set(&c.name, c.value, element);
            }
        }
    }

    /// `element` closes: instances created by its children go out of scope.
    pub fn leave(&mut self, element: DomId) {
        while self
            .counters
            .last()
            .is_some_and(|c| c.scope_parent == element)
        {
            self.counters.pop();
        }
    }

    /// Entering a layout boundary: quote nesting restarts at depth 0 inside
    /// it; returns the outer depth for [`Self::leave_boundary`].
    pub fn enter_boundary(&mut self) -> u32 {
        std::mem::take(&mut self.quote_depth)
    }

    /// Leaving a layout boundary: the outer quote depth continues as if
    /// the boundary's content had no quotes.
    pub fn leave_boundary(&mut self, outer: u32) {
        self.quote_depth = outer;
    }

    /// Current value of the innermost `list-item` counter.
    pub fn list_item(&mut self) -> i32 {
        self.find(LIST_ITEM).map_or(0, |i| self.counters[i].value)
    }

    /// The text of a `content` value (counters and quotes resolved).
    pub fn content_text(&mut self, items: &[ContentItem]) -> String {
        let mut out = String::new();
        for item in items {
            match item {
                ContentItem::Text(t) => out.push_str(t),
                ContentItem::Counter { name, style } => {
                    let v = self.find(name).map_or(0, |i| self.counters[i].value);
                    out.push_str(&format_counter(v, *style));
                }
                ContentItem::Counters {
                    name,
                    separator,
                    style,
                } => {
                    // Every instance in scope, outer ones too.
                    self.missed = true;
                    let mut first = true;
                    for i in 0..self.counters.len() {
                        if self.counters[i].name != *name {
                            continue;
                        }
                        self.touch(i);
                        if !first {
                            out.push_str(separator);
                        }
                        first = false;
                        out.push_str(&format_counter(self.counters[i].value, *style));
                    }
                    if first {
                        out.push_str(&format_counter(0, *style));
                    }
                }
                ContentItem::OpenQuote => {
                    self.quoted();
                    out.push_str(quote(self.quote_depth, true));
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    self.quoted();
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        out.push_str(quote(self.quote_depth, false));
                    }
                }
                ContentItem::NoOpenQuote => {
                    self.quoted();
                    self.quote_depth += 1;
                }
                ContentItem::NoCloseQuote => {
                    self.quoted();
                    self.quote_depth = self.quote_depth.saturating_sub(1);
                }
                // Images are boxes, not text (see `Builder::content_box`).
                ContentItem::Image(_) => {}
            }
        }
        out
    }
}

/// `quotes: auto` for English: “…” outside, ‘…’ nested.
fn quote(depth: u32, open: bool) -> &'static str {
    match (depth, open) {
        (0, true) => "\u{201C}",
        (0, false) => "\u{201D}",
        (_, true) => "\u{2018}",
        (_, false) => "\u{2019}",
    }
}

/// A counter value in a list style (`counter()` representation, no suffix).
pub(crate) fn format_counter(n: i32, kind: ListStyleType) -> String {
    use ListStyleType as L;
    match kind {
        L::None => String::new(),
        L::Disc => "\u{2022}".to_owned(),
        L::Circle => "\u{25E6}".to_owned(),
        L::Square => "\u{25AA}".to_owned(),
        L::DisclosureClosed => "\u{25B8}".to_owned(),
        L::DisclosureOpen => "\u{25BE}".to_owned(),
        L::Decimal => n.to_string(),
        L::LowerAlpha => alpha(n).to_lowercase(),
        L::UpperAlpha => alpha(n),
        L::LowerRoman => roman(n).to_lowercase(),
        L::UpperRoman => roman(n),
    }
}

/// The default `::marker` string of a list item.
pub(crate) fn marker_text(kind: ListStyleType, ordinal: i32) -> Option<String> {
    use ListStyleType as L;
    match kind {
        L::None => None,
        L::Disc | L::Circle | L::Square | L::DisclosureClosed | L::DisclosureOpen => {
            Some(format_counter(ordinal, kind) + " ")
        }
        _ => Some(format_counter(ordinal, kind) + ". "),
    }
}

fn alpha(n: i32) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut n = n as u32;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn roman(n: i32) -> String {
    if !(1..4000).contains(&n) {
        return n.to_string();
    }
    const TABLE: [(i32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut n = n;
    let mut out = String::new();
    for (v, s) in TABLE {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinals() {
        assert_eq!(alpha(1), "A");
        assert_eq!(alpha(26), "Z");
        assert_eq!(alpha(27), "AA");
        assert_eq!(roman(1994), "MCMXCIV");
        assert_eq!(
            marker_text(ListStyleType::Decimal, 3).as_deref(),
            Some("3. ")
        );
        assert_eq!(format_counter(4, ListStyleType::LowerRoman), "iv");
    }

    #[test]
    fn quotes_nest() {
        let mut g = Generated::default();
        let s = g.content_text(&[
            ContentItem::OpenQuote,
            ContentItem::OpenQuote,
            ContentItem::CloseQuote,
            ContentItem::CloseQuote,
            ContentItem::CloseQuote,
        ]);
        assert_eq!(s, "\u{201C}\u{2018}\u{2019}\u{201D}");
    }
}
