//! Selector parsing, specificity and matching against the arena DOM.
//!
//! Selectors are stored right-to-left (subject compound first) so matching
//! starts at the element and walks ancestors/siblings only when needed.

use cssparser::{Parser, Token, parse_nth};
use lumen_common::dom::{Document, ElementData, Namespace, NodeId};

use crate::values::{PResult, fail, lower};

/// Combinator between two compounds (relationship of the *left* compound to
/// the right one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Combinator {
    /// `a b`
    Descendant,
    /// `a > b`
    Child,
    /// `a + b`
    NextSibling,
    /// `a ~ b`
    SubsequentSibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttrSel {
    /// Lowercase attribute name.
    pub name: Box<str>,
    pub op: AttrOp,
    pub value: Box<str>,
    /// `Some(true)` for `i`, `Some(false)` for `s`, `None` = default.
    pub case_insensitive: Option<bool>,
}

/// An+B (`a`, `b`) with flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Nth {
    pub a: i32,
    pub b: i32,
    pub from_end: bool,
    pub of_type: bool,
    /// `:nth-child(An+B of S)`.
    pub of: Option<Box<[Selector]>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Simple {
    /// Type selector: lowercase and as-written local name.
    Tag {
        lower: Box<str>,
        name: Box<str>,
    },
    Id(Box<str>),
    Class(Box<str>),
    Attr(Box<AttrSel>),
    Root,
    Empty,
    Link,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    Open,
    Lang(Box<str>),
    Nth(Box<Nth>),
    Not(Box<[Selector]>),
    Is(Box<[Selector]>),
    /// Dynamic states (`:hover`…), `:visited` and pseudo-elements: never match.
    Never,
}

/// A complex selector, right-to-left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selector {
    /// Compounds, subject first.
    pub compounds: Box<[Box<[Simple]>]>,
    /// `combinators[i]` links `compounds[i]` to `compounds[i + 1]`.
    pub combinators: Box<[Combinator]>,
    /// Packed `(a << 20) | (b << 10) | c`.
    pub specificity: u32,
}

#[derive(Clone, Copy, Default)]
struct Spec {
    a: u32,
    b: u32,
    c: u32,
}

impl Spec {
    fn pack(self) -> u32 {
        (self.a.min(1023) << 20) | (self.b.min(1023) << 10) | self.c.min(1023)
    }

    fn unpack(v: u32) -> Spec {
        Spec {
            a: v >> 20,
            b: (v >> 10) & 1023,
            c: v & 1023,
        }
    }

    fn add(&mut self, o: Spec) {
        self.a += o.a;
        self.b += o.b;
        self.c += o.c;
    }
}

fn max_spec(list: &[Selector]) -> Spec {
    Spec::unpack(list.iter().map(|s| s.specificity).max().unwrap_or(0))
}

/// Parse a strict selector list (any invalid selector invalidates the list).
pub(crate) fn parse_selector_list(input: &mut Parser<'_>) -> PResult<Vec<Selector>> {
    input.parse_comma_separated(parse_complex)
}

/// Forgiving list for `:is()`/`:where()`: invalid entries are dropped.
fn parse_forgiving_list(input: &mut Parser<'_>) -> Vec<Selector> {
    input.parse_comma_separated_ignoring_errors(parse_complex)
}

fn parse_complex(input: &mut Parser<'_>) -> PResult<Selector> {
    let mut compounds = Vec::new();
    let mut combinators = Vec::new();
    let mut spec = Spec::default();
    loop {
        let (compound, s) = parse_compound(input)?;
        compounds.push(compound.into_boxed_slice());
        spec.add(s);
        let mut saw_ws = false;
        let comb = loop {
            let state = input.state();
            match input.next_including_whitespace() {
                Err(_) => break None,
                Ok(Token::WhiteSpace(_)) => saw_ws = true,
                Ok(Token::Delim('>')) => break Some(Combinator::Child),
                Ok(Token::Delim('+')) => break Some(Combinator::NextSibling),
                Ok(Token::Delim('~')) => break Some(Combinator::SubsequentSibling),
                Ok(_) => {
                    input.reset(&state);
                    if saw_ws {
                        break Some(Combinator::Descendant);
                    }
                    return fail();
                }
            }
        };
        match comb {
            Some(c) => combinators.push(c),
            None => break,
        }
    }
    compounds.reverse();
    combinators.reverse();
    Ok(Selector {
        compounds: compounds.into_boxed_slice(),
        combinators: combinators.into_boxed_slice(),
        specificity: spec.pack(),
    })
}

fn parse_compound(input: &mut Parser<'_>) -> PResult<(Vec<Simple>, Spec)> {
    let mut simples = Vec::new();
    let mut spec = Spec::default();
    let mut any = false;
    input.skip_whitespace();

    // Optional type selector or universal, with optional namespace prefix
    // (`ns|name`, `*|name`, `|name`; namespaces are not checked).
    let state = input.state();
    let type_name: Option<Option<String>> = match input.next_including_whitespace().cloned() {
        Ok(Token::Ident(name)) => Some(after_ns_prefix(input, Some(name.to_string()))?),
        Ok(Token::Delim('*')) => Some(after_ns_prefix(input, None)?),
        Ok(Token::Delim('|')) => Some(ns_local_name(input)?),
        _ => {
            input.reset(&state);
            None
        }
    };
    if let Some(t) = type_name {
        any = true;
        if let Some(name) = t {
            spec.c += 1;
            simples.push(Simple::Tag {
                lower: lower(&name).into(),
                name: name.into(),
            });
        }
    }

    loop {
        let state = input.state();
        let tok = match input.next_including_whitespace() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        match &tok {
            Token::IDHash(id) => {
                spec.a += 1;
                simples.push(Simple::Id(id.as_ref().into()));
            }
            Token::Delim('.') => match input.next_including_whitespace()? {
                Token::Ident(class) => {
                    spec.b += 1;
                    simples.push(Simple::Class(class.as_ref().into()));
                }
                _ => return fail(),
            },
            Token::SquareBracketBlock => {
                spec.b += 1;
                let attr = input.parse_nested_block(parse_attr)?;
                simples.push(Simple::Attr(Box::new(attr)));
            }
            Token::Colon => {
                let (simple, s) = parse_pseudo(input)?;
                spec.add(s);
                simples.push(simple);
            }
            _ => {
                input.reset(&state);
                break;
            }
        }
        any = true;
    }
    if !any {
        return fail();
    }
    Ok((simples, spec))
}

/// After `first` (an ident or `*` = `None`): if a `|` follows, `first` was a
/// namespace prefix and the local name comes next.
fn after_ns_prefix(input: &mut Parser<'_>, first: Option<String>) -> PResult<Option<String>> {
    let state = input.state();
    if let Ok(Token::Delim('|')) = input.next_including_whitespace() {
        return ns_local_name(input);
    }
    input.reset(&state);
    Ok(first)
}

/// Local name after `ns|`: an ident or `*` (`None`).
fn ns_local_name(input: &mut Parser<'_>) -> PResult<Option<String>> {
    match input.next_including_whitespace()? {
        Token::Ident(name) => Ok(Some(name.to_string())),
        Token::Delim('*') => Ok(None),
        _ => fail(),
    }
}

fn parse_attr(input: &mut Parser<'_>) -> PResult<AttrSel> {
    let name = match input.next()?.clone() {
        Token::Ident(n) => after_ns_prefix(input, Some(n.to_string()))?,
        Token::Delim('*') => after_ns_prefix(input, None)?,
        Token::Delim('|') => ns_local_name(input)?,
        _ => return fail(),
    };
    let Some(name) = name else { return fail() };
    let name: Box<str> = name.to_ascii_lowercase().into();
    let op = match input.next() {
        Err(_) => {
            return Ok(AttrSel {
                name,
                op: AttrOp::Exists,
                value: "".into(),
                case_insensitive: None,
            });
        }
        Ok(Token::Delim('=')) => AttrOp::Equals,
        Ok(Token::IncludeMatch) => AttrOp::Includes,
        Ok(Token::DashMatch) => AttrOp::DashMatch,
        Ok(Token::PrefixMatch) => AttrOp::Prefix,
        Ok(Token::SuffixMatch) => AttrOp::Suffix,
        Ok(Token::SubstringMatch) => AttrOp::Substring,
        Ok(_) => return fail(),
    };
    let value: Box<str> = input.expect_ident_or_string()?.as_ref().into();
    let case_insensitive = match input.try_parse(|i| i.expect_ident_cloned()) {
        Ok(f) if f.eq_ignore_ascii_case("i") => Some(true),
        Ok(f) if f.eq_ignore_ascii_case("s") => Some(false),
        Ok(_) => return fail(),
        Err(_) => None,
    };
    Ok(AttrSel {
        name,
        op,
        value,
        case_insensitive,
    })
}

const B: Spec = Spec { a: 0, b: 1, c: 0 };
const C: Spec = Spec { a: 0, b: 0, c: 1 };

fn parse_pseudo(input: &mut Parser<'_>) -> PResult<(Simple, Spec)> {
    let tok = input.next_including_whitespace()?.clone();
    match &tok {
        // Pseudo-element: never matches.
        Token::Colon => {
            match input.next_including_whitespace()?.clone() {
                Token::Ident(_) => {}
                Token::Function(_) => input.parse_nested_block(|i| {
                    while i.next().is_ok() {}
                    Ok(())
                })?,
                _ => return fail(),
            }
            Ok((Simple::Never, C))
        }
        Token::Ident(name) => {
            let simple = match &*lower(name) {
                "root" | "scope" => Simple::Root,
                "first-child" => nth(1, false, false),
                "last-child" => nth(1, true, false),
                "only-child" => Simple::Is(Box::new([single(vec![
                    nth(1, false, false),
                    nth(1, true, false),
                ])])),
                "first-of-type" => nth(1, false, true),
                "last-of-type" => nth(1, true, true),
                "only-of-type" => Simple::Is(Box::new([single(vec![
                    nth(1, false, true),
                    nth(1, true, true),
                ])])),
                "empty" => Simple::Empty,
                "link" | "any-link" | "-webkit-any-link" => Simple::Link,
                "checked" => Simple::Checked,
                "disabled" => Simple::Disabled,
                "enabled" => Simple::Enabled,
                "required" => Simple::Required,
                "optional" => Simple::Optional,
                "open" => Simple::Open,
                "defined" => return Ok((Simple::Is(Box::new([universal()])), B)),
                "visited" | "hover" | "active" | "focus" | "focus-within" | "focus-visible"
                | "target" | "target-within" | "placeholder-shown" | "invalid" | "valid"
                | "user-invalid" | "user-valid" | "indeterminate" | "autofill"
                | "-webkit-autofill" | "fullscreen" | "modal" | "popover-open" | "playing"
                | "paused" | "picture-in-picture" | "current" | "past" | "future"
                | "local-link" | "blank" | "read-write" | "in-range" | "out-of-range"
                | "default" | "closed" | "host" => Simple::Never,
                "read-only" => Simple::Is(Box::new([universal()])),
                // Legacy single-colon pseudo-elements.
                "before" | "after" | "first-line" | "first-letter" => {
                    return Ok((Simple::Never, C));
                }
                _ => return fail(),
            };
            Ok((simple, B))
        }
        Token::Function(name) => {
            let name = lower(name).into_owned();
            input.parse_nested_block(|i| parse_functional_pseudo(&name, i))
        }
        _ => fail(),
    }
}

fn universal() -> Selector {
    single(Vec::new())
}

fn single(simples: Vec<Simple>) -> Selector {
    Selector {
        compounds: Box::new([simples.into_boxed_slice()]),
        combinators: Box::new([]),
        specificity: 0,
    }
}

fn nth(b: i32, from_end: bool, of_type: bool) -> Simple {
    Simple::Nth(Box::new(Nth {
        a: 0,
        b,
        from_end,
        of_type,
        of: None,
    }))
}

fn parse_functional_pseudo(name: &str, input: &mut Parser<'_>) -> PResult<(Simple, Spec)> {
    match name {
        "not" => {
            let list = parse_selector_list(input)?;
            let s = max_spec(&list);
            Ok((Simple::Not(list.into_boxed_slice()), s))
        }
        "is" | "matches" | "-webkit-any" | "-moz-any" => {
            let list = parse_forgiving_list(input);
            let s = max_spec(&list);
            Ok((Simple::Is(list.into_boxed_slice()), s))
        }
        "where" => Ok((
            Simple::Is(parse_forgiving_list(input).into_boxed_slice()),
            Spec::default(),
        )),
        "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
            let (a, b) = parse_nth(input)?;
            let of_type = name.ends_with("of-type");
            let mut spec = B;
            let of = if !of_type && input.try_parse(|i| i.expect_ident_matching("of")).is_ok() {
                let list = parse_selector_list(input)?;
                spec.add(max_spec(&list));
                Some(list.into_boxed_slice())
            } else {
                None
            };
            let from_end = name.contains("last");
            Ok((
                Simple::Nth(Box::new(Nth {
                    a,
                    b,
                    from_end,
                    of_type,
                    of,
                })),
                spec,
            ))
        }
        "lang" => {
            let langs = input
                .parse_comma_separated(|i| Ok(i.expect_ident_or_string()?.to_ascii_lowercase()))?;
            // Only the first range is matched (multiple ranges are rare).
            Ok((Simple::Lang(langs[0].clone().into()), B))
        }
        "dir" => {
            let d = input.expect_ident()?.to_ascii_lowercase();
            Ok((
                if d == "ltr" {
                    Simple::Is(Box::new([universal()]))
                } else {
                    Simple::Never
                },
                B,
            ))
        }
        "host" | "host-context" | "state" | "current" | "past" | "future" => {
            while input.next().is_ok() {}
            Ok((Simple::Never, B))
        }
        _ => fail(),
    }
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// Matching context.
pub(crate) struct MatchCtx<'a> {
    pub doc: &'a Document,
    /// Quirks mode: class and id selectors match ASCII case-insensitively.
    pub quirks: bool,
}

enum Res {
    Matched,
    NotMatched,
    /// No ancestor can satisfy the rest: stop backtracking.
    NotMatchedGlobally,
}

impl MatchCtx<'_> {
    fn el(&self, id: NodeId) -> &ElementData {
        self.doc.element(id).expect("matching a non-element")
    }

    fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        let p = self.doc.node(id).parent()?;
        self.doc.node(p).is_element().then_some(p)
    }

    fn prev_element(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = self.doc.node(id).prev_sibling();
        while let Some(c) = cur {
            if self.doc.node(c).is_element() {
                return Some(c);
            }
            cur = self.doc.node(c).prev_sibling();
        }
        None
    }

    fn next_element(&self, id: NodeId) -> Option<NodeId> {
        let mut cur = self.doc.node(id).next_sibling();
        while let Some(c) = cur {
            if self.doc.node(c).is_element() {
                return Some(c);
            }
            cur = self.doc.node(c).next_sibling();
        }
        None
    }

    /// Does `sel` match element `el`?
    pub fn matches(&self, sel: &Selector, el: NodeId) -> bool {
        matches!(self.match_from(sel, 0, el), Res::Matched)
    }

    fn matches_any(&self, list: &[Selector], el: NodeId) -> bool {
        list.iter().any(|s| self.matches(s, el))
    }

    fn match_from(&self, sel: &Selector, i: usize, el: NodeId) -> Res {
        if !self.match_compound(&sel.compounds[i], el) {
            return Res::NotMatched;
        }
        let Some(&comb) = sel.combinators.get(i) else {
            return Res::Matched;
        };
        match comb {
            Combinator::Child => match self.parent_element(el) {
                Some(p) => self.match_from(sel, i + 1, p),
                None => Res::NotMatchedGlobally,
            },
            Combinator::Descendant => {
                let mut cur = self.parent_element(el);
                while let Some(p) = cur {
                    match self.match_from(sel, i + 1, p) {
                        Res::Matched => return Res::Matched,
                        Res::NotMatchedGlobally => return Res::NotMatchedGlobally,
                        Res::NotMatched => {}
                    }
                    cur = self.parent_element(p);
                }
                Res::NotMatchedGlobally
            }
            Combinator::NextSibling => match self.prev_element(el) {
                Some(s) => match self.match_from(sel, i + 1, s) {
                    Res::NotMatchedGlobally => Res::NotMatchedGlobally,
                    Res::Matched => Res::Matched,
                    Res::NotMatched => Res::NotMatched,
                },
                None => Res::NotMatched,
            },
            Combinator::SubsequentSibling => {
                let mut cur = self.prev_element(el);
                while let Some(s) = cur {
                    match self.match_from(sel, i + 1, s) {
                        Res::Matched => return Res::Matched,
                        Res::NotMatchedGlobally => return Res::NotMatchedGlobally,
                        Res::NotMatched => {}
                    }
                    cur = self.prev_element(s);
                }
                Res::NotMatched
            }
        }
    }

    fn match_compound(&self, compound: &[Simple], el: NodeId) -> bool {
        compound.iter().all(|s| self.match_simple(s, el))
    }

    fn eq_ident(&self, a: &str, b: &str) -> bool {
        if self.quirks {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }

    fn match_simple(&self, s: &Simple, id: NodeId) -> bool {
        let el = self.el(id);
        match s {
            Simple::Tag { lower, name } => {
                if el.namespace == Namespace::Html {
                    el.name.as_str() == &**lower
                } else {
                    el.name.as_str() == &**name
                }
            }
            Simple::Id(v) => el.id().is_some_and(|i| self.eq_ident(i, v)),
            Simple::Class(c) => el.classes().any(|x| self.eq_ident(x, c)),
            Simple::Attr(a) => match_attr(el, a),
            Simple::Root => self.doc.node(id).parent() == Some(NodeId::ROOT),
            Simple::Empty => self.doc.children(id).all(|c| match self.doc.text(c) {
                Some(t) => t.is_empty(),
                None => !self.doc.node(c).is_element(),
            }),
            Simple::Link => {
                el.namespace == Namespace::Html
                    && matches!(el.name.as_str(), "a" | "area")
                    && el.has_attr("href")
            }
            Simple::Checked => {
                (el.is("input")
                    && el.has_attr("checked")
                    && el.attr("type").is_some_and(|t| {
                        t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio")
                    }))
                    || (el.is("option") && el.has_attr("selected"))
            }
            Simple::Disabled => is_form_control(el) && el.has_attr("disabled"),
            Simple::Enabled => is_form_control(el) && !el.has_attr("disabled"),
            Simple::Required => is_input_like(el) && el.has_attr("required"),
            Simple::Optional => is_input_like(el) && !el.has_attr("required"),
            Simple::Open => (el.is("details") || el.is("dialog")) && el.has_attr("open"),
            Simple::Lang(range) => {
                let lang = std::iter::once(id)
                    .chain(self.doc.ancestors(id))
                    .find_map(|a| self.doc.element(a).and_then(|e| e.attr("lang")));
                lang.is_some_and(|l| {
                    let l = l.to_ascii_lowercase();
                    l == **range
                        || (l.starts_with(&**range) && l.as_bytes().get(range.len()) == Some(&b'-'))
                })
            }
            Simple::Nth(n) => self.match_nth(n, id),
            Simple::Not(list) => !self.matches_any(list, id),
            Simple::Is(list) => self.matches_any(list, id),
            Simple::Never => false,
        }
    }

    fn match_nth(&self, n: &Nth, id: NodeId) -> bool {
        if let Some(of) = &n.of
            && !self.matches_any(of, id)
        {
            return false;
        }
        let me = self.el(id);
        let same_kind = |other: NodeId| -> bool {
            if n.of_type {
                let o = self.el(other);
                o.name == me.name && o.namespace == me.namespace
            } else if let Some(of) = &n.of {
                self.matches_any(of, other)
            } else {
                true
            }
        };
        let mut index: i64 = 1;
        let mut cur = if n.from_end {
            self.next_element(id)
        } else {
            self.prev_element(id)
        };
        while let Some(s) = cur {
            if same_kind(s) {
                index += 1;
            }
            cur = if n.from_end {
                self.next_element(s)
            } else {
                self.prev_element(s)
            };
        }
        let (a, b) = (i64::from(n.a), i64::from(n.b));
        if a == 0 {
            index == b
        } else {
            let diff = index - b;
            diff % a == 0 && diff / a >= 0
        }
    }
}

fn is_form_control(el: &ElementData) -> bool {
    el.namespace == Namespace::Html
        && matches!(
            el.name.as_str(),
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        )
}

fn is_input_like(el: &ElementData) -> bool {
    el.namespace == Namespace::Html && matches!(el.name.as_str(), "input" | "select" | "textarea")
}

/// HTML attributes whose values match case-insensitively by default.
const CASE_INSENSITIVE_ATTRS: &[&str] = &[
    "accept",
    "accept-charset",
    "align",
    "alink",
    "axis",
    "bgcolor",
    "charset",
    "checked",
    "clear",
    "codetype",
    "color",
    "compact",
    "declare",
    "defer",
    "dir",
    "direction",
    "disabled",
    "enctype",
    "face",
    "frame",
    "hreflang",
    "http-equiv",
    "lang",
    "language",
    "link",
    "media",
    "method",
    "multiple",
    "nohref",
    "noresize",
    "noshade",
    "nowrap",
    "readonly",
    "rel",
    "rev",
    "rules",
    "scope",
    "scrolling",
    "selected",
    "shape",
    "target",
    "text",
    "type",
    "valign",
    "valuetype",
    "vlink",
];

fn match_attr(el: &ElementData, a: &AttrSel) -> bool {
    let Some(attr) = el
        .attrs
        .iter()
        .find(|x| x.name.eq_ignore_ascii_case(&a.name))
    else {
        return false;
    };
    let v = attr.value.as_str();
    let sel = &*a.value;
    let ci = a.case_insensitive.unwrap_or_else(|| {
        el.namespace == Namespace::Html && CASE_INSENSITIVE_ATTRS.contains(&&*a.name)
    });
    let eq = |x: &str, y: &str| {
        if ci {
            x.eq_ignore_ascii_case(y)
        } else {
            x == y
        }
    };
    match a.op {
        AttrOp::Exists => true,
        AttrOp::Equals => eq(v, sel),
        AttrOp::Includes => {
            !sel.is_empty()
                && !sel.contains(char::is_whitespace)
                && v.split_ascii_whitespace().any(|w| eq(w, sel))
        }
        AttrOp::DashMatch => {
            eq(v, sel)
                || (v.len() > sel.len()
                    && v.as_bytes()[sel.len()] == b'-'
                    && v.is_char_boundary(sel.len())
                    && eq(&v[..sel.len()], sel))
        }
        AttrOp::Prefix => {
            !sel.is_empty()
                && v.len() >= sel.len()
                && v.is_char_boundary(sel.len())
                && eq(&v[..sel.len()], sel)
        }
        AttrOp::Suffix => {
            !sel.is_empty()
                && v.len() >= sel.len()
                && v.is_char_boundary(v.len() - sel.len())
                && eq(&v[v.len() - sel.len()..], sel)
        }
        AttrOp::Substring => {
            !sel.is_empty()
                && if ci {
                    v.to_ascii_lowercase().contains(&sel.to_ascii_lowercase())
                } else {
                    v.contains(sel)
                }
        }
    }
}

/// The bucket key of a selector (from its subject compound) for rule indexing.
pub(crate) enum BucketKey<'a> {
    Id(&'a str),
    Class(&'a str),
    Tag(&'a str),
    Universal,
}

impl Selector {
    /// Most selective key of the subject compound.
    pub fn bucket_key(&self) -> BucketKey<'_> {
        let subject = &self.compounds[0];
        let mut key = BucketKey::Universal;
        for s in subject.iter() {
            match s {
                Simple::Id(id) => return BucketKey::Id(id),
                Simple::Class(c) if !matches!(key, BucketKey::Class(_)) => {
                    key = BucketKey::Class(c)
                }
                Simple::Tag { lower, .. } if matches!(key, BucketKey::Universal) => {
                    key = BucketKey::Tag(lower)
                }
                _ => {}
            }
        }
        key
    }

    /// True if the selector can never match (e.g. contains a pseudo-element).
    pub fn never_matches(&self) -> bool {
        self.compounds
            .iter()
            .any(|c| c.iter().any(|s| matches!(s, Simple::Never)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(s: &str) -> (u32, u32, u32) {
        let list = parse_selector_list(&mut Parser::new(s)).expect(s);
        let sp = Spec::unpack(list[0].specificity);
        (sp.a, sp.b, sp.c)
    }

    #[test]
    fn specificity() {
        assert_eq!(spec("*"), (0, 0, 0));
        assert_eq!(spec("li"), (0, 0, 1));
        assert_eq!(spec("ul li"), (0, 0, 2));
        assert_eq!(spec("ul ol+li"), (0, 0, 3));
        assert_eq!(spec("h1 + *[rel=up]"), (0, 1, 1));
        assert_eq!(spec("ul ol li.red"), (0, 1, 3));
        assert_eq!(spec("li.red.level"), (0, 2, 1));
        assert_eq!(spec("#x34y"), (1, 0, 0));
        assert_eq!(spec("#s12:not(FOO)"), (1, 0, 1));
        assert_eq!(spec(":is(#a, .b) p"), (1, 0, 1));
        assert_eq!(spec(":where(#a, .b) p"), (0, 0, 1));
        assert_eq!(spec("li:nth-child(2n+1 of .x)"), (0, 2, 1));
        assert_eq!(spec("a::before"), (0, 0, 2));
    }

    #[test]
    fn invalid() {
        for s in [
            "",
            "a >",
            "> a",
            "a,,b",
            ":unknown-pseudo",
            "a:nth-child(foo)",
            "[=x]",
            ".",
            "#",
            "a!b",
            ":has(b)",
        ] {
            assert!(
                parse_selector_list(&mut Parser::new(s)).is_err(),
                "{s:?} should be invalid"
            );
        }
        assert!(
            parse_selector_list(&mut Parser::new(":is(:bogus, a)")).is_ok(),
            "forgiving"
        );
    }
}
