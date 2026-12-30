//! A sheet's text for the developer tools: every rule and declaration with
//! its place in the text, also what the cascade drops (invalid declarations,
//! ones turned off as comments). The cascade keeps no text, so this is made
//! only when someone looks.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use cssparser::Parser;
use lumen_common::dom::NodeId;
use lumen_common::inspect::{
    SheetSource, SourceCondition, SourceDecl, SourceKeyframes, SourceMatch, SourceRule,
};
use lumen_common::style::{ContainerSize, ContainerType, StyleInput, StyleMap};

use crate::media::{MediaList, parse_media_str, supports_str};
use crate::selectors::{
    MatchCtx, Selector, ShadowPseudo, exclude_scope_limits, parse_nested_selector_list,
    parse_scoped_selector_list, parse_selector_list,
};
use crate::sheet::{ContainerQuery, QueryContext, parse_container_prelude, parse_scope_prelude};

/// Rules nested deeper are left out.
const MAX_DEPTH: usize = 32;

enum Condition {
    Media(MediaList),
    Container(ContainerQuery),
    /// Known from the text alone.
    Fixed(bool),
}

struct Scope {
    roots: Vec<Selector>,
    limits: Vec<Selector>,
}

pub(crate) struct Source {
    rules: Vec<SourceRule>,
    keyframes: Vec<SourceKeyframes>,
    layers: Vec<String>,
    /// By rule: its selectors (an invalid list has none), and the places of
    /// its conditions in [`Self::conditions`].
    selectors: Vec<(Vec<Selector>, Vec<usize>)>,
    conditions: Vec<Condition>,
}

#[derive(Clone, Default)]
struct Around {
    shown: Vec<SourceCondition>,
    held: Vec<usize>,
    parent: Option<usize>,
    scope: Option<Arc<Scope>>,
    layer: Option<String>,
}

impl Source {
    pub fn parse(css: &str, quirks: bool) -> Source {
        let mut source = Source {
            rules: Vec::new(),
            keyframes: Vec::new(),
            layers: Vec::new(),
            selectors: Vec::new(),
            conditions: Vec::new(),
        };
        let scan = Scan {
            css,
            bytes: css.as_bytes(),
            quirks,
        };
        source.block(&scan, 0..css.len(), &Around::default(), 0);
        source
    }

    /// The rules and declarations in `range`; the declarations are the
    /// result.
    fn block(
        &mut self,
        scan: &Scan<'_>,
        range: Range<usize>,
        around: &Around,
        depth: usize,
    ) -> Vec<SourceDecl> {
        let mut decls = Vec::new();
        let mut at = range.start;
        while at < range.end {
            match scan.item(at, range.end, around.parent.is_some()) {
                Item::End => break,
                Item::Skip(to) => {
                    if let Some(names) = css_word(&scan.css[at..to], "@layer") {
                        for name in names.trim_end_matches(';').split(',') {
                            self.layer(around, name.trim());
                        }
                    }
                    at = to;
                }
                Item::Comment { inner, end } => {
                    if around.parent.is_some()
                        && let Some(decl) = scan.disabled(inner, at..end)
                    {
                        decls.push(decl);
                    }
                    at = end;
                }
                Item::Decl { end } => {
                    decls.extend(scan.decl(at..end, false));
                    at = end;
                }
                Item::Block { prelude, body, end } => {
                    if depth < MAX_DEPTH {
                        if scan.bytes[prelude.start] == b'@' {
                            let inner = self.at_rule(scan, prelude, body, around, depth);
                            decls.extend(inner);
                        } else {
                            self.style_rule(scan, prelude, body, around, depth);
                        }
                    }
                    at = end;
                }
            }
        }
        decls
    }

    /// The whole name of the layer `name` in what is around it.
    fn layer(&mut self, around: &Around, name: &str) -> String {
        let name = match name {
            "" => format!("(anonymous {})", self.layers.len() + 1),
            name => name.to_owned(),
        };
        let mut whole = around.layer.clone().unwrap_or_default();
        for part in name.split('.') {
            if !whole.is_empty() {
                whole.push('.');
            }
            whole.push_str(part);
            if !self.layers.contains(&whole) {
                self.layers.push(whole.clone());
            }
        }
        whole
    }

    fn style_rule(
        &mut self,
        scan: &Scan<'_>,
        prelude: Range<usize>,
        body: Range<usize>,
        around: &Around,
        depth: usize,
    ) {
        let text = &scan.css[prelude.clone()];
        let scope = around.scope.as_deref();
        let mut input = Parser::new(text);
        let parsed = match (around.parent, scope) {
            (Some(parent), _) => {
                let parent = &self.selectors[parent].0;
                input.parse_entirely(|i| {
                    parse_nested_selector_list(i, parent, scope.map(|s| &*s.roots))
                })
            }
            (None, Some(s)) => {
                input.parse_entirely(|i| parse_nested_selector_list(i, &s.roots, Some(&s.roots)))
            }
            (None, None) => input.parse_entirely(parse_selector_list),
        };
        let mut selectors = parsed.unwrap_or_default();
        if let Some(scope) = scope
            && !scope.limits.is_empty()
        {
            for sel in &mut selectors {
                exclude_scope_limits(sel, &scope.roots, &scope.limits);
            }
        }
        let index = self.rules.len();
        self.rules.push(SourceRule {
            selectors: split_list(text),
            selector_range: prelude,
            body: body.clone(),
            decls: Vec::new(),
            conditions: around.shown.clone(),
            parent: around.parent,
            layer: around.layer.clone(),
        });
        self.selectors.push((selectors, around.held.clone()));
        let inside = Around {
            parent: Some(index),
            shown: Vec::new(),
            held: around.held.clone(),
            scope: around.scope.clone(),
            layer: around.layer.clone(),
        };
        self.rules[index].decls = self.block(scan, body, &inside, depth + 1);
    }

    fn at_rule(
        &mut self,
        scan: &Scan<'_>,
        prelude: Range<usize>,
        body: Range<usize>,
        around: &Around,
        depth: usize,
    ) -> Vec<SourceDecl> {
        let text = &scan.css[prelude.start + 1..prelude.end];
        let len = text
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(text.len());
        let name = text[..len].to_ascii_lowercase();
        let text = text[len..].trim().to_owned();
        let mut inside = around.clone();
        let condition = match name.trim_start_matches("-webkit-") {
            "keyframes" => {
                self.keyframes_rule(scan, unquoted(&text), body);
                return Vec::new();
            }
            "media" => Condition::Media(parse_media_str(&text)),
            "supports" => Condition::Fixed(supports_str(&text)),
            "container" => match parse_container_prelude(&mut Parser::new(&text)) {
                Ok(query) => Condition::Container(query),
                Err(_) => Condition::Fixed(false),
            },
            "layer" => {
                inside.layer = Some(self.layer(around, &text));
                Condition::Fixed(true)
            }
            "starting-style" => Condition::Fixed(false),
            "scope" => {
                match parse_scope_prelude(&mut Parser::new(&text)) {
                    Ok(spec) => {
                        inside.scope = Some(Arc::new(Scope {
                            roots: spec.roots,
                            limits: spec.limits,
                        }));
                    }
                    Err(_) => return Vec::new(),
                }
                Condition::Fixed(true)
            }
            _ => return Vec::new(),
        };
        let active = !matches!(condition, Condition::Fixed(false));
        inside.held.push(self.conditions.len());
        self.conditions.push(condition);
        inside
            .shown
            .insert(0, SourceCondition { name, text, active });
        // Declarations of a condition inside a rule are a rule of their own.
        let Some(parent) = around.parent else {
            self.block(scan, body, &inside, depth + 1);
            return Vec::new();
        };
        let index = self.rules.len();
        let rule = SourceRule {
            selectors: vec!["&".to_owned()],
            selector_range: prelude,
            body: body.clone(),
            decls: Vec::new(),
            conditions: inside.shown.clone(),
            parent: Some(parent),
            layer: inside.layer.clone(),
        };
        let selectors = self.selectors[parent].0.clone();
        self.rules.push(rule);
        self.selectors.push((selectors, inside.held.clone()));
        let decls = self.block(scan, body, &inside, depth + 1);
        self.rules[index].decls = decls;
        Vec::new()
    }

    fn keyframes_rule(&mut self, scan: &Scan<'_>, name: String, body: Range<usize>) {
        let mut frames = Vec::new();
        let mut at = body.start;
        while at < body.end {
            match scan.item(at, body.end, false) {
                Item::End => break,
                Item::Skip(to) | Item::Comment { end: to, .. } | Item::Decl { end: to } => at = to,
                Item::Block { prelude, body, end } => {
                    let selector = scan.css[prelude].trim().to_owned();
                    let decls = scan.decls(body.clone());
                    frames.push((selector, body, decls));
                    at = end;
                }
            }
        }
        self.keyframes.push(SourceKeyframes { name, frames });
    }

    fn holds(
        &self,
        held: &[usize],
        input: &StyleInput<'_>,
        styles: &StyleMap,
        element: NodeId,
    ) -> bool {
        held.iter().all(|&c| match &self.conditions[c] {
            Condition::Fixed(on) => *on,
            Condition::Media(list) => list.matches(input.media),
            Condition::Container(query) => {
                container_holds(query, input, styles, input.container_sizes, element)
            }
        })
    }
}

fn container_holds(
    query: &ContainerQuery,
    input: &StyleInput<'_>,
    styles: &StyleMap,
    sizes: &HashMap<NodeId, ContainerSize>,
    element: NodeId,
) -> bool {
    let doc = input.document;
    let (sized, scrolled) = (query.needs_size(), query.needs_scroll());
    let container = doc.ancestors(element).find(|&a| {
        styles.get(a).is_some_and(|s| {
            let named = |name| s.container_name.iter().any(|n| n == name);
            (!sized || s.container_type != ContainerType::Normal)
                && (!scrolled || s.queries_scroll_state())
                && query.name.as_ref().is_none_or(named)
        })
    });
    let size = container.and_then(|a| sizes.get(&a)).copied();
    if (sized || scrolled) && size.is_none() {
        return false;
    }
    let root_font = doc
        .document_element()
        .and_then(|r| styles.get(r))
        .map_or(16.0, |s| s.font_size);
    let custom = |name: &str| {
        crate::cascade::custom_property(doc, styles, container?, name).map(Arc::from)
    };
    query.matches(&QueryContext {
        size,
        custom: &custom,
        media: input.media,
        root_font,
    })
}

impl SheetSource for Source {
    fn rules(&self) -> &[SourceRule] {
        &self.rules
    }

    fn keyframes(&self) -> &[SourceKeyframes] {
        &self.keyframes
    }

    fn layers(&self) -> &[String] {
        &self.layers
    }

    fn matching(
        &self,
        input: &StyleInput<'_>,
        styles: &StyleMap,
        scope: NodeId,
        element: NodeId,
    ) -> Vec<SourceMatch> {
        let doc = input.document;
        if doc.element(element).is_none() {
            return Vec::new();
        }
        let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        let m = MatchCtx::new(doc, quirks);
        let host = doc.shadow_host(scope);
        m.shadow.set(host.map(|host| (scope, host)));
        let slot = doc
            .assigned_slot(element)
            .filter(|&s| host.is_some() && doc.containing_shadow_root(s) == Some(scope));
        // Whose parts the sheet reaches: those of hosts in its own tree.
        let part = doc
            .containing_shadow_root(element)
            .and_then(|root| doc.shadow_host(root))
            .filter(|&h| doc.containing_shadow_root(h).unwrap_or(NodeId::ROOT) == scope)
            .zip(doc.element(element).and_then(|e| e.attr("part")));
        // Its own tree's elements, and the host.
        let own = doc.containing_shadow_root(element).unwrap_or(NodeId::ROOT) == scope
            || host == Some(element);
        let matches = |sel: &Selector| match sel.shadow.as_deref() {
            None => own && m.matches(sel, element),
            Some(ShadowPseudo::Slotted(arg)) => slot.is_some_and(|slot| {
                m.matches(sel, slot) && m.unscoped(|| arg.iter().any(|a| m.matches(a, element)))
            }),
            Some(ShadowPseudo::Part(want, rest)) => part.is_some_and(|(host, names)| {
                want.iter()
                    .all(|w| names.split_ascii_whitespace().any(|n| n == &**w))
                    && m.matches(sel, host)
                    && (rest.is_empty() || m.unscoped(|| m.match_compound(rest, element)))
            }),
            Some(ShadowPseudo::Generated { .. }) => own && m.matches(sel, element),
        };
        let mut out = Vec::new();
        for (rule, (selectors, held)) in self.selectors.iter().enumerate() {
            let found: Vec<(usize, &Selector)> = selectors
                .iter()
                .enumerate()
                .filter(|(_, sel)| matches(sel))
                .collect();
            if found.is_empty() || !self.holds(held, input, styles, element) {
                continue;
            }
            let mut by_pseudo: Vec<(Option<String>, Vec<usize>, u32)> = Vec::new();
            for (i, sel) in found {
                let pseudo = pseudo_name(sel, &self.rules[rule].selectors, i);
                match by_pseudo.iter_mut().find(|(p, ..)| *p == pseudo) {
                    Some((_, list, spec)) => {
                        list.push(i);
                        *spec = (*spec).max(sel.specificity);
                    }
                    None => by_pseudo.push((pseudo, vec![i], sel.specificity)),
                }
            }
            out.extend(
                by_pseudo
                    .into_iter()
                    .map(|(pseudo, selectors, s)| SourceMatch {
                        rule,
                        selectors,
                        specificity: (s >> 20, (s >> 10) & 1023, s & 1023),
                        pseudo,
                    }),
            );
        }
        out
    }
}

/// What the selector names behind its element, as written (`before`).
fn pseudo_name(sel: &Selector, texts: &[String], i: usize) -> Option<String> {
    let named = sel.pseudo.is_some()
        || matches!(
            sel.shadow.as_deref(),
            Some(ShadowPseudo::Generated { .. })
        );
    if !named {
        return None;
    }
    let text = texts.get(i)?;
    let at = text.rfind(':')? + 1;
    let name = text[at..].trim().to_ascii_lowercase();
    Some(name)
}

/// What follows the word `word` at the start of `text`.
fn css_word<'t>(text: &'t str, word: &str) -> Option<&'t str> {
    let head = text.get(..word.len())?;
    let rest = &text[word.len()..];
    (head.eq_ignore_ascii_case(word) && rest.starts_with(|c: char| c.is_whitespace()))
        .then(|| rest.trim())
}

fn unquoted(text: &str) -> String {
    text.trim_matches(['"', '\'']).to_owned()
}

/// The parts of a selector list between its outer commas.
fn split_list(text: &str) -> Vec<String> {
    let scan = Scan {
        css: text,
        bytes: text.as_bytes(),
        quirks: false,
    };
    let mut parts = Vec::new();
    let (mut start, mut at, mut depth) = (0, 0, 0u32);
    while at < text.len() {
        match scan.bytes[at] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(text[start..at].trim().to_owned());
                start = at + 1;
            }
            _ => {}
        }
        at = scan.next(at, text.len());
    }
    parts.push(text[start..].trim().to_owned());
    parts
}

enum Item {
    End,
    /// White space, stray `;` and `}`, statements without a block.
    Skip(usize),
    Comment { inner: Range<usize>, end: usize },
    /// Up to and with its `;`.
    Decl { end: usize },
    Block { prelude: Range<usize>, body: Range<usize>, end: usize },
}

struct Scan<'a> {
    css: &'a str,
    bytes: &'a [u8],
    quirks: bool,
}

impl Scan<'_> {
    /// Behind the string, comment, escape or character at `at`.
    fn next(&self, at: usize, end: usize) -> usize {
        let to = match self.bytes[at] {
            b'\\' => at + 2,
            q @ (b'"' | b'\'') => {
                let mut i = at + 1;
                while i < end && self.bytes[i] != q && self.bytes[i] != b'\n' {
                    i += if self.bytes[i] == b'\\' { 2 } else { 1 };
                }
                i + 1
            }
            b'/' if self.bytes.get(at + 1) == Some(&b'*') => self.comment_end(at),
            _ => at + 1,
        };
        let mut to = to.min(end);
        while to < end && !self.css.is_char_boundary(to) {
            to += 1;
        }
        to
    }

    fn comment_end(&self, at: usize) -> usize {
        self.css[at + 2..]
            .find("*/")
            .map_or(self.css.len(), |i| at + 2 + i + 2)
    }

    /// Behind the bracket that closes the one at `at`.
    fn closed(&self, at: usize, end: usize) -> usize {
        let mut depth = 0u32;
        let mut i = at;
        while i < end {
            match self.bytes[i] {
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
            i = self.next(i, end);
        }
        end
    }

    fn item(&self, at: usize, end: usize, in_rule: bool) -> Item {
        let rest = &self.bytes[at..end];
        let space = rest
            .iter()
            .take_while(|b| b.is_ascii_whitespace() || matches!(b, b';' | b'}'))
            .count();
        if space > 0 {
            return Item::Skip(at + space);
        }
        if rest.is_empty() {
            return Item::End;
        }
        if rest.starts_with(b"/*") {
            let to = self.comment_end(at).min(end);
            let inner = at + 2..to.saturating_sub(2).max(at + 2);
            return Item::Comment { inner, end: to };
        }
        if rest.starts_with(b"<!--") || rest.starts_with(b"-->") {
            return Item::Skip(at + if rest[0] == b'<' { 4 } else { 3 });
        }
        let custom = rest.starts_with(b"--");
        let mut i = at;
        while i < end {
            match self.bytes[i] {
                b';' if rest[0] == b'@' || !in_rule => return Item::Skip(i + 1),
                b';' => return Item::Decl { end: i + 1 },
                b'}' => break,
                b'{' if custom && in_rule => i = self.closed(i, end),
                b'{' => {
                    let to = self.closed(i, end);
                    let last = if self.bytes[to - 1] == b'}' && to > i + 1 {
                        to - 1
                    } else {
                        to
                    };
                    let head = self.css[at..i].trim_end().len();
                    return Item::Block {
                        prelude: at..at + head,
                        body: i + 1..last,
                        end: to,
                    };
                }
                b'(' | b'[' => i = self.closed(i, end),
                _ => i = self.next(i, end),
            }
        }
        if in_rule && rest[0] != b'@' {
            Item::Decl { end: i }
        } else {
            Item::Skip(i)
        }
    }

    /// The declaration `range` holds (with its `;`).
    fn decl(&self, range: Range<usize>, disabled: bool) -> Option<SourceDecl> {
        let text = self.css[range.clone()].trim_end();
        let text = text.strip_suffix(';').unwrap_or(text);
        let (name, value) = text.split_once(':')?;
        let name = name.trim();
        let ident = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii();
        if name.is_empty() || !name.chars().all(ident) {
            return None;
        }
        let mut value = value.trim();
        let mut important = false;
        if let Some(bang) = value.rfind('!')
            && value[bang + 1..].trim().eq_ignore_ascii_case("important")
        {
            important = true;
            value = value[..bang].trim_end();
        }
        let longhands = crate::cssom::expand(name, value, self.quirks, false);
        Some(SourceDecl {
            name: name.to_owned(),
            value: value.to_owned(),
            important,
            range,
            disabled,
            valid: longhands.is_some(),
            longhands: longhands
                .unwrap_or_default()
                .into_iter()
                .map(|(n, v)| (n.into(), v.into()))
                .collect(),
        })
    }

    fn disabled(&self, inner: Range<usize>, all: Range<usize>) -> Option<SourceDecl> {
        let text = self.css[inner.clone()].trim();
        if text.contains(['{', '}', '\n']) || text.trim_end_matches(';').contains(';') {
            return None;
        }
        let decl = self.decl(inner, true)?;
        // (A remark is no declaration.)
        (decl.valid || decl.name.starts_with("--")).then_some(SourceDecl { range: all, ..decl })
    }

    /// The declarations of a block that holds nothing else (`style`
    /// attributes, keyframes).
    fn decls(&self, range: Range<usize>) -> Vec<SourceDecl> {
        let mut decls = Vec::new();
        let mut at = range.start;
        while at < range.end {
            match self.item(at, range.end, true) {
                Item::End => break,
                Item::Skip(to) | Item::Block { end: to, .. } => at = to,
                Item::Comment { inner, end } => {
                    decls.extend(self.disabled(inner, at..end));
                    at = end;
                }
                Item::Decl { end } => {
                    decls.extend(self.decl(at..end, false));
                    at = end;
                }
            }
        }
        decls
    }
}

/// The declarations of a `style` attribute.
pub(crate) fn block(css: &str, quirks: bool) -> Vec<SourceDecl> {
    let scan = Scan {
        css,
        bytes: css.as_bytes(),
        quirks,
    };
    scan.decls(0..css.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_know_their_place() {
        let css = "/* top */ a, b:is(c,d) { color: red; /* margin: 1px; */ --x: {;}; colour: 1; \
                   &:hover { top: 0 } @media print { left: 1px !important } }\n\
                   @media (min-width: 1px) { p::before { content: '}' } }\n\
                   @import url(x.css);\n@keyframes k { from { top: 0 } 50% { top: 1px } }";
        let s = Source::parse(css, false);
        let texts: Vec<_> = s.rules.iter().map(|r| r.selectors.join("|")).collect();
        assert_eq!(texts, ["a|b:is(c,d)", "&:hover", "&", "p::before"]);
        let first: Vec<_> = (s.rules[0].decls.iter())
            .map(|d| (&css[d.range.clone()], d.disabled, d.valid))
            .collect();
        assert_eq!(
            first,
            [
                ("color: red;", false, true),
                ("/* margin: 1px; */", true, true),
                ("--x: {;};", false, true),
                ("colour: 1;", false, false),
            ]
        );
        assert_eq!(s.rules[1].parent, Some(0));
        assert!(s.rules[2].decls[0].important);
        assert_eq!(s.rules[2].conditions[0].text, "print");
        assert_eq!(s.rules[3].conditions[0].name, "media");
        assert_eq!(s.keyframes[0].frames.len(), 2);
        assert_eq!(&css[s.rules[3].body.clone()], " content: '}' ");
    }

    #[test]
    fn broken_text_ends() {
        for css in ["a{", "a{b:c", "@media", "a{\"", "a{/*", "}}}", "a{(", "\\", "a{b:\\", "é{é:é"] {
            Source::parse(css, false);
            block(css, false);
        }
    }
}
