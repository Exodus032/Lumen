//! Fragments of the plain kind, parsed straight into the document's nodes.
//!
//! Most of what script sets as `innerHTML` is well-formed markup of ordinary
//! elements, where the rules of the tree builder (implied ends, misnesting,
//! tables, foreign content, raw text) have nothing to say: each tag makes a
//! node where it stands. Everything else, and everything in doubt, is left to
//! html5ever, which has to make the same of what is accepted here
//! (`tests/quick.rs`).

use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData, NodeId};

/// What the tree builder would ask about a tag.
type Kind = u16;
/// Ends an open `<p>`.
const BLOCK: Kind = 1;
/// Nothing above it is ended by a list item in it.
const SCOPE: Kind = 1 << 1;
const P: Kind = 1 << 2;
const ITEM: Kind = 1 << 3;
/// `<dd>` and `<dt>`.
const ENTRY: Kind = 1 << 4;
const HEADING: Kind = 1 << 5;
const LINK: Kind = 1 << 6;
const BUTTON: Kind = 1 << 7;
const VOID: Kind = 1 << 8;
const PLAIN: Kind = 0;

fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "div" | "address" | "dialog" => BLOCK,
        "article" | "aside" | "blockquote" | "center" | "details" | "dir" | "dl" | "fieldset"
        | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "main" | "menu" | "nav"
        | "ol" | "search" | "section" | "summary" | "ul" => BLOCK | SCOPE,
        "p" => BLOCK | P,
        "li" => BLOCK | ITEM | SCOPE,
        "dd" | "dt" => BLOCK | ENTRY | SCOPE,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => BLOCK | HEADING | SCOPE,
        "a" => LINK,
        "button" => BUTTON | SCOPE,
        "hr" => BLOCK | VOID,
        "area" | "br" | "img" | "input" | "source" | "track" | "wbr" => VOID,
        "abbr" | "audio" | "b" | "bdi" | "bdo" | "big" | "canvas" | "cite" | "code" | "data"
        | "del" | "dfn" | "em" | "font" | "i" | "ins" | "kbd" | "label" | "map" | "mark"
        | "meter" | "output" | "picture" | "progress" | "q" | "s" | "samp" | "slot" | "small"
        | "span" | "strike" | "strong" | "sub" | "sup" | "time" | "tt" | "u" | "var" | "video" => {
            PLAIN
        }
        // (A custom element.)
        _ if name.contains('-') => PLAIN,
        _ => return None,
    })
}

/// Deeper markup is left to html5ever, and so are tags with more attributes.
const MOST_OPEN: usize = 64;
const MOST_ATTRIBUTES: usize = 32;

/// The name at the start of `text`: lower case letters, digits and hyphens.
fn tag_name(text: &str) -> &str {
    let end = text
        .bytes()
        .position(|b| !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    &text[..end.unwrap_or(text.len())]
}

/// The nodes of `html` as the content of `context`, detached; `None`: it takes
/// the whole parser, and nothing has happened.
pub(crate) fn parse(doc: &mut Document, context: NodeId, html: &str) -> Option<Vec<NodeId>> {
    let around = doc.element(context)?;
    let plain = around.namespace == Namespace::Html
        && (matches!(&*around.name, "body" | "form" | "td" | "th")
            || kind(&around.name).is_some_and(|kind| kind & VOID == 0));
    // (The kinds of all tags first: most markup that is not for here shows it
    // there, before a node is made.)
    let known = |tag: &str| {
        let tag = tag.strip_prefix('/').unwrap_or(tag);
        tag.starts_with("!--") || kind(tag_name(tag)).is_some()
    };
    if !plain || html.contains(['\0', '\r']) || !html.split('<').skip(1).all(known) {
        return None;
    }
    let mut made = Made {
        doc,
        roots: Vec::new(),
        open: [(NodeId::ROOT, "", 0); MOST_OPEN],
        depth: 0,
    };
    if made.parse(html).is_none() {
        for root in std::mem::take(&mut made.roots) {
            made.doc.recycle(root);
        }
        return None;
    }
    Some(made.roots)
}

struct Made<'d, 'h> {
    doc: &'d mut Document,
    roots: Vec<NodeId>,
    open: [(NodeId, &'h str, Kind); MOST_OPEN],
    depth: usize,
}

impl<'h> Made<'_, 'h> {
    fn parse(&mut self, html: &'h str) -> Option<()> {
        let mut rest = html;
        while !rest.is_empty() {
            let Some(tag) = rest.strip_prefix('<') else {
                let (text, after) = rest.split_at(rest.find('<').unwrap_or(rest.len()));
                self.add(NodeData::Text(characters(text, false)?));
                rest = after;
                continue;
            };
            rest = if let Some(comment) = tag.strip_prefix("!--") {
                let (text, after) = comment.split_once("-->")?;
                // (Those end early, or not here.)
                if text.starts_with(['>', '-']) || text.contains("--") || text.ends_with('-') {
                    return None;
                }
                self.add(NodeData::Comment(text.to_owned()));
                after
            } else if let Some(end) = tag.strip_prefix('/') {
                let name = tag_name(end);
                self.depth = self.depth.checked_sub(1)?;
                if self.open[self.depth].1 != name {
                    return None;
                }
                end[name.len()..].strip_prefix('>')?
            } else {
                self.element(tag)?
            };
        }
        Some(())
    }

    fn add(&mut self, data: NodeData) -> NodeId {
        match self.depth.checked_sub(1) {
            Some(last) => self.doc.append_new(self.open[last].0, data),
            None => {
                let node = self.doc.create_node(data);
                self.roots.push(node);
                node
            }
        }
    }

    /// Whether a tag of `kind` changes nothing above it.
    fn fits(&self, kind: Kind) -> bool {
        let open = self.open[..self.depth].iter().rev();
        let mut above = open.clone().map(|(.., kind)| *kind);
        let any = |of: Kind| open.clone().any(|(.., kind)| kind & of != 0);
        // The next list item or entry outwards, up to the element that holds
        // the list.
        let held = |own: Kind| {
            let mut near = open.clone().map(|(.., kind)| *kind);
            near.find(|kind| kind & (own | SCOPE) != 0)
                .is_some_and(|kind| kind & own != 0)
        };
        !(kind & BLOCK != 0 && any(P)
            || kind & (LINK | BUTTON) != 0 && any(kind & (LINK | BUTTON))
            || kind & HEADING != 0 && above.next().is_some_and(|kind| kind & HEADING != 0)
            || kind & ITEM != 0 && held(ITEM)
            || kind & ENTRY != 0 && held(ENTRY))
    }

    /// The element whose tag `tag` starts with; what follows the tag.
    fn element(&mut self, tag: &'h str) -> Option<&'h str> {
        let name = tag_name(tag);
        let kind = kind(name).filter(|_| name.starts_with(|c: char| c.is_ascii_lowercase()))?;
        if !self.fits(kind) || self.depth == MOST_OPEN {
            return None;
        }
        let (attrs, rest) = attributes(&tag[name.len()..], kind & VOID != 0)?;
        let node = self.add(NodeData::Element(ElementData::new(name, attrs)));
        if kind & VOID == 0 {
            self.open[self.depth] = (node, name, kind);
            self.depth += 1;
        }
        Some(rest)
    }
}

const SPACE: [char; 4] = [' ', '\n', '\t', '\x0c'];

/// The attributes at the start of `rest`, and what follows the tag.
fn attributes(mut rest: &str, void: bool) -> Option<(Vec<Attribute>, &str)> {
    let mut attrs: Vec<Attribute> = Vec::new();
    loop {
        let next = rest.trim_start_matches(SPACE);
        if let Some(after) = next.strip_prefix('>') {
            return Some((attrs, after));
        }
        if let Some(after) = next.strip_prefix("/>").filter(|_| void) {
            return Some((attrs, after));
        }
        // (Without a space in front of it, a name goes on or is in error.)
        if next.len() == rest.len() || attrs.len() == MOST_ATTRIBUTES {
            return None;
        }
        let end = next.find(|c: char| {
            !c.is_ascii_graphic()
                || c.is_ascii_uppercase()
                || matches!(c, '=' | '>' | '/' | '"' | '\'' | '<')
        })?;
        let (name, after) = next.split_at(end);
        if name.is_empty() || attrs.iter().any(|a| a.name == name) {
            return None;
        }
        let (value, after) = match after.strip_prefix('=') {
            Some(value) => match value.chars().next()? {
                quote @ ('"' | '\'') => {
                    let (value, after) = value[1..].split_once(quote)?;
                    (characters(value, true)?, after)
                }
                _ => {
                    let end = value.find(|c| c == '>' || SPACE.contains(&c))?;
                    if end == 0 {
                        return None;
                    }
                    (characters(&value[..end], true)?, &value[end..])
                }
            },
            // (`name = value`)
            None if after.trim_start_matches(SPACE).starts_with('=') => return None,
            None if after.starts_with(|c| matches!(c, '>' | '/') || SPACE.contains(&c)) => {
                (String::new(), after)
            }
            None => return None,
        };
        attrs.push(Attribute {
            name: name.to_owned(),
            value,
        });
        rest = after;
    }
}

/// `text` without its character references; `None` if there are others than
/// the usual ones.
fn characters(text: &str, in_attribute: bool) -> Option<String> {
    let Some((first, mut rest)) = text.split_once('&') else {
        return Some(text.to_owned());
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(first);
    loop {
        // (`?a=1&b=2` has none.)
        let parameter = || {
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric());
            in_attribute && end.is_some_and(|end| end > 0 && rest[end..].starts_with('='))
        };
        if rest.is_empty() || rest.starts_with(SPACE) || parameter() {
            out.push('&');
        } else {
            let (name, after) = rest.split_at(rest.bytes().take(10).position(|b| b == b';')?);
            out.push(match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                _ => {
                    let digits = name.strip_prefix('#')?;
                    let code = match digits.strip_prefix(['x', 'X']) {
                        Some(hex) if hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                            u32::from_str_radix(hex, 16)
                        }
                        None if digits.bytes().all(|b| b.is_ascii_digit()) => digits.parse(),
                        _ => return None,
                    };
                    // (Control characters have a table of their own.)
                    char::from_u32(code.ok()?).filter(|&c| c >= ' ' && !c.is_control())?
                }
            });
            rest = &after[1..];
        }
        match rest.split_once('&') {
            Some((plain, after)) => {
                out.push_str(plain);
                rest = after;
            }
            None => {
                out.push_str(rest);
                return Some(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use lumen_common::Url;

    use super::*;

    fn dump(doc: &Document, nodes: &[NodeId], out: &mut String) {
        for &node in nodes {
            write!(out, "({:?}", doc.node(node).data).unwrap();
            dump(doc, &doc.children(node).collect::<Vec<_>>(), out);
            out.push(')');
        }
    }

    /// What `html` in a `<context>` makes, by `parse`.
    fn tree(
        context: &str,
        html: &str,
        parse: impl Fn(&mut Document, NodeId, &str) -> Option<Vec<NodeId>>,
    ) -> Option<String> {
        let mut doc = Document::new(Url::parse("https://a.example/").unwrap());
        let element = doc.create_element(context, Vec::new());
        doc.append_child(NodeId::ROOT, element);
        let before = doc.len();
        let nodes = parse(&mut doc, element, html);
        let Some(nodes) = nodes else {
            let live = (before..doc.len()).filter(|&i| !doc.is_recycled(NodeId::from_index(i)));
            assert_eq!(live.count(), 0, "left behind: {html}");
            return None;
        };
        let mut out = String::new();
        dump(&doc, &nodes, &mut out);
        Some(out)
    }

    /// Whether the quick parser takes `html`; then both agree.
    fn taken(context: &str, html: &str) -> bool {
        let quick = tree(context, html, parse);
        let whole = || {
            tree(context, html, |doc, context, html| {
                Some(crate::whole(doc, context, html, false))
            })
        };
        let taken = quick.is_some();
        assert!(!taken || quick == whole(), "{context}: {html}");
        taken
    }

    #[test]
    fn ordinary_markup_is_taken() {
        for html in [
            "<b>1</b><i>2</i>",
            "<div class=\"a b\" id=x data-k='1' hidden>a &amp; b&nbsp;&#39;&#x1F600;<br/><img src=a.png?x=1&y=2 alt=\"\">c</div>",
            "<a href=\"?a=1&copy=2&lt;\">x</a>",
            "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul><dl><dt>a</dt><dd>b</dd></dl>",
            "<!----><x-y @click=\"f\" [z]=1><slot></slot></x-y><!--?lit$1$-->\n",
            "<p>open<b>open",
            "a & b",
        ] {
            assert!(taken("div", html), "{html}");
        }
    }

    #[test]
    fn what_needs_the_rules_is_left_to_them() {
        for html in [
            "<p>a<p>b",
            "<p><div></div></p>",
            "<b><i>x</b></i>",
            "<li>a<li>b",
            "<li><span><li>b</li></span></li>",
            "<a>1<a>2",
            "<h1><h2></h2></h1>",
            "<button><b><button></button></b></button>",
            "<table></table>",
            "<svg></svg>",
            "<script></script>",
            "<DIV></DIV>",
            "<div/>",
            "<b a=1 a=2></b>",
            "<b>&copy</b>",
            "<b>&#128;</b>",
            "</b>",
            "a\r\nb",
            "<b",
            "<!-- a -- b -->",
        ] {
            assert!(!taken("div", html), "{html}");
        }
        for context in ["select", "template", "textarea", "table", "svg", "html"] {
            assert!(!taken(context, "x<b>1</b>"), "{context}");
        }
    }

    /// Whatever is taken becomes what the whole parser makes of it.
    #[test]
    fn both_parsers_agree() {
        const OPEN: [&str; 24] = [
            "div", "p", "li", "ul", "ol", "dl", "dd", "dt", "h1", "h2", "a", "b", "i", "span",
            "button", "section", "address", "dialog", "x-y", "em", "label", "font", "center",
            "figure",
        ];
        const REST: [&str; 23] = [
            "x",
            " ",
            "<br>",
            "<hr>",
            "<img src=a>",
            "<input value='&quot;'>",
            "<!--c-->",
            "&amp;",
            "&lt",
            "&#65;",
            "&",
            "<",
            "<!--->",
            "<wbr/>",
            "<source>",
            "<a href='x?a&b=1'>",
            "<i class = a>",
            "<b a=\"1\"b=2>",
            "<a b=c'd=\"<e`>",
            "<p x=y/>",
            "<option>",
            "</p>",
            "\u{a0}é",
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |most: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as usize % most
        };
        let (mut all, mut quick) = (0, 0);
        for round in 0..40_000 {
            let mut html = String::new();
            let mut open = Vec::new();
            for _ in 0..2 + next(12) {
                match next(8) {
                    0..3 => {
                        let name = OPEN[next(OPEN.len())];
                        write!(html, "<{name}>").unwrap();
                        open.push(name);
                    }
                    3..6 if !open.is_empty() => {
                        let name = match next(12) {
                            0 => OPEN[next(OPEN.len())],
                            _ => open.pop().unwrap_or("b"),
                        };
                        write!(html, "</{name}>").unwrap();
                    }
                    // (The first few are the harmless ones.)
                    _ => html.push_str(REST[next(if round % 2 == 0 { 8 } else { REST.len() })]),
                }
            }
            let context = ["div", "p", "li", "td", "b", "button", "body", "x-y"][round % 8];
            all += 1;
            quick += usize::from(taken(context, &html));
        }
        assert!(quick * 4 > all, "{quick} of {all}");
    }
}
