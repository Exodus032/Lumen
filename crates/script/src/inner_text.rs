//! `innerText`: the rendered text collection steps of HTML §3.2.7 with
//! Chrome's details (its `ElementInnerTextCollector`): white space collapsed
//! as the element's lines collapse it, `text-transform` applied, `<br>` and
//! table structure as line breaks and tabs, blank lines around `<p>`.

use std::collections::HashMap;

use lumen_common::dom::{Document, ElementData, Namespace, NodeData, NodeId};
use lumen_common::style::{Display, Float, Position, TextTransform, Visibility, WhiteSpace};

use crate::shared::Shared;

/// What the collection needs of an element's style.
#[derive(Clone, Copy)]
struct Style {
    display: Display,
    visible: bool,
    transform: TextTransform,
    space: WhiteSpace,
    out_of_flow: bool,
    /// `content-visibility: hidden`.
    empty: bool,
}

pub(crate) fn inner_text(sh: &Shared, id: NodeId) -> String {
    let style = |n: NodeId| sh.host.borrow_mut().computed_style(n, None);
    // An element that is not being rendered (it or an ancestor is
    // `display: none`, or it is not in the document) returns its text content.
    // (From the top: what is below an undisplayed one has no style yet.)
    let around: Vec<NodeId> = sh.with_doc(|d| {
        std::iter::once(id)
            .chain(d.ancestors(id))
            .take_while(|&n| d.node(n).is_element())
            .collect()
    });
    let unscripted =
        |n: NodeId| sh.with_doc(|d| d.scripting && d.element(n).is_some_and(|e| e.is("noscript")));
    for &n in around.iter().rev() {
        if unscripted(n) || style(n).is_none_or(|s| s.display == Display::None) {
            return sh.with_doc(|d| d.text_content(id));
        }
    }
    if sh.host.borrow_mut().concealed(id) {
        return String::new();
    }
    // Nothing below an undisplayed element is styled: those styles would be
    // computed one by one on demand (CNN reads large hidden menus).
    let mut styles = HashMap::new();
    let mut stack = vec![id];
    while let Some(n) = stack.pop() {
        if unscripted(n) || sh.with_doc(|d| d.in_closed_details(n)) {
            continue;
        }
        let Some(s) = style(n).filter(|s| s.display != Display::None) else {
            continue;
        };
        styles.insert(
            n,
            Style {
                display: s.display,
                visible: s.visibility == Visibility::Visible,
                transform: s.text_transform,
                space: s.white_space,
                out_of_flow: s.float != Float::None
                    || matches!(s.position, Position::Absolute | Position::Fixed),
                empty: s.containment.skips_contents,
            },
        );
        if s.containment.skips_contents {
            continue;
        }
        sh.with_doc(|d| {
            if d.element(n)
                .is_some_and(|e| !hides_content(e) && !is_select(e))
            {
                stack.extend(rendered_children(d, n).filter(|&c| d.node(c).is_element()));
            }
        });
    }
    sh.with_doc(|d| {
        let mut c = Collector {
            doc: d,
            styles: &styles,
            text: String::new(),
            breaks: Vec::new(),
            space: Space::Start,
            in_word: false,
        };
        c.contents(id);
        c.finish()
    })
}

/// The children that can have boxes: a shadow host's only through a slot.
fn rendered_children(doc: &Document, id: NodeId) -> impl Iterator<Item = NodeId> {
    let host = doc.shadow_root(id).is_some();
    // (Of a closed one its summary.)
    let closed = doc
        .element(id)
        .is_some_and(|e| e.is("details") && !e.has_attr("open"));
    doc.children(id)
        .filter(move |&c| !closed || doc.node(c).is_element())
        .filter(move |&c| !host || doc.assigned_slot(c).is_some())
}

/// Replaced elements and controls: their children are fallback content or a
/// value, not rendered text.
fn hides_content(e: &ElementData) -> bool {
    e.namespace == Namespace::Html
        && matches!(
            e.name.as_str(),
            "audio"
                | "canvas"
                | "embed"
                | "iframe"
                | "img"
                | "input"
                | "meter"
                | "progress"
                | "textarea"
                | "video"
        )
}

fn is_select(e: &ElementData) -> bool {
    e.namespace == Namespace::Html && e.name == "select"
}

/// Where the collection is in the current line's white space.
#[derive(Clone, Copy, PartialEq)]
enum Space {
    /// At the start of a block or line: collapsible spaces vanish.
    Start,
    /// After the collapsible space at this offset of the text: further ones
    /// vanish, and it does too if the line ends here.
    After(usize),
    Content,
}

struct Collector<'a> {
    doc: &'a Document,
    styles: &'a HashMap<NodeId, Style>,
    text: String,
    /// Required line breaks: offset in the text and count.
    breaks: Vec<(usize, u8)>,
    space: Space,
    /// The last character belongs to a word (`text-transform: capitalize`).
    in_word: bool,
}

impl Collector<'_> {
    fn contents(&mut self, id: NodeId) {
        let doc = self.doc;
        let (Some(&style), Some(element)) = (self.styles.get(&id), doc.element(id)) else {
            return;
        };
        if is_select(element) {
            return self.options(id);
        }
        if hides_content(element) || style.empty {
            return;
        }
        // Only `<text>` and `<foreignObject>` show the text in an SVG image.
        let text_shows = style.visible
            && (element.namespace != Namespace::Svg
                || std::iter::once(id)
                    .chain(doc.ancestors(id))
                    .map_while(|n| doc.element(n).filter(|e| e.namespace == Namespace::Svg))
                    .any(|e| matches!(e.name.as_str(), "text" | "foreignObject")));
        // White space between these boxes makes no box of its own.
        let structural = matches!(
            style.display,
            Display::Table
                | Display::InlineTable
                | Display::TableRowGroup
                | Display::TableRow
                | Display::Flex
                | Display::InlineFlex
                | Display::Grid
                | Display::InlineGrid
        );
        for child in rendered_children(doc, id) {
            if doc.in_closed_details(child) {
                continue;
            }
            match &doc.node(child).data {
                NodeData::Text(t) => {
                    if text_shows && !(structural && t.chars().all(is_space)) {
                        self.push(t, style);
                    }
                }
                NodeData::Element(e) => self.element(child, e),
                _ => {}
            }
        }
    }

    fn element(&mut self, id: NodeId, e: &ElementData) {
        let Some(&style) = self.styles.get(&id) else {
            return;
        };
        let html = e.namespace == Namespace::Html;
        if html && e.name == "br" {
            if style.visible {
                self.end_line();
                self.text.push('\n');
            }
            return;
        }
        if e.namespace == Namespace::Svg && matches!(e.name.as_str(), "title" | "desc" | "metadata")
        {
            return;
        }
        let atomic = match style.display {
            Display::Contents => return self.contents(id),
            Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable => true,
            Display::Inline => {
                hides_content(e) || (e.namespace == Namespace::Svg && e.name == "svg")
            }
            _ => false,
        };
        let block = match style.display {
            Display::Block
            | Display::ListItem
            | Display::Flex
            | Display::Grid
            | Display::Table
            | Display::TableCaption => true,
            Display::Inline => e.namespace == Namespace::Svg && e.name == "text",
            _ => false,
        };
        let breaks = match (html && e.name == "p", style.visible) {
            (_, false) => 0,
            (true, _) => 2,
            (false, _) => u8::from(block && !atomic),
        };
        // Floats and positioned boxes leave the line around them as it is.
        let around = (style.out_of_flow || atomic).then_some(self.space);
        if around.is_some() {
            self.space = Space::Start;
        } else if breaks != 0 || !style.display.is_inline_level() {
            self.end_line();
        }
        if breaks != 0 {
            self.breaks.push((self.text.len(), breaks));
        }
        self.contents(id);
        if around.is_some() || breaks != 0 || !style.display.is_inline_level() {
            self.end_line();
        }
        if style.visible && style.display == Display::TableCell && self.followed_by_cell(id) {
            self.text.push('\t');
        }
        if style.visible && style.display == Display::TableRow && self.followed_by_row(id) {
            self.text.push('\n');
        }
        if breaks != 0 {
            self.breaks.push((self.text.len(), breaks));
        }
        if style.out_of_flow {
            self.space = around.unwrap_or(Space::Start);
        } else if atomic {
            self.space = Space::Content;
            self.in_word = false;
        }
    }

    /// A `<select>`'s options, one per line.
    fn options(&mut self, select: NodeId) {
        for id in self.doc.descendants(select) {
            if self.doc.element(id).is_some_and(|e| e.name == "option") {
                self.breaks.push((self.text.len(), 1));
                let text = self.doc.text_content(id);
                for (i, word) in text.split_ascii_whitespace().enumerate() {
                    if i > 0 {
                        self.text.push(' ');
                    }
                    self.text.push_str(word);
                }
                self.breaks.push((self.text.len(), 1));
            }
        }
    }

    fn followed_by_cell(&self, id: NodeId) -> bool {
        self.later_siblings(id)
            .any(|(_, s)| s.display == Display::TableCell)
    }

    fn followed_by_row(&self, id: NodeId) -> bool {
        let has_row = |group: NodeId| {
            self.doc
                .children(group)
                .filter_map(|c| self.styles.get(&c))
                .any(|s| s.display == Display::TableRow)
        };
        let follows = |id| {
            self.later_siblings(id).any(|(n, s)| match s.display {
                Display::TableRow => true,
                Display::TableRowGroup => has_row(n),
                _ => false,
            })
        };
        follows(id)
            || self.doc.node(id).parent().is_some_and(|p| {
                let group = |s: &Style| s.display == Display::TableRowGroup;
                self.styles.get(&p).is_some_and(group) && follows(p)
            })
    }

    fn later_siblings(&self, id: NodeId) -> impl Iterator<Item = (NodeId, &Style)> {
        std::iter::successors(self.doc.node(id).next_sibling(), |&n| {
            self.doc.node(n).next_sibling()
        })
        .filter_map(|n| Some((n, self.styles.get(&n)?)))
    }

    /// A line or block ends: a collapsible space there vanishes.
    fn end_line(&mut self) {
        if let Space::After(at) = self.space {
            self.text.remove(at);
            for (offset, _) in self.breaks.iter_mut().rev() {
                if *offset <= at {
                    break;
                }
                *offset -= 1;
            }
        }
        self.space = Space::Start;
        self.in_word = false;
    }

    fn push(&mut self, text: &str, style: Style) {
        for c in text.chars() {
            if c == '\n' && style.space.preserves_newlines() {
                self.end_line();
                self.text.push('\n');
            } else if is_space(c) && style.space.collapses_spaces() {
                if self.space == Space::Content {
                    self.space = Space::After(self.text.len());
                    self.text.push(' ');
                    self.in_word = false;
                }
            } else {
                self.space = Space::Content;
                match style.transform {
                    TextTransform::Uppercase => self.text.extend(c.to_uppercase()),
                    TextTransform::Lowercase => self.text.extend(c.to_lowercase()),
                    TextTransform::Capitalize if !self.in_word => {
                        self.text.extend(c.to_uppercase());
                    }
                    _ => self.text.push(c),
                }
                self.in_word =
                    c.is_alphanumeric() || c == '_' || (self.in_word && matches!(c, '\'' | '’'));
            }
        }
    }

    /// The text with every run of required breaks as its largest count of
    /// newlines; those at either end vanish.
    fn finish(mut self) -> String {
        self.end_line();
        let mut out = String::with_capacity(self.text.len() + self.breaks.len());
        let mut done = 0;
        for run in self.breaks.chunk_by(|a, b| a.0 == b.0) {
            let at = run[0].0;
            if at == 0 || at == self.text.len() {
                continue;
            }
            out.push_str(&self.text[done..at]);
            done = at;
            for _ in 0..run.iter().map(|r| r.1).max().unwrap_or(0) {
                out.push('\n');
            }
        }
        out.push_str(&self.text[done..]);
        out
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}
