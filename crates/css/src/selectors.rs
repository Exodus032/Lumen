//! Selector parsing, specificity and matching against the arena DOM.
//!
//! Selectors are stored right-to-left (subject compound first) so matching
//! starts at the element and walks ancestors/siblings only when needed.
//!
//! Supported beyond the basics: dynamic pseudo-classes read from
//! [`ElementState`] (`:hover :active :focus :focus-within :focus-visible
//! :target :visited`), `:has()` (relative selectors), `:dir()`, CSS nesting
//! (`&`, resolved at parse time to `:is(<parent list>)`) and the
//! pseudo-elements `::before ::after ::marker ::first-line ::first-letter`
//! (recorded on the selector, matched against the originating element).

use std::cell::{Cell, OnceCell};
use std::sync::Arc;

use cssparser::{Parser, Token, parse_nth};
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId};
use lumen_common::lookup::ElementKey;
use lumen_common::style::{Direction, PseudoElement};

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

impl Combinator {
    pub fn is_sibling(self) -> bool {
        matches!(
            self,
            Combinator::NextSibling | Combinator::SubsequentSibling
        )
    }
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
    /// `:scope` (and `&` outside of nesting): the query scope, or the root
    /// element in stylesheets.
    Scope,
    Empty,
    /// `:link`: every link while matching normally; only unvisited links in
    /// visited mode (see [`MatchCtx::visited_mode`]).
    Link,
    /// `:visited`: only matches in visited mode.
    Visited,
    /// `:any-link`.
    AnyLink,
    /// `:hover`, `:active`, `:focus`, `:focus-within`, `:focus-visible`,
    /// `:target` and the form states set by the page (`:checked`,
    /// `:indeterminate`, `:disabled`, `:read-write`, `:placeholder-shown`,
    /// `:default`, `:valid`, `:invalid`).
    State(ElementState),
    /// `:state(x)`: a custom state of a custom element.
    CustomState(Box<str>),
    /// `:enabled`: a disableable element without `DISABLED`.
    Enabled,
    /// `:paused`.
    Paused,
    /// `:read-write`: `READ_WRITE`, or inside an editing host.
    ReadWrite,
    /// `:read-only`: any other element.
    ReadOnly,
    Required,
    Optional,
    Open,
    Lang(Box<str>),
    Dir(Direction),
    Nth(Box<Nth>),
    Not(Arc<[Selector]>),
    /// (Shared: what `&` stands for holds all rules around it.)
    Is(Arc<[Selector]>),
    /// `:has()`: relative selectors whose leftmost compound is
    /// [`Simple::HasAnchor`].
    Has(Arc<[Selector]>),
    /// The element `:has()` is evaluated on.
    HasAnchor,
    /// `:defined`: not a custom element (no `-` in its name), or one that
    /// was upgraded ([`ElementState::DEFINED`]).
    Defined,
    /// Every element, unless what is concealed is asked for
    /// ([`MatchCtx::reveals`]).
    Concealed,
    /// `:host` / `:host(<compound>)`: the shadow host, and only while
    /// matching a rule of its shadow tree (see [`MatchCtx::shadow`]).
    Host(Option<Box<[Selector]>>),
    /// `:host-context(<compound>)`: the shadow host when it or a
    /// shadow-including ancestor matches.
    HostContext(Arc<[Selector]>),
    /// `:active-view-transition-type(<ident>#)`.
    ViewTransitionType(Box<[Box<str>]>),
    /// Unsupported states and pseudo-elements: never match.
    Never,
    /// `::cue`: no element, but the page knows it (`Stylesheet::cue_rules`).
    Cue,
}

/// A shadow-tree pseudo-element ending a selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShadowPseudo {
    /// `::slotted(<compound>)`: the selector's compounds match the `<slot>`
    /// (in its shadow tree), the list the element assigned to it.
    Slotted(Box<[Selector]>),
    /// `::part(<ident>+)`: the selector's compounds match the shadow host
    /// (in the host's tree); the element must carry every name in its
    /// `part` attribute and match the pseudo-classes that follow.
    Part(Box<[Box<str>]>, Box<[Simple]>),
    /// A pseudo-element that is a node ([`Document::generate`]): the
    /// selector's compounds match its originating element, `compound` the
    /// node itself.
    Generated {
        /// With its colons, as the node is named.
        name: &'static str,
        compound: Box<[Simple]>,
    },
}

/// Whether a simple selector makes its compound able to match the
/// featureless shadow host.
fn mentions_host(s: &Simple) -> bool {
    match s {
        Simple::Host(_) | Simple::HostContext(_) => true,
        Simple::Is(list) => list
            .iter()
            .any(|sel| sel.compounds.len() == 1 && sel.compounds[0].iter().any(mentions_host)),
        _ => false,
    }
}

/// Whether a simple selector contains `:has()` anywhere (directly or inside
/// `:not()`/`:is()`/`:nth-child(… of S)`/…), so whether its match can have
/// been changed by a change inside that `:has()`.
pub(crate) fn mentions_has(s: &Simple) -> bool {
    let in_list = |l: &[Selector]| {
        l.iter()
            .any(|sel| sel.compounds.iter().flatten().any(mentions_has))
    };
    match s {
        Simple::Has(_) => true,
        Simple::Not(l) | Simple::Is(l) | Simple::HostContext(l) => in_list(l),
        Simple::Host(arg) => arg.as_deref().is_some_and(in_list),
        Simple::Nth(n) => n.of.as_deref().is_some_and(in_list),
        _ => false,
    }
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
    /// The pseudo-element this selector styles (`p::before`), if any.
    pub pseudo: Option<PseudoElement>,
    /// `::slotted()` / `::part()` (possibly followed by [`Self::pseudo`]).
    pub shadow: Option<Box<ShadowPseudo>>,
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

/// Parsing context.
#[derive(Clone, Copy)]
struct Ctx<'p> {
    /// The enclosing style rule's selector list (CSS nesting) and its
    /// specificity; `&` becomes `:is(<list>)`. `None` at top level, where
    /// `&` means `:scope`.
    nest: Option<(&'p Arc<[Selector]>, Spec)>,
    /// Set when `&` was seen.
    amp: Option<&'p Cell<bool>>,
    /// Inside `:is()`/`:not()`/`:has()`/`of S`: no pseudo-elements.
    nested: bool,
    /// Inside `:has()`: no nested `:has()`.
    in_has: bool,
    /// Of a script call: no namespace prefix is declared.
    script: bool,
    /// The roots of the enclosing `@scope` rule: `:scope` becomes
    /// `:is(<roots>)` (specificity of one pseudo-class).
    scope: Option<&'p Arc<[Selector]>>,
}

impl Ctx<'_> {
    const TOP: Ctx<'static> = Ctx {
        nest: None,
        amp: None,
        nested: false,
        in_has: false,
        script: false,
        scope: None,
    };

    fn inner(self) -> Self {
        Ctx {
            nested: true,
            ..self
        }
    }
}

/// Parse a strict selector list (any invalid selector invalidates the list).
pub(crate) fn parse_selector_list(input: &mut Parser<'_>) -> PResult<Vec<Selector>> {
    input.parse_comma_separated(|i| parse_complex(i, Ctx::TOP))
}

/// The selectors of a script call (`querySelector`).
pub(crate) fn parse_script_selector_list(input: &mut Parser<'_>) -> PResult<Vec<Selector>> {
    let ctx = Ctx {
        script: true,
        ..Ctx::TOP
    };
    input.parse_comma_separated(|i| parse_complex(i, ctx))
}

/// A strict selector list where `:scope` names the `@scope` roots `scope`
/// (scoping limits).
pub(crate) fn parse_scoped_selector_list(
    input: &mut Parser<'_>,
    scope: &[Selector],
) -> PResult<Vec<Selector>> {
    let scope = parent_list(scope);
    let ctx = Ctx {
        scope: Some(&scope),
        ..Ctx::TOP
    };
    input.parse_comma_separated(|i| parse_complex(i, ctx))
}

/// Parse the selector list of a rule nested in a style rule whose selectors
/// are `parent`. Selectors without `&` are relative to it (`> a` → `& > a`,
/// `a` → `& a`). Inside `@scope`, `scope` holds its roots (`parent` too):
/// `:scope` names them like `&`.
pub(crate) fn parse_nested_selector_list(
    input: &mut Parser<'_>,
    parent: &[Selector],
    scope: Option<&[Selector]>,
) -> PResult<Vec<Selector>> {
    let own = parent_list(parent);
    let spec = max_spec(parent);
    let scope = scope.map(parent_list);
    let list = input.parse_comma_separated(|i| {
        let amp = Cell::new(false);
        let ctx = Ctx {
            nest: Some((&own, spec)),
            amp: Some(&amp),
            nested: false,
            in_has: false,
            script: false,
            scope: scope.as_ref(),
        };
        let lead = parse_leading_combinator(i);
        let sel = parse_complex(i, ctx)?;
        if lead.is_none() && amp.get() {
            return Ok(sel);
        }
        Ok(append_compound(
            sel,
            lead.unwrap_or(Combinator::Descendant),
            vec![Simple::Is(own.clone())],
            spec,
        ))
    })?;
    let mut left = MAX_WEIGHT;
    if !is_light(&list, &mut left) {
        return fail();
    }
    Ok(list)
}

/// Simple selectors in a nested rule's list at most, with what every `&`
/// stands for: `& & { & & { …` doubles with each level, and whoever looks at
/// a selector looks at all of it.
const MAX_WEIGHT: usize = 1 << 16;

/// Whether `list` has no more than `left` simple selectors.
fn is_light(list: &[Selector], left: &mut usize) -> bool {
    list.iter()
        .flat_map(|s| s.compounds.iter().flatten())
        .all(|s| {
            let Some(rest) = left.checked_sub(1) else {
                return false;
            };
            *left = rest;
            match s {
                Simple::Is(l) | Simple::Not(l) | Simple::Has(l) | Simple::HostContext(l) => {
                    is_light(l, left)
                }
                Simple::Host(Some(l)) => is_light(l, left),
                Simple::Nth(n) => n.of.as_deref().is_none_or(|l| is_light(l, left)),
                _ => true,
            }
        })
}

/// `parent` without pseudo-element selectors (which cannot be nested).
fn parent_list(parent: &[Selector]) -> Arc<[Selector]> {
    parent
        .iter()
        .filter(|s| s.pseudo.is_none())
        .cloned()
        .collect()
}

/// Keep `sel` (a rule selector inside `@scope (roots) to (limits)`) out of
/// the subtrees of its scoping limits: the subject must not be, or be
/// inside, a `limits` element below a root. Scoping adds no specificity.
pub(crate) fn exclude_scope_limits(sel: &mut Selector, roots: &[Selector], limits: &[Selector]) {
    let roots = parent_list(roots);
    let root = || vec![Simple::Is(roots.clone())];
    let mut excluded = Vec::with_capacity(limits.len() * 2);
    for l in limits {
        // `R L` and `R L *`.
        excluded.push(append_compound(
            l.clone(),
            Combinator::Descendant,
            root(),
            Spec::default(),
        ));
        let mut inside = single(Vec::new());
        inside.compounds = std::iter::once(Box::default())
            .chain(l.compounds.iter().cloned())
            .collect();
        inside.combinators = std::iter::once(Combinator::Descendant)
            .chain(l.combinators.iter().copied())
            .collect();
        excluded.push(append_compound(
            inside,
            Combinator::Descendant,
            root(),
            Spec::default(),
        ));
    }
    let mut subject = std::mem::take(&mut sel.compounds[0]).into_vec();
    subject.push(Simple::Not(excluded.into()));
    sel.compounds[0] = subject.into_boxed_slice();
}

fn append_compound(
    mut sel: Selector,
    comb: Combinator,
    compound: Vec<Simple>,
    spec: Spec,
) -> Selector {
    let mut compounds = sel.compounds.into_vec();
    compounds.push(compound.into_boxed_slice());
    let mut combinators = sel.combinators.into_vec();
    combinators.push(comb);
    let mut s = Spec::unpack(sel.specificity);
    s.add(spec);
    sel.compounds = compounds.into_boxed_slice();
    sel.combinators = combinators.into_boxed_slice();
    sel.specificity = s.pack();
    sel
}

fn parse_leading_combinator(input: &mut Parser<'_>) -> Option<Combinator> {
    input
        .try_parse(|i| -> PResult<Combinator> {
            match i.next()? {
                Token::Delim('>') => Ok(Combinator::Child),
                Token::Delim('+') => Ok(Combinator::NextSibling),
                Token::Delim('~') => Ok(Combinator::SubsequentSibling),
                _ => fail(),
            }
        })
        .ok()
}

/// Forgiving list for `:is()`/`:where()`: invalid entries are dropped.
fn parse_forgiving_list(input: &mut Parser<'_>, ctx: Ctx<'_>) -> Vec<Selector> {
    input.parse_comma_separated_ignoring_errors(|i| parse_complex(i, ctx.inner()))
}

fn parse_strict_list(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Vec<Selector>> {
    input.parse_comma_separated(|i| parse_complex(i, ctx.inner()))
}

/// Compounds of one selector at most: matching goes through them on the
/// stack.
const MAX_COMPOUNDS: usize = 4096;

fn parse_complex(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Selector> {
    let mut compounds = Vec::new();
    let mut combinators = Vec::new();
    let mut spec = Spec::default();
    let mut pseudo = None;
    let mut shadow = None;
    loop {
        let (compound, s, pe, sh) = parse_compound(input, ctx)?;
        if compounds.len() >= MAX_COMPOUNDS {
            return fail();
        }
        compounds.push(compound.into_boxed_slice());
        spec.add(s);
        if pe.is_some() || sh.is_some() {
            // Nothing may follow a pseudo-element.
            input.skip_whitespace();
            if !input.is_exhausted() {
                return fail();
            }
            pseudo = pe;
            shadow = sh.map(Box::new);
            break;
        }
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
        pseudo,
        shadow,
    })
}

type Compound = (
    Vec<Simple>,
    Spec,
    Option<PseudoElement>,
    Option<ShadowPseudo>,
);

fn parse_compound(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Compound> {
    let mut simples = Vec::new();
    let mut spec = Spec::default();
    let mut any = false;
    input.skip_whitespace();

    // Optional type selector or universal, with optional namespace prefix
    // (`ns|name`, `*|name`, `|name`; namespaces are not checked, but a
    // script call has none).
    let state = input.state();
    let type_name: Option<Option<String>> = match input.next_including_whitespace().cloned() {
        Ok(Token::Ident(name)) => Some(after_ns_prefix(input, Some(name.to_string()), ctx)?),
        Ok(Token::Delim('*')) => Some(after_ns_prefix(input, None, ctx)?),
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
            Token::Delim('&') => {
                match ctx.nest {
                    Some((parent, own)) => {
                        spec.add(own);
                        simples.push(Simple::Is(parent.clone()));
                    }
                    None => simples.push(Simple::Scope),
                }
                if let Some(amp) = ctx.amp {
                    amp.set(true);
                }
            }
            Token::SquareBracketBlock => {
                spec.b += 1;
                let attr = input.parse_nested_block(|i| parse_attr(i, ctx))?;
                simples.push(Simple::Attr(Box::new(attr)));
            }
            Token::Colon => match parse_pseudo(input, ctx)? {
                Pseudo::Class(simple, s) => {
                    spec.add(s);
                    simples.push(simple);
                }
                Pseudo::Element(pe) => {
                    if ctx.nested {
                        return fail();
                    }
                    spec.c += 1;
                    match pe {
                        Some(pe) => return Ok((simples, spec, Some(pe), None)),
                        None => simples.push(Simple::Never),
                    }
                }
                Pseudo::Cue => {
                    if ctx.nested {
                        return fail();
                    }
                    spec.c += 1;
                    simples.push(Simple::Cue);
                }
                Pseudo::Shadow(sh, s) => {
                    if ctx.nested {
                        return fail();
                    }
                    spec.add(s);
                    // `::part(x):hover`, `::view-transition-new(x):only-child`.
                    let mut sh = sh;
                    if let ShadowPseudo::Part(_, own)
                    | ShadowPseudo::Generated { compound: own, .. } = &mut sh
                    {
                        let mut list = std::mem::take(own).into_vec();
                        while let Ok((s, sp)) = input.try_parse(|i| -> PResult<(Simple, Spec)> {
                            if !matches!(i.next_including_whitespace()?, Token::Colon) {
                                return fail();
                            }
                            match parse_pseudo(i, ctx.inner())? {
                                Pseudo::Class(s, sp) => Ok((s, sp)),
                                _ => fail(),
                            }
                        }) {
                            list.push(s);
                            spec.add(sp);
                        }
                        *own = list.into();
                    }
                    // `::part(x)::before`, `::slotted(x)::after`.
                    let after = input.try_parse(|i| -> PResult<Option<PseudoElement>> {
                        for _ in 0..2 {
                            if !matches!(i.next_including_whitespace()?, Token::Colon) {
                                return fail();
                            }
                        }
                        match i.next_including_whitespace()?.clone() {
                            Token::Ident(n) => Ok(pseudo_element(&lower(&n))),
                            _ => fail(),
                        }
                    });
                    let pe = match after {
                        Ok(Some(pe)) => Some(pe),
                        Ok(None) => {
                            simples.push(Simple::Never);
                            None
                        }
                        Err(_) => None,
                    };
                    return Ok((simples, spec, pe, Some(sh)));
                }
            },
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
    Ok((simples, spec, None, None))
}

/// After `first` (an ident or `*` = `None`): if a `|` follows, `first` was a
/// namespace prefix and the local name comes next.
fn after_ns_prefix(
    input: &mut Parser<'_>,
    first: Option<String>,
    ctx: Ctx<'_>,
) -> PResult<Option<String>> {
    let state = input.state();
    if let Ok(Token::Delim('|')) = input.next_including_whitespace() {
        if ctx.script && first.is_some() {
            return fail();
        }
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

fn parse_attr(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<AttrSel> {
    let name = match input.next()?.clone() {
        Token::Ident(n) => after_ns_prefix(input, Some(n.to_string()), ctx)?,
        Token::Delim('*') => after_ns_prefix(input, None, ctx)?,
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

enum Pseudo {
    Class(Simple, Spec),
    /// A pseudo-element; `None` = one Lumen does not style (never matches).
    Element(Option<PseudoElement>),
    /// `::cue` / `::cue()`.
    Cue,
    /// `::slotted()` / `::part()`.
    Shadow(ShadowPseudo, Spec),
}

/// The argument of `::slotted()`, `:host()`, `:host-context()`: one
/// compound selector.
fn parse_compound_arg(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Box<[Selector]>> {
    let sel = parse_complex(input, ctx.inner())?;
    if sel.compounds.len() != 1 {
        return fail();
    }
    Ok(Box::new([sel]))
}

/// `::slotted(…)` / `::part(…)` after `::`.
fn parse_shadow_pseudo(name: &str, input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Pseudo> {
    let c = Spec { a: 0, b: 0, c: 1 };
    match name {
        "slotted" => {
            let list = parse_compound_arg(input, ctx)?;
            let mut s = c;
            s.add(max_spec(&list));
            Ok(Pseudo::Shadow(ShadowPseudo::Slotted(list), s))
        }
        "part" => {
            let mut names = Vec::new();
            while let Ok(n) = input.try_parse(|i| i.expect_ident_cloned()) {
                names.push(n.as_ref().into());
            }
            if names.is_empty() || !input.is_exhausted() {
                return fail();
            }
            Ok(Pseudo::Shadow(
                ShadowPseudo::Part(names.into(), Box::default()),
                c,
            ))
        }
        "view-transition-group"
        | "view-transition-group-children"
        | "view-transition-image-pair"
        | "view-transition-old"
        | "view-transition-new" => {
            let mut compound = Vec::new();
            let mut spec = Spec::default();
            if let Ok(name) = input.try_parse(|i| i.expect_ident_cloned()) {
                spec = c;
                compound.push(Simple::Attr(Box::new(AttrSel {
                    name: GENERATED_NAME.into(),
                    op: AttrOp::Equals,
                    value: name.as_ref().into(),
                    case_insensitive: None,
                })));
            } else if input.try_parse(|i| i.expect_delim('*')).is_err() && input.is_exhausted() {
                return fail();
            }
            while !input.is_exhausted() {
                match (
                    input.next_including_whitespace()?.clone(),
                    input.next_including_whitespace()?.clone(),
                ) {
                    (Token::Delim('.'), Token::Ident(class)) => {
                        spec = c;
                        compound.push(Simple::Class(class.as_ref().into()));
                    }
                    _ => return fail(),
                }
            }
            let name = GENERATED
                .iter()
                .find(|g| &g[2..] == name)
                .expect("listed there");
            Ok(Pseudo::Shadow(
                ShadowPseudo::Generated {
                    name,
                    compound: compound.into(),
                },
                spec,
            ))
        }
        "scroll-button" => {
            let to = if input.try_parse(|i| i.expect_delim('*')).is_ok() {
                None
            } else {
                Some(match &*lower(&input.expect_ident_cloned()?) {
                    "up" | "block-start" => "up",
                    "down" | "block-end" => "down",
                    "left" | "inline-start" => "left",
                    "right" | "inline-end" => "right",
                    _ => return fail(),
                })
            };
            input.expect_exhausted()?;
            Ok(named_generated("::scroll-button", to))
        }
        "picker" => {
            let of = input.expect_ident_cloned()?;
            input.expect_exhausted()?;
            if !of.eq_ignore_ascii_case("select") {
                return fail();
            }
            Ok(named_generated("::picker", Some("select")))
        }
        "cue" => {
            // (The page's cues have a document of their own: `cue_rules`.)
            input.parse_comma_separated(|i| parse_compound_arg(i, ctx))?;
            Ok(Pseudo::Cue)
        }
        "highlight" => {
            let name = input.expect_ident_cloned()?;
            if !input.is_exhausted() {
                return fail();
            }
            Ok(Pseudo::Element(PseudoElement::highlight(&name)))
        }
        _ => {
            while input.next().is_ok() {}
            Ok(Pseudo::Element(None))
        }
    }
}

/// The attribute of a pseudo-element node holding its argument
/// (`::view-transition-group(<name>)`).
pub(crate) const GENERATED_NAME: &str = "name";

/// The pseudo-elements that are nodes ([`Document::generate`]).
pub(crate) const GENERATED: [&str; 13] = [
    "::view-transition",
    "::view-transition-group",
    "::view-transition-group-children",
    "::view-transition-image-pair",
    "::view-transition-old",
    "::view-transition-new",
    "::details-content",
    "::scroll-marker",
    "::scroll-marker-group",
    "::scroll-button",
    "::picker",
    "::picker-icon",
    "::checkmark",
];

/// The pseudo-element node without an argument called `name`.
fn generated_ident(name: &str) -> Option<ShadowPseudo> {
    let plain = matches!(
        name,
        "view-transition"
            | "details-content"
            | "scroll-marker"
            | "scroll-marker-group"
            | "picker-icon"
            | "checkmark"
    );
    let name = GENERATED.iter().find(|g| plain && &g[2..] == name)?;
    Some(ShadowPseudo::Generated {
        name,
        compound: Box::default(),
    })
}

fn named_generated(name: &'static str, argument: Option<&str>) -> Pseudo {
    let attr = argument.map(|value| {
        Simple::Attr(Box::new(AttrSel {
            name: GENERATED_NAME.into(),
            op: AttrOp::Equals,
            value: value.into(),
            case_insensitive: None,
        }))
    });
    Pseudo::Shadow(
        ShadowPseudo::Generated {
            name,
            compound: attr.into_iter().collect(),
        },
        Spec { a: 0, b: 0, c: 1 },
    )
}

fn pseudo_element(name: &str) -> Option<PseudoElement> {
    Some(match name {
        "before" => PseudoElement::Before,
        "placeholder" | "-webkit-input-placeholder" => PseudoElement::Placeholder,
        "selection" => PseudoElement::Selection,
        "after" => PseudoElement::After,
        "marker" => PseudoElement::Marker,
        "first-line" => PseudoElement::FirstLine,
        "first-letter" => PseudoElement::FirstLetter,
        "backdrop" => PseudoElement::Backdrop,
        "file-selector-button" | "-webkit-file-upload-button" => PseudoElement::FileButton,
        "target-text" => PseudoElement::TargetText,
        "spelling-error" | "grammar-error" | "search-text" => PseudoElement::Unseen,
        "-webkit-scrollbar" => PseudoElement::Scrollbar,
        "-webkit-calendar-picker-indicator" => PseudoElement::CalendarPickerIndicator,
        "-webkit-color-swatch-wrapper" => PseudoElement::ColorSwatchWrapper,
        "-webkit-color-swatch" => PseudoElement::ColorSwatch,
        "-webkit-progress-bar" | "-webkit-meter-bar" => PseudoElement::Bar,
        "-webkit-progress-value" | "-webkit-meter-optimum-value" => PseudoElement::BarValue,
        "-webkit-meter-suboptimum-value" => PseudoElement::BarFair,
        "-webkit-meter-even-less-good-value" => PseudoElement::BarPoor,
        "-webkit-slider-runnable-track" => PseudoElement::SliderTrack,
        "-webkit-slider-thumb" => PseudoElement::SliderThumb,
        n if n.starts_with("-webkit-datetime-edit") => PseudoElement::DateTimeEdit,
        _ => return None,
    })
}

fn parse_pseudo(input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Pseudo> {
    let tok = input.next_including_whitespace()?.clone();
    match &tok {
        Token::Colon => match input.next_including_whitespace()?.clone() {
            Token::Ident(name) => match &*lower(&name) {
                "cue" => Ok(Pseudo::Cue),
                // (Chrome has no regions.)
                "cue-region" => fail(),
                name => match (generated_ident(name), pseudo_element(name)) {
                    (Some(p), _) => Ok(Pseudo::Shadow(p, Spec { a: 0, b: 0, c: 1 })),
                    (_, None) if !name.starts_with("-webkit-") && name != "column" => fail(),
                    (_, known) => Ok(Pseudo::Element(known)),
                },
            },
            Token::Function(name) => {
                let name = lower(&name).into_owned();
                input.parse_nested_block(|i| parse_shadow_pseudo(&name, i, ctx))
            }
            _ => fail(),
        },
        Token::Ident(name) => {
            let name = lower(name);
            if &*name == "scope"
                && let Some(roots) = ctx.scope
            {
                if let Some(amp) = ctx.amp {
                    amp.set(true);
                }
                let spec = Spec { a: 0, b: 1, c: 0 };
                return Ok(Pseudo::Class(Simple::Is(roots.clone()), spec));
            }
            // Legacy single-colon pseudo-elements.
            if matches!(&*name, "before" | "after" | "first-line" | "first-letter") {
                return Ok(Pseudo::Element(pseudo_element(&name)));
            }
            let state = |s: ElementState| Simple::State(s);
            let simple = match &*name {
                "root" => Simple::Root,
                "scope" => Simple::Scope,
                "first-child" => nth(1, false, false),
                "last-child" => nth(1, true, false),
                "only-child" => Simple::Is(Arc::new([single(vec![
                    nth(1, false, false),
                    nth(1, true, false),
                ])])),
                "first-of-type" => nth(1, false, true),
                "last-of-type" => nth(1, true, true),
                "only-of-type" => Simple::Is(Arc::new([single(vec![
                    nth(1, false, true),
                    nth(1, true, true),
                ])])),
                "empty" => Simple::Empty,
                "link" => Simple::Link,
                "visited" => Simple::Visited,
                "any-link" | "-webkit-any-link" => Simple::AnyLink,
                "hover" => state(ElementState::HOVER),
                "active" => state(ElementState::ACTIVE),
                "focus" => state(ElementState::FOCUS),
                "focus-within" => state(ElementState::FOCUS_WITHIN),
                "focus-visible" | "-moz-focusring" => state(ElementState::FOCUS_VISIBLE),
                "target" => state(ElementState::TARGET),
                "checked" => state(ElementState::CHECKED),
                "indeterminate" => state(ElementState::INDETERMINATE),
                "disabled" => state(ElementState::DISABLED),
                "enabled" => Simple::Enabled,
                "target-current" => state(ElementState::TARGET_CURRENT),
                "-internal-wrapped" => state(ElementState::WRAPPED),
                "-internal-concealed" => Simple::Concealed,
                "read-write" => Simple::ReadWrite,
                "read-only" => Simple::ReadOnly,
                "placeholder-shown" => state(ElementState::PLACEHOLDER_SHOWN),
                "default" => state(ElementState::DEFAULT),
                "valid" => state(ElementState::VALID),
                "invalid" => state(ElementState::INVALID),
                "required" => Simple::Required,
                "optional" => Simple::Optional,
                "open" => Simple::Open,
                "defined" => Simple::Defined,
                "popover-open" => state(ElementState::POPOVER_OPEN),
                "fullscreen" | "-webkit-full-screen" => state(ElementState::FULLSCREEN),
                "modal" => state(ElementState::MODAL),
                "autofill" | "-webkit-autofill" => state(ElementState::AUTOFILL),
                "host" => Simple::Host(None),
                "active-view-transition" => state(ElementState::VIEW_TRANSITION),
                "in-range" => state(ElementState::IN_RANGE),
                "out-of-range" => state(ElementState::OUT_OF_RANGE),
                "user-valid" => state(ElementState::USER_VALID),
                "user-invalid" => state(ElementState::USER_INVALID),
                "playing" => state(ElementState::PLAYING),
                "paused" => Simple::Paused,
                "picture-in-picture" => Simple::CustomState("-lumen-picture".into()),
                // (No timed text cues are elements.)
                "volume-locked" | "past" | "future" | "current" => Simple::Is(Arc::new([])),
                // (Script keeps these with the custom states: `MEDIA_STATES`
                // in `lazy.js`.)
                "seeking" => Simple::CustomState("-lumen-seeking".into()),
                "buffering" => Simple::CustomState("-lumen-buffering".into()),
                "stalled" => Simple::CustomState("-lumen-stalled".into()),
                "muted" => {
                    let list = "video:is(:state(-lumen-muted), [muted]:not(:state(-lumen-unmuted))), \
                                audio:is(:state(-lumen-muted), [muted]:not(:state(-lumen-unmuted)))";
                    let list = parse_strict_list(&mut Parser::new(list), ctx)?;
                    Simple::Is(list.into())
                }
                _ => return fail(),
            };
            Ok(Pseudo::Class(simple, B))
        }
        Token::Function(name) => {
            let name = lower(name).into_owned();
            input.parse_nested_block(|i| parse_functional_pseudo(&name, i, ctx))
        }
        _ => fail(),
    }
}

fn single(simples: Vec<Simple>) -> Selector {
    Selector {
        compounds: Box::new([simples.into_boxed_slice()]),
        combinators: Box::new([]),
        specificity: 0,
        pseudo: None,
        shadow: None,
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

fn parse_functional_pseudo(name: &str, input: &mut Parser<'_>, ctx: Ctx<'_>) -> PResult<Pseudo> {
    let class = |s: Simple, spec: Spec| Ok(Pseudo::Class(s, spec));
    match name {
        "state" => {
            let name = input.expect_ident()?.as_ref().into();
            class(Simple::CustomState(name), B)
        }
        "active-view-transition-type" => {
            let types = input.parse_comma_separated(|i| Ok(i.expect_ident()?.as_ref().into()))?;
            class(Simple::ViewTransitionType(types.into()), B)
        }
        "not" => {
            let list = parse_strict_list(input, ctx)?;
            let s = max_spec(&list);
            class(Simple::Not(list.into()), s)
        }
        "is" | "matches" | "-webkit-any" | "-moz-any" => {
            let list = parse_forgiving_list(input, ctx);
            let s = max_spec(&list);
            class(Simple::Is(list.into()), s)
        }
        "where" => class(
            Simple::Is(parse_forgiving_list(input, ctx).into()),
            Spec::default(),
        ),
        "has" => {
            if ctx.in_has {
                return fail();
            }
            let inner = Ctx {
                nested: true,
                in_has: true,
                ..ctx
            };
            let list = input.parse_comma_separated(|i| {
                let lead = parse_leading_combinator(i).unwrap_or(Combinator::Descendant);
                let sel = parse_complex(i, inner)?;
                Ok(append_compound(
                    sel,
                    lead,
                    vec![Simple::HasAnchor],
                    Spec::default(),
                ))
            })?;
            let s = max_spec(&list);
            class(Simple::Has(list.into()), s)
        }
        "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
            let (a, b) = parse_nth(input)?;
            let of_type = name.ends_with("of-type");
            let mut spec = B;
            let of = if !of_type && input.try_parse(|i| i.expect_ident_matching("of")).is_ok() {
                let list = parse_strict_list(input, ctx)?;
                spec.add(max_spec(&list));
                Some(list.into_boxed_slice())
            } else {
                None
            };
            let from_end = name.contains("last");
            class(
                Simple::Nth(Box::new(Nth {
                    a,
                    b,
                    from_end,
                    of_type,
                    of,
                })),
                spec,
            )
        }
        "lang" => {
            let langs = input
                .parse_comma_separated(|i| Ok(i.expect_ident_or_string()?.to_ascii_lowercase()))?;
            // Only the first range is matched (multiple ranges are rare).
            class(Simple::Lang(langs[0].clone().into()), B)
        }
        "dir" => {
            let d = match &*input.expect_ident()?.to_ascii_lowercase() {
                "ltr" => Direction::Ltr,
                "rtl" => Direction::Rtl,
                _ => return fail(),
            };
            class(Simple::Dir(d), B)
        }
        "host" | "host-context" => {
            let list = parse_compound_arg(input, ctx)?;
            let mut s = B;
            s.add(max_spec(&list));
            let simple = if name == "host" {
                Simple::Host(Some(list))
            } else {
                Simple::HostContext(list.into())
            };
            class(simple, s)
        }
        "current" | "past" | "future" => {
            while input.next().is_ok() {}
            class(Simple::Never, B)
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
    /// `:scope` element (`querySelector`); `None` = the root element.
    pub scope: Option<NodeId>,
    /// `false`: `:visited` never matches and `:link` matches every link (what
    /// all non-color properties see, for privacy). `true`: real link state,
    /// used only to compute the colors of visited links.
    pub visited_mode: bool,
    /// What a closed `<details>` hides is matched as if it were shown
    /// (`:-internal-concealed`).
    pub reveals: bool,
    /// The element the innermost `:has()` is evaluated on.
    anchor: Cell<Option<NodeId>>,
    /// `(shadow root, host)` while matching a rule of that shadow tree: the
    /// host is the parent of the root's top-level elements, featureless
    /// (only compounds with `:host`/`:host-context()` match it) and has no
    /// ancestors or siblings. `None`: document-tree rules, where `:host`
    /// never matches.
    pub shadow: Cell<Option<(NodeId, NodeId)>>,
    /// Searches of `:has()` for a state so far, and the elements in each state
    /// once they are many.
    searches: Cell<u32>,
    states: OnceCell<Vec<Vec<NodeId>>>,
}

enum Res {
    Matched,
    NotMatched,
    /// No sibling can satisfy the rest: go on with the next ancestor.
    NotMatchedSiblings,
    /// No ancestor can satisfy the rest: stop backtracking.
    NotMatchedGlobally,
}

fn is_link(el: &ElementData) -> bool {
    el.link_href().is_some()
}

impl<'a> MatchCtx<'a> {
    pub fn new(doc: &'a Document, quirks: bool) -> MatchCtx<'a> {
        MatchCtx {
            doc,
            quirks,
            scope: None,
            visited_mode: false,
            reveals: false,
            anchor: Cell::new(None),
            shadow: Cell::new(None),
            searches: Cell::new(0),
            states: OnceCell::new(),
        }
    }

    /// The elements that may match `subject` when it asks for a state
    /// (`:has(:checked)`); `None`: all.
    fn in_state(&self, subject: &[Simple]) -> Option<&[NodeId]> {
        /// The lists pay off from here on.
        const MANY: u32 = 3;
        let bit = subject.iter().find_map(|s| match s {
            Simple::State(s) if s.bits().count_ones() == 1 => Some(s.bits().trailing_zeros()),
            _ => None,
        })?;
        let n = self.searches.get();
        if n < MANY {
            self.searches.set(n + 1);
            return None;
        }
        let states = self.states.get_or_init(|| {
            let mut states = vec![Vec::new(); ElementState::COUNT];
            for id in self.doc.ids() {
                let Some(el) = self.doc.element(id) else {
                    continue;
                };
                let mut bits = el.state.bits();
                while bits != 0 {
                    states[bits.trailing_zeros() as usize].push(id);
                    bits &= bits - 1;
                }
            }
            states
        });
        states.get(bit as usize).map(Vec::as_slice)
    }

    fn el(&self, id: NodeId) -> &ElementData {
        self.doc.element(id).expect("matching a non-element")
    }

    fn is_scope_host(&self, id: NodeId) -> bool {
        self.shadow.get().is_some_and(|(_, h)| h == id)
    }

    /// `f` with the shadow context cleared (compound arguments of `:host()`,
    /// `::slotted()` match in the element's own tree).
    pub fn unscoped<R>(&self, f: impl FnOnce() -> R) -> R {
        let prev = self.shadow.replace(None);
        let r = f();
        self.shadow.set(prev);
        r
    }

    fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        let p = self.doc.node(id).parent()?;
        if self.doc.node(p).is_element() {
            return (!self.is_scope_host(id)).then_some(p);
        }
        match self.shadow.get() {
            Some((root, host)) if root == p => Some(host),
            _ => None,
        }
    }

    fn prev_element(&self, id: NodeId) -> Option<NodeId> {
        if self.is_scope_host(id) {
            return None;
        }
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

    /// Does `sel` match element `el`? (The pseudo-element part, if any, is
    /// not checked here.)
    pub fn matches(&self, sel: &Selector, el: NodeId) -> bool {
        matches!(self.match_from(sel, 0, el), Res::Matched)
    }

    fn matches_any(&self, list: &[Selector], el: NodeId) -> bool {
        list.iter().any(|s| self.matches(s, el))
    }

    fn match_from(&self, sel: &Selector, mut i: usize, mut el: NodeId) -> Res {
        loop {
            if !self.match_compound(&sel.compounds[i], el) {
                return Res::NotMatched;
            }
            let Some(&comb) = sel.combinators.get(i) else {
                return Res::Matched;
            };
            i += 1;
            match comb {
                Combinator::Child => match self.parent_element(el) {
                    Some(p) => el = p,
                    None => return Res::NotMatchedGlobally,
                },
                Combinator::Descendant => {
                    let mut cur = self.parent_element(el);
                    while let Some(p) = cur {
                        match self.match_from(sel, i, p) {
                            Res::Matched => return Res::Matched,
                            Res::NotMatchedGlobally => return Res::NotMatchedGlobally,
                            Res::NotMatched | Res::NotMatchedSiblings => {}
                        }
                        cur = self.parent_element(p);
                    }
                    return Res::NotMatchedGlobally;
                }
                Combinator::NextSibling => match self.prev_element(el) {
                    Some(s) => el = s,
                    None => return Res::NotMatchedSiblings,
                },
                Combinator::SubsequentSibling => {
                    let mut cur = self.prev_element(el);
                    while let Some(s) = cur {
                        match self.match_from(sel, i, s) {
                            Res::NotMatched => {}
                            decided => return decided,
                        }
                        cur = self.prev_element(s);
                    }
                    return Res::NotMatchedSiblings;
                }
            }
        }
    }

    pub(crate) fn match_compound(&self, compound: &[Simple], el: NodeId) -> bool {
        if self.is_scope_host(el) && !compound.iter().any(mentions_host) {
            return false;
        }
        compound.iter().all(|s| self.match_simple(s, el))
    }

    /// [`Self::match_compound`] with every simple selector that mentions
    /// `:has()` (also inside `:not()`/`:is()`/`:nth-child(… of S)`/…)
    /// treated as matching. A superset of what the compound matched before
    /// and after a change inside its `:has()`: invalidation uses it to find
    /// the anchors a change can turn on or off.
    pub(crate) fn match_compound_relaxed(&self, compound: &[Simple], el: NodeId) -> bool {
        compound
            .iter()
            .all(|s| mentions_has(s) || self.match_simple(s, el))
    }

    fn eq_ident(&self, a: &str, b: &str) -> bool {
        if self.quirks {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }

    /// The document element, also of a script-created document (a fragment
    /// marked `#doc`: `DOMParser`, `createHTMLDocument`).
    pub fn is_root(&self, id: NodeId) -> bool {
        match self.doc.node(id).parent() {
            Some(NodeId::ROOT) => true,
            Some(p) => self
                .doc
                .element(p)
                .is_some_and(|e| e.name == "#document-fragment" && e.has_attr("#doc")),
            None => false,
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
            Simple::Class(c) if self.quirks => el.classes().any(|x| self.eq_ident(x, c)),
            Simple::Class(c) => el.attr("class").is_some_and(|list| has_token(list, c)),
            Simple::Attr(a) => match_attr(el, a),
            Simple::Root => self.is_root(id),
            Simple::Scope => match self.scope {
                Some(s) => s == id,
                None => self.doc.node(id).parent() == Some(NodeId::ROOT),
            },
            Simple::Empty => self.doc.holds_nothing(id),
            Simple::Link => {
                is_link(el) && !(self.visited_mode && el.state.contains(ElementState::VISITED))
            }
            Simple::Visited => {
                self.visited_mode && is_link(el) && el.state.contains(ElementState::VISITED)
            }
            Simple::AnyLink => is_link(el),
            Simple::State(f) => el.state.contains(*f),
            Simple::CustomState(name) => {
                el.state.contains(ElementState::CUSTOM_STATES)
                    && self.doc.custom_states(id).contains(name)
            }
            Simple::Enabled => {
                (is_form_control(el) || el.name == "::scroll-button")
                    && !el.state.contains(ElementState::DISABLED)
            }
            Simple::ReadWrite => self.is_read_write(el, id),
            Simple::ReadOnly => !self.is_read_write(el, id),
            Simple::Required => is_input_like(el) && el.has_attr("required"),
            Simple::Optional => is_input_like(el) && !el.has_attr("required"),
            Simple::Paused => {
                (el.is("video") || el.is("audio")) && !el.state.contains(ElementState::PLAYING)
            }
            Simple::Open => {
                (el.is("details") || el.is("dialog")) && el.has_attr("open")
                    || el.state.contains(ElementState::PICKER_OPEN)
            }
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
            Simple::Dir(d) => lumen_common::direction::directionality(self.doc, id) == *d,
            Simple::Nth(n) => self.match_nth(n, id),
            Simple::Not(list) => !self.matches_any(list, id),
            Simple::Is(list) => self.matches_any(list, id),
            Simple::Has(list) => self.match_has(list, id),
            Simple::HasAnchor => self.anchor.get() == Some(id),
            Simple::Concealed => !self.reveals,
            Simple::Defined => !el.name.contains('-') || el.state.contains(ElementState::DEFINED),
            Simple::Host(arg) => {
                self.is_scope_host(id)
                    && arg
                        .as_deref()
                        .is_none_or(|l| self.unscoped(|| self.matches_any(l, id)))
            }
            Simple::HostContext(list) => {
                self.is_scope_host(id)
                    && self.unscoped(|| {
                        std::iter::once(id)
                            .chain(self.doc.ancestors(id))
                            .filter(|&a| self.doc.node(a).is_element())
                            .any(|a| self.matches_any(list, a))
                    })
            }
            Simple::ViewTransitionType(types) => {
                el.state.contains(ElementState::VIEW_TRANSITION)
                    && types
                        .iter()
                        .any(|t| self.doc.view_transition_types.contains(t))
            }
            Simple::Never | Simple::Cue => false,
        }
    }

    fn match_has(&self, list: &[Selector], anchor: NodeId) -> bool {
        let prev = self.anchor.replace(Some(anchor));
        let found = list.iter().any(|rel| {
            let subject = &rel.compounds[0];
            let siblings = rel.combinators.last().is_some_and(|c| c.is_sibling());
            // (What matches has the anchor where it belongs.)
            let mut keys = Vec::new();
            if subject_keys(subject, &mut keys) {
                let node = self.doc.node(anchor);
                let scope = if siblings {
                    node.parent()
                } else {
                    Some(anchor)
                };
                let mut found = false;
                self.doc
                    .find_elements(scope.unwrap_or(anchor), &keys, |d, _| {
                        found = self.matches(rel, d);
                        !found
                    });
                return found;
            }
            if let Some(list) = self.in_state(subject) {
                return list.iter().any(|&d| self.matches(rel, d));
            }
            if siblings {
                let mut cur = self.next_element(anchor);
                while let Some(s) = cur {
                    if self.matches(rel, s)
                        || self
                            .doc
                            .descendants(s)
                            .any(|d| self.doc.node(d).is_element() && self.matches(rel, d))
                    {
                        return true;
                    }
                    cur = self.next_element(s);
                }
                false
            } else {
                self.doc
                    .descendants(anchor)
                    .any(|d| self.doc.node(d).is_element() && self.matches(rel, d))
            }
        });
        self.anchor.set(prev);
        found
    }

    fn is_read_write(&self, el: &ElementData, id: NodeId) -> bool {
        if el.state.contains(ElementState::READ_WRITE) || is_form_control(el) {
            return el.state.contains(ElementState::READ_WRITE);
        }
        let host = |n| {
            let v = self.doc.element(n)?.attr("contenteditable")?;
            Some(!v.eq_ignore_ascii_case("false"))
        };
        std::iter::once(id)
            .chain(self.doc.ancestors(id))
            .find_map(host)
            .unwrap_or(false)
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
        || el.state.contains(ElementState::FORM_ASSOCIATED)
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

/// Whether ASCII-whitespace-separated `list` contains `token` (a substring
/// splitting the list for every class selector tested).
fn has_token(list: &str, token: &str) -> bool {
    let (list, token) = (list.as_bytes(), token.as_bytes());
    if token.is_empty() {
        return false;
    }
    // Compares at word starts only: building a substring searcher costs more
    // than the short lists it would search.
    let mut word = 0;
    while list.len() - word >= token.len() {
        let end = word + token.len();
        if list[word..end] == *token && list.get(end).is_none_or(u8::is_ascii_whitespace) {
            // An (escaped) space in the selector matches no class.
            return !token.iter().any(u8::is_ascii_whitespace);
        }
        match list[word..].iter().position(u8::is_ascii_whitespace) {
            Some(space) => word += space + 1,
            None => break,
        }
    }
    false
}

fn match_attr(el: &ElementData, a: &AttrSel) -> bool {
    let value = el
        .attrs
        .iter()
        .find(|x| x.name.eq_ignore_ascii_case(&a.name))
        .map(|x| x.value.as_str());
    attr_value_matches(el, a, value)
}

/// Whether attribute selector `a` matches `el` when its attribute has
/// `value` (`None`: absent); `el` decides the default case sensitivity.
pub(crate) fn attr_value_matches(el: &ElementData, a: &AttrSel, value: Option<&str>) -> bool {
    let Some(v) = value else {
        return false;
    };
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

/// Adds what an element that matches the compound has at least one of: its id,
/// class, type or attribute selector outside `:not()`, the best to look up; else
/// those of an `:is()`'s alternatives (CSS nesting's `&`). `false`: nothing.
pub(crate) fn subject_keys<'a>(compound: &'a [Simple], keys: &mut Vec<ElementKey<'a>>) -> bool {
    let best = (compound.iter())
        .filter_map(|s| match s {
            Simple::Id(v) => Some((3, ElementKey::Id(v))),
            Simple::Class(c) => Some((2, ElementKey::Class(c))),
            Simple::Tag { lower, .. } => Some((1, ElementKey::Tag(lower))),
            Simple::Attr(a) => Some((0, ElementKey::Attribute(&a.name))),
            _ => None,
        })
        .max_by_key(|&(rank, _)| rank);
    if let Some((_, key)) = best {
        keys.push(key);
        return true;
    }
    compound.iter().any(|s| {
        let Simple::Is(list) = s else { return false };
        let before = keys.len();
        let all = (list.iter()).all(|alt| subject_keys(&alt.compounds[0], keys));
        if !all {
            keys.truncate(before);
        }
        all
    })
}

impl Selector {
    /// The subject compound can match a shadow host (`:host`, `:host()`,
    /// `:host-context()`): only those selectors of a shadow tree's rules
    /// apply to its host.
    pub fn subject_has_host(&self) -> bool {
        self.compounds[0].iter().any(mentions_host)
    }

    /// The subject matches nothing but a shadow host: `:host` is not just one
    /// of the alternatives of an `:is()`.
    pub fn subject_is_host(&self) -> bool {
        (self.compounds[0].iter()).any(|s| matches!(s, Simple::Host(_) | Simple::HostContext(_)))
    }

    /// True if the selector can never match (e.g. an unsupported
    /// pseudo-element or state).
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
        assert_eq!(spec("a:hover"), (0, 1, 1));
        assert_eq!(spec("div:has(> #a, .b)"), (1, 0, 1));
    }

    #[test]
    fn class_tokens_are_whole_words() {
        let list = " foo-bar foo\tbaz\nfoobar  é ";
        for yes in ["foo-bar", "foo", "baz", "foobar", "é"] {
            assert!(has_token(list, yes), "{yes}");
        }
        for no in [
            "", "bar", "fo", "oo", "az", "foobarx", "foo-", "foo\tbaz", " foo", "é ",
        ] {
            assert!(!has_token(list, no), "{no:?}");
        }
        assert!(has_token("a", "a") && !has_token("", "a") && !has_token("a", "a b"));
    }

    #[test]
    fn pseudo_elements() {
        let p = |s: &str| parse_selector_list(&mut Parser::new(s)).map(|l| l[0].pseudo);
        assert_eq!(p("p::before").ok(), Some(Some(PseudoElement::Before)));
        assert_eq!(p("p:after").ok(), Some(Some(PseudoElement::After)));
        assert_eq!(p("li::marker").ok(), Some(Some(PseudoElement::Marker)));
        assert_eq!(p("p").ok(), Some(None));
        assert!(p("p::before span").is_err());
        assert!(p(":is(p::before)").is_ok(), "forgiving list drops it");
        assert!(p(":not(p::before)").is_err());
        assert_eq!(p("::selection").ok(), Some(Some(PseudoElement::Selection)));
        assert_eq!(
            p("input::-webkit-input-placeholder").ok(),
            Some(Some(PseudoElement::Placeholder))
        );
        assert_eq!(
            p("input::placeholder").ok(),
            Some(Some(PseudoElement::Placeholder))
        );
        assert_eq!(
            p("::-webkit-scrollbar").ok(),
            Some(Some(PseudoElement::Scrollbar))
        );
        assert!(p("::-webkit-scrollbar-thumb").unwrap().is_none());
    }

    #[test]
    fn nesting() {
        let parent = parse_selector_list(&mut Parser::new(".a, #b")).unwrap();
        let nested = |s: &str| {
            let l = parse_nested_selector_list(&mut Parser::new(s), &parent, None).unwrap();
            let sp = Spec::unpack(l[0].specificity);
            (l[0].compounds.len(), (sp.a, sp.b, sp.c))
        };
        assert_eq!(nested("&:hover"), (1, (1, 1, 0)));
        assert_eq!(nested(".c"), (2, (1, 1, 0)));
        assert_eq!(nested("> p"), (2, (1, 0, 1)));
        assert_eq!(nested("p &"), (2, (1, 0, 1)));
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
            ":has()",
            ":has(:has(a))",
            ":dir(up)",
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
