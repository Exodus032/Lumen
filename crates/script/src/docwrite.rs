//! The script-created parser of `document.open()`/`write()`/`close()` on a
//! frame document whose own parse has finished (an ad loader writing into
//! an `about:blank` iframe).
//!
//! Browsers tokenize written markup at once: a written inline script runs
//! inside the `write` call, an external one blocks the parser (later
//! writes wait) until it has run. The input is cut into segments that end
//! after a `</script>` end tag or before an incomplete construct (a split
//! tag, comment or raw-text element). The whole input consumed so far is
//! parsed again after each segment and merged into the live document: nodes
//! already there (by their child-index path in the parse) keep their
//! identity, text grows in place, new nodes are appended to their parent.
//! Nested writes (from a script the parser runs) go in front of the pending
//! input, where the tokenizer's insertion point is.

use std::collections::HashMap;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, Namespace, NodeData, NodeId};

#[derive(Default)]
pub(crate) struct ScriptParser {
    /// Markup consumed so far (the input stream as the tokenizer saw it).
    input: String,
    /// Written markup not consumed yet.
    pending: String,
    /// Live node of each parsed node, by its child-index path.
    nodes: HashMap<Vec<u32>, NodeId>,
    /// `document.close()` was called: the input ends after `pending`.
    pub closed: bool,
    /// The parser has seen the end.
    ended: bool,
    /// The external script the parser waits for.
    pub blocker: Option<NodeId>,
    /// Inline scripts the parser is running (their writes are nested).
    pub running: u32,
}

/// One parsed segment ([`ScriptParser::step`]).
pub(crate) struct Step {
    /// Bytes of pending input consumed.
    pub consumed: usize,
    /// The script element the segment ended with (after its end tag).
    pub script: Option<NodeId>,
    /// Style sheet links the segment created (inline scripts after them
    /// wait for them, as in browsers).
    pub sheets: Vec<NodeId>,
    /// The elements the segment created, in tree order.
    pub created: Vec<NodeId>,
}

impl ScriptParser {
    /// Add written markup: in front of the pending input for a nested write
    /// (the insertion point is right after the running script's end tag).
    pub fn feed(&mut self, markup: &str, front: bool) {
        if front {
            self.pending.insert_str(0, markup);
        } else {
            self.pending.push_str(markup);
        }
    }

    /// The whole document is parsed.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Parse the next complete segment within the first `limit` pending
    /// bytes into `doc` (`None`: nothing complete, or blocked).
    pub fn step(
        &mut self,
        doc: &mut Document,
        html: &dyn HtmlParser,
        url: &Url,
        limit: usize,
    ) -> Option<Step> {
        if self.blocker.is_some() {
            return None;
        }
        let limit = floor_char_boundary(&self.pending, limit.min(self.pending.len()));
        let end_of_input = self.closed && limit == self.pending.len();
        let (len, ends_script) = match segment(&self.pending[..limit], end_of_input) {
            Some(next) => next,
            // (The end itself makes the `<html>`, `<head>` and `<body>` that
            // are missing.)
            None if end_of_input && !self.ended => (0, false),
            None => return None,
        };
        let seg: String = self.pending.drain(..len).collect();
        self.input.push_str(&seg);
        // (After a last script, which may write more.)
        self.ended = end_of_input && self.pending.is_empty() && !ends_script;
        let parsed = if self.ended {
            html.parse(self.input.as_bytes(), Some("utf-8"), url, true)
        } else {
            html.parse_beginning(&self.input, url)
        };
        doc.quirks_mode = parsed.quirks_mode;
        let mut created = Vec::new();
        let mut path = Vec::new();
        self.merge(
            doc,
            &parsed,
            NodeId::ROOT,
            NodeId::ROOT,
            &mut path,
            &mut created,
        );
        for &id in &created {
            doc.order_script(id);
        }
        let script = ends_script
            .then(|| {
                created.iter().rev().copied().find(|&id| {
                    doc.element(id)
                        .is_some_and(|e| e.namespace == Namespace::Html && e.is("script"))
                })
            })
            .flatten();
        let sheets = created
            .iter()
            .copied()
            .filter(|&id| {
                doc.element(id).is_some_and(|e| {
                    e.namespace == Namespace::Html
                        && e.is("link")
                        && e.attr("rel").is_some_and(|r| {
                            r.split_ascii_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                        })
                        // (`data:` sheets are there at once in Chrome.)
                        && e.attr("href").is_some_and(|h| {
                            let h = h.trim();
                            !h.is_empty() && !h.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                        })
                })
            })
            .collect();
        Some(Step {
            consumed: len,
            script,
            sheets,
            created,
        })
    }

    fn merge(
        &mut self,
        doc: &mut Document,
        parsed: &Document,
        src: NodeId,
        live: NodeId,
        path: &mut Vec<u32>,
        created: &mut Vec<NodeId>,
    ) {
        let children: Vec<NodeId> = parsed.children(src).collect();
        for (i, child) in children.into_iter().enumerate() {
            path.push(i as u32);
            match self.nodes.get(path.as_slice()).copied() {
                Some(id) if same_kind(doc, id, parsed, child) => {
                    match &parsed.node(child).data {
                        NodeData::Text(t) => {
                            if doc.text(id) != Some(t.as_str()) {
                                doc.set_text(id, t.clone());
                            }
                        }
                        NodeData::Element(e) => {
                            // A start tag seen again (`<body onload>` after
                            // an implied body) adds its attributes.
                            for a in &e.attrs {
                                let has = doc.element(id).is_some_and(|l| l.has_attr(&a.name));
                                if !has {
                                    crate::natives::vet_attribute(
                                        doc, id, &a.name, &a.value, false,
                                    );
                                    doc.set_attribute(id, &a.name, a.value.clone());
                                }
                            }
                            self.merge(doc, parsed, child, id, path, created);
                            if let Some(content) = parsed.existing_template_content(child) {
                                let live = doc.template_content(id);
                                path.push(CONTENT);
                                self.merge(doc, parsed, content, live, path, created);
                                path.pop();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {
                    let map = doc.clone_foreign(parsed, child);
                    let Some(&(_, root)) = map.first() else {
                        path.pop();
                        continue;
                    };
                    let by_src: HashMap<NodeId, NodeId> = map.iter().copied().collect();
                    self.record(parsed, child, path, &by_src);
                    doc.append_child(live, root);
                    // (Scripts and sheets in template contents are inert.)
                    created.extend(
                        map.iter()
                            .map(|&(_, new)| new)
                            .filter(|&n| doc.is_connected(n)),
                    );
                }
            }
            path.pop();
        }
    }

    /// Remember the live clones of `src`'s subtree by their paths.
    fn record(
        &mut self,
        parsed: &Document,
        src: NodeId,
        path: &mut Vec<u32>,
        by_src: &HashMap<NodeId, NodeId>,
    ) {
        if let Some(&live) = by_src.get(&src) {
            self.nodes.insert(path.clone(), live);
        }
        for (i, child) in parsed.children(src).enumerate() {
            path.push(i as u32);
            self.record(parsed, child, path, by_src);
            path.pop();
        }
        if let Some(content) = parsed.existing_template_content(src) {
            path.push(CONTENT);
            self.record(parsed, content, path, by_src);
            path.pop();
        }
    }
}

/// The path step into a template's content (no child has this index).
const CONTENT: u32 = u32::MAX;

/// Whether live node `id` can stand for parsed node `src` (the slot may have
/// been recycled after script removed the node).
fn same_kind(doc: &Document, id: NodeId, parsed: &Document, src: NodeId) -> bool {
    if id.index() >= doc.len() {
        return false;
    }
    match (&doc.node(id).data, &parsed.node(src).data) {
        (NodeData::Element(a), NodeData::Element(b)) => {
            a.name == b.name && a.namespace == b.namespace
        }
        (NodeData::Text(_), NodeData::Text(_)) => true,
        (NodeData::Comment(_), NodeData::Comment(_)) => true,
        (NodeData::Doctype { .. }, NodeData::Doctype { .. }) => true,
        _ => false,
    }
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// ASCII case-insensitive search for `needle` (lowercase) from `from`.
fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if from >= h.len() || n.len() > h.len() - from {
        return None;
    }
    (from..=h.len() - n.len()).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// `<name` at `i` is a start/end tag of `name` (followed by white space,
/// `/` or `>`; end of input counts as incomplete, not a match).
fn tag_at(s: &str, i: usize, name_len: usize) -> bool {
    s.as_bytes()
        .get(i + name_len)
        .is_some_and(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>')
}

/// The first `<script` start tag at or after `from`.
fn script_start(s: &str, mut from: usize) -> Option<usize> {
    while let Some(i) = find_ci(s, "<script", from) {
        if tag_at(s, i, 7) || i + 7 == s.len() {
            return Some(i);
        }
        from = i + 7;
    }
    None
}

/// The next segment of `s`: its length and whether it ends with a script
/// element's end tag. `end` = no more input will come.
fn segment(s: &str, end: bool) -> Option<(usize, bool)> {
    if s.is_empty() {
        return None;
    }
    if let Some(start) = script_start(s, 0) {
        let mut from = start + 7;
        while let Some(close) = find_ci(s, "</script", from) {
            if let Some(gt) = s[close..].find('>')
                && tag_at(s, close, 8)
            {
                return Some((close + gt + 1, true));
            }
            from = close + 8;
        }
        // The script is not complete yet: what comes before it.
        if end {
            return Some((s.len(), false));
        }
        let before = safe_prefix(&s[..start]);
        return (before > 0).then_some((before, false));
    }
    let len = if end { s.len() } else { safe_prefix(s) };
    (len > 0).then_some((len, false))
}

/// The longest prefix of `s` that does not end inside a construct the
/// tokenizer would still be in: a tag, a comment or a raw-text element.
fn safe_prefix(s: &str) -> usize {
    let mut cut = s.len();
    for (open, close) in [
        ("<!--", "-->"),
        ("<style", "</style"),
        ("<textarea", "</textarea"),
        ("<title", "</title"),
        ("<xmp", "</xmp"),
    ] {
        let mut from = 0;
        while let Some(i) = find_ci(&s[..cut], open, from) {
            match find_ci(s, close, i + open.len()) {
                Some(c) if s[c..].contains('>') => from = c + close.len(),
                _ => {
                    cut = i;
                    break;
                }
            }
        }
    }
    // A tag still open at the end.
    if let Some(lt) = s[..cut].rfind('<')
        && !s[lt..cut].contains('>')
    {
        cut = lt;
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::segment;

    #[test]
    fn segments_end_after_scripts_and_before_split_constructs() {
        assert_eq!(
            segment("<p>a</p><script>x()</script><b>", false),
            Some((28, true))
        );
        assert_eq!(segment("<p>a<scr", false), Some((4, false)));
        assert_eq!(segment("<p>a<script>x(", false), Some((4, false)));
        assert_eq!(segment("<script>x(", false), None);
        assert_eq!(segment("<script>x(", true), Some((10, false)));
        assert_eq!(segment("<div id=a", false), None);
        assert_eq!(segment("a<!-- c", false), Some((1, false)));
        assert_eq!(segment("<style>p{}</style><i>", false), Some((21, false)));
        assert_eq!(segment("<scripts></scripts>", false), Some((19, false)));
        assert_eq!(
            segment("<SCRIPT src=x></SCRIPT >z", false),
            Some((24, true))
        );
    }
}
