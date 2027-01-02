//! Arbitrary substitution (CSS Values 5): `var()`, `env()`, `attr()`,
//! `if()` and custom functions (`--f()`), and the functions whose value
//! depends on the element: `sibling-index()`, `sibling-count()`, `random()`.
//!
//! All of them are replaced in the text of a declaration before it is
//! parsed for the element, so every property takes them. What they read of
//! the element goes through [`Host`], which notes the dependency.

use lumen_common::hash::KeyedMap as HashMap;
use std::cell::Cell;
use std::sync::Arc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, Token,
};

use crate::media::{MediaList, parse_media_list, parse_supports};
use crate::sheet::{QueryCondition, parse_style_query};
use crate::values::{PResult, fail, lower};

/// Put before text that came from an attribute: such text never names a
/// resource to load. (Comments mean nothing to the value's parser.)
pub(crate) const TAINT: &str = "/*attr*/";

/// Custom functions inside each other at most.
const MAX_DEPTH: u32 = 32;
/// Longest text a substitution may grow to.
const MAX_TEXT: usize = 1 << 20;
/// Substitutions and blocks inside each other at most, also by way of
/// custom properties and attributes (`attr(x type(*))` may say itself
/// again): all of them are on the stack.
const MAX_LEVELS: u32 = 400;
/// All of them for one value: functions that call functions double.
const MAX_STEPS: u32 = 1 << 16;

thread_local! {
    /// Levels open now, and steps since there was none.
    static WORK: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

/// One text being substituted ([`MAX_LEVELS`]).
struct Level;

impl Level {
    /// `None`: there are too many.
    fn enter() -> Option<Level> {
        let (levels, steps) = WORK.get();
        let steps = if levels == 0 { 0 } else { steps };
        (levels < MAX_LEVELS && steps < MAX_STEPS).then(|| {
            WORK.set((levels + 1, steps + 1));
            Level
        })
    }
}

impl Drop for Level {
    fn drop(&mut self) {
        let (levels, steps) = WORK.get();
        WORK.set((levels - 1, steps));
    }
}

/// What substitution asks of the element.
pub(crate) trait Host {
    fn attribute(&self, name: &str) -> Option<String>;
    /// The element's position among its siblings (from 1) and their count.
    fn siblings(&self) -> (u32, u32);
    fn media(&self, list: &MediaList) -> bool;
    /// `style()` against the element's own custom properties.
    fn style(&self, query: &QueryCondition, custom: &dyn Fn(&str) -> Option<Arc<str>>) -> bool;
    fn function(&self, name: &str) -> Option<&FunctionRule>;
    /// A number in `0..1`, the same for equal keys (of all elements with
    /// `shared`).
    fn random(&self, key: &str, shared: bool) -> f32;
}

/// One `@function` rule.
#[derive(Clone, Debug)]
pub(crate) struct FunctionRule {
    pub name: Arc<str>,
    pub media: Option<Arc<crate::sheet::MediaChain>>,
    pub params: Vec<Param>,
    /// `returns <type>`.
    pub returns: Option<Box<str>>,
    /// The declarations of its body, in order.
    pub body: Vec<Local>,
}

#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub name: Arc<str>,
    /// `None`: any value.
    pub syntax: Option<Box<str>>,
    pub default: Option<Arc<str>>,
}

/// One declaration in the body of a `@function` rule.
#[derive(Clone, Debug)]
pub(crate) struct Local {
    /// `--name` or `result`.
    pub name: Arc<str>,
    pub value: Arc<str>,
    /// The `@media` blocks around it (`@supports` ones that fail are not
    /// kept).
    pub media: Vec<Arc<MediaList>>,
}

/// Where a substitution takes place.
pub(crate) struct Env<'e> {
    custom: &'e mut dyn FnMut(&str) -> Option<Arc<str>>,
    host: Option<&'e dyn Host>,
    /// The property the value is for (`random()`).
    property: &'e str,
    /// `random()`s met so far.
    randoms: u32,
    depth: u32,
    /// Only the syntax counts: what is missing is empty, every branch is
    /// looked at.
    check: bool,
    /// Numeric functions of the element stay (in custom properties: they
    /// count where the property is used).
    keep_numbers: bool,
}

/// Whether `name` (lowercase) is an arbitrary substitution function.
fn is_arbitrary(name: &str) -> bool {
    matches!(name, "var" | "env" | "attr" | "if") || is_custom(name)
}

/// Whether `name` is that of a custom function.
fn is_custom(name: &str) -> bool {
    name.len() > 2 && name.starts_with("--")
}

/// Whether `name` (lowercase) is a function that is replaced here.
pub(crate) fn is_substitution(name: &str) -> bool {
    is_arbitrary(name) || is_elemental(name)
}

/// Numeric functions of the element: their place is checked when parsing.
fn is_elemental(name: &str) -> bool {
    matches!(name, "sibling-index" | "sibling-count" | "random")
}

/// How much of a text is known before it meets an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Contains {
    Nothing,
    /// Only numeric functions of the element.
    Numbers,
    Anything,
}

/// What of `text` is substituted.
pub(crate) fn contains(text: &str) -> Contains {
    fn scan(input: &mut Parser<'_>) -> PResult<Contains> {
        let mut found = Contains::Nothing;
        while let Ok(tok) = input.next().cloned() {
            match tok {
                Token::Function(name) => {
                    let name = lower(&name).into_owned();
                    if is_arbitrary(&name) {
                        found = Contains::Anything;
                    } else if is_elemental(&name) {
                        found = found.max(Contains::Numbers);
                    }
                    found = found.max(input.parse_nested_block(scan)?);
                }
                Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                    found = found.max(input.parse_nested_block(scan)?);
                }
                _ => {}
            }
        }
        Ok(found)
    }
    // (Most values have no function at all.)
    if !text.contains('(') {
        return Contains::Nothing;
    }
    scan(&mut Parser::new(text)).unwrap_or(Contains::Nothing)
}

/// An element nothing is known of.
struct Anyone;

impl Host for Anyone {
    fn attribute(&self, _: &str) -> Option<String> {
        None
    }
    fn siblings(&self) -> (u32, u32) {
        (1, 1)
    }
    fn media(&self, _: &MediaList) -> bool {
        false
    }
    fn style(&self, _: &QueryCondition, _: &dyn Fn(&str) -> Option<Arc<str>>) -> bool {
        false
    }
    fn function(&self, _: &str) -> Option<&FunctionRule> {
        None
    }
    fn random(&self, _: &str, _: bool) -> f32 {
        0.0
    }
}

/// `text`, whose only substitutions are numeric ones, with stand-ins of
/// their types: it parses if and only if the declaration is valid.
pub(crate) fn placeholder(text: &str) -> Option<String> {
    substitute_for(text, &mut |_| None, &Anyone, "")
}

/// Whether the substitution functions in `text` are written right.
pub(crate) fn well_formed(text: &str) -> bool {
    run(
        text,
        &mut Env {
            custom: &mut |_| None,
            host: Some(&Anyone),
            property: "",
            randoms: 0,
            depth: 0,
            check: true,
            keep_numbers: false,
        },
    )
    .is_some()
}

/// Replace `var()`/`env()` in `text`; `None` if a reference without
/// fallback is missing (invalid at computed-value time).
pub(crate) fn substitute(
    text: &str,
    custom: &mut dyn FnMut(&str) -> Option<Arc<str>>,
) -> Option<String> {
    run(
        text,
        &mut Env {
            custom,
            host: None,
            property: "",
            randoms: 0,
            depth: 0,
            check: false,
            keep_numbers: false,
        },
    )
}

/// [`substitute`] for `property` of an element.
pub(crate) fn substitute_for(
    text: &str,
    custom: &mut dyn FnMut(&str) -> Option<Arc<str>>,
    host: &dyn Host,
    property: &str,
) -> Option<String> {
    let mut env = Env {
        custom,
        host: Some(host),
        property,
        randoms: 0,
        depth: 0,
        check: false,
        keep_numbers: false,
    };
    let mut out = run(text, &mut env)?;
    // Numeric functions may have come from custom properties.
    if contains(&out) == Contains::Numbers {
        out = run(&out, &mut env)?;
    }
    (!loads_attribute(&out)).then_some(out)
}

/// [`substitute`] for the value of a custom property.
pub(crate) fn substitute_custom(
    text: &str,
    custom: &mut dyn FnMut(&str) -> Option<Arc<str>>,
    host: &dyn Host,
) -> Option<String> {
    run(
        text,
        &mut Env {
            custom,
            host: Some(host),
            property: "",
            randoms: 0,
            depth: 0,
            check: false,
            keep_numbers: true,
        },
    )
}

/// Whether `text` names a resource with the help of an attribute.
fn loads_attribute(text: &str) -> bool {
    if !text.contains(TAINT) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    ["url(", "src(", "image(", "image-set("]
        .iter()
        .any(|f| lower.contains(f))
}

fn run(text: &str, env: &mut Env<'_>) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16);
    into(&mut Parser::new(text), &mut out, env).ok()?;
    Some(out)
}

/// Environment variables every page has; on a desktop screen without
/// cutouts or an on-screen keyboard they are all `0px`.
fn is_zero_env(name: &str) -> bool {
    [
        "safe-area-inset-",
        "safe-area-max-inset-",
        "keyboard-inset-",
    ]
    .iter()
    .filter_map(|p| name.strip_prefix(p))
    .any(|side| {
        matches!(
            side,
            "top" | "right" | "bottom" | "left" | "width" | "height"
        )
    })
}

fn into(input: &mut Parser<'_>, out: &mut String, env: &mut Env<'_>) -> PResult<()> {
    // An empty comment keeps what a reference came to apart from its
    // neighbours (`var(--a)px` is not `1px`), where they could merge.
    fn part(out: &mut String, next: &str) {
        let apart = |c: char| c.is_ascii_whitespace() || "()[]{},/:;".contains(c);
        if !out.ends_with(apart) && !next.starts_with(apart) && !out.is_empty() {
            out.push_str("/**/");
        }
    }
    let Some(_level) = Level::enter() else {
        return fail();
    };
    let mut replaced = false;
    loop {
        let start = input.position();
        let tok = match input.next_including_whitespace_and_comments() {
            Ok(t) => t.clone(),
            Err(_) => return Ok(()),
        };
        if out.len() > MAX_TEXT {
            return fail();
        }
        if std::mem::take(&mut replaced) {
            part(out, input.slice_from(start));
        }
        let name = match &tok {
            Token::Function(name) => {
                let l = lower(name);
                let known = is_custom(&l)
                    || is_substitution(&l) && {
                        env.host.is_some() && !(env.keep_numbers && is_elemental(&l))
                            || matches!(&*l, "var" | "env")
                    };
                known.then(|| {
                    if is_custom(&l) {
                        name.to_string()
                    } else {
                        l.into_owned()
                    }
                })
            }
            _ => None,
        };
        match &tok {
            _ if name.is_some() => {
                let name = name.expect("checked");
                let piece = input.parse_nested_block(|i| replace(&name, i, env))?;
                let piece = match piece {
                    Some(piece) => piece,
                    None if env.check => String::new(),
                    None => return fail(),
                };
                part(out, piece.trim());
                out.push_str(piece.trim());
                replaced = true;
            }
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                out.push_str(input.slice_from(start));
                let close = match tok {
                    Token::SquareBracketBlock => "]",
                    Token::CurlyBracketBlock => "}",
                    _ => ")",
                };
                input.parse_nested_block(|i| into(i, out, env))?;
                out.push_str(close);
            }
            _ => out.push_str(input.slice_from(start)),
        }
    }
}

/// What the function `name` with the arguments `i` comes to; `None`: it is
/// invalid at computed-value time.
fn replace(name: &str, i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<Option<String>> {
    match name {
        "var" | "env" => {
            let refname = i.expect_ident()?.clone();
            if env.check && name == "var" && !refname.starts_with("--") {
                return fail();
            }
            let value = if name == "var" && refname.starts_with("--") {
                (env.custom)(&refname)
            } else if name == "env" && is_zero_env(&refname) {
                Some(Arc::from("0px"))
            } else {
                None
            };
            let value = value.map(|v| v.to_string());
            fallback(i, value, env)
        }
        "attr" => attribute(i, env),
        "if" => conditional(i, env),
        "sibling-index" | "sibling-count" => {
            i.expect_exhausted()?;
            Ok(env.host.map(|h| {
                let (index, count) = h.siblings();
                if name == "sibling-index" {
                    index
                } else {
                    count
                }
                .to_string()
            }))
        }
        "random" => random(i, env),
        _ => {
            let args = arguments(i, env)?;
            Ok(args.and_then(|args| call(name, args, env)))
        }
    }
}

/// `value`, or without one the fallback after a comma.
fn fallback(
    i: &mut Parser<'_>,
    value: Option<String>,
    env: &mut Env<'_>,
) -> PResult<Option<String>> {
    if i.try_parse(|i| i.expect_comma()).is_ok() {
        if value.is_some() {
            while i.next().is_ok() {}
            return Ok(value);
        }
        let mut fb = String::new();
        into(i, &mut fb, env)?;
        return Ok(Some(fb));
    }
    i.expect_exhausted()?;
    Ok(value)
}

/// `attr(<name> [type(<syntax>) | raw-string | number | <unit>]?, <fallback>?)`.
fn attribute(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<Option<String>> {
    let Some(host) = env.host else {
        return Ok(None);
    };
    // (A name in no namespace may be written `|name`.)
    let _ = i.try_parse(|i| i.expect_delim('|'));
    let name = i.expect_ident()?.to_string();
    let value = host.attribute(&name);
    let kind = i.try_parse(|i| -> PResult<Kind> {
        Ok(match i.next()?.clone() {
            Token::Ident(w) => match &*lower(&w) {
                "raw-string" => Kind::Raw,
                "number" => Kind::Unit(String::new()),
                unit if crate::values::is_unit(unit) => Kind::Unit(unit.to_owned()),
                _ => return fail(),
            },
            Token::Delim('%') => Kind::Unit("%".to_owned()),
            Token::Function(f) if f.eq_ignore_ascii_case("type") => {
                Kind::Syntax(i.parse_nested_block(|i| {
                    let start = i.position();
                    while i.next().is_ok() {}
                    let text = i.slice_from(start).trim();
                    Ok(text
                        .strip_prefix(['"', '\''])
                        .and_then(|t| t.strip_suffix(['"', '\'']))
                        .unwrap_or(text)
                        .to_owned())
                })?)
            }
            _ => return fail(),
        })
    });
    let kind = kind.unwrap_or(Kind::Raw);
    if let Kind::Syntax(s) = &kind
        && !is_syntax(s)
    {
        return fail();
    }
    let raw = matches!(kind, Kind::Raw);
    let found = match (kind, value) {
        (_, None) => None,
        (Kind::Raw, Some(v)) => Some(quoted(&v)),
        (Kind::Unit(unit), Some(v)) => {
            let v = v.trim();
            let mut p = Parser::new(v);
            let number = matches!(p.next(), Ok(Token::Number { .. })) && p.is_exhausted();
            number.then(|| format!("{v}{unit}"))
        }
        (Kind::Syntax(syntax), Some(v)) => {
            let v = run(&v, env);
            v.filter(|v| matches_syntax(v, &syntax))
        }
    };
    if found.is_none() && raw && i.is_exhausted() {
        // Without a type a missing attribute is the empty string.
        return Ok(Some(format!("{TAINT}\"\"")));
    }
    fallback(i, found.map(|v| format!("{TAINT}{v}")), env)
}

enum Kind {
    Raw,
    Unit(String),
    Syntax(String),
}

/// `text` as a CSS string.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii_control() => out.push_str(&format!("\\{:x} ", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `if([<condition> : <value>? ;]* <condition> : <value>? ;?)`.
fn conditional(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<Option<String>> {
    loop {
        i.skip_whitespace();
        if i.is_exhausted() {
            return Ok(None);
        }
        let holds = if i.try_parse(|i| i.expect_ident_matching("else")).is_ok() {
            true
        } else {
            condition(i, env)?
        };
        i.expect_colon()?;
        let start = i.position();
        // The value, up to the next `;`.
        let mut end = start;
        while let Ok(tok) = i.next_including_whitespace().cloned() {
            if matches!(tok, Token::Semicolon) {
                break;
            }
            skip_block(i, &tok)?;
            end = i.position();
        }
        if env.check {
            run(i.slice(start..end).trim(), env).ok_or_else(ParseError::unexpected_token)?;
            continue;
        }
        if holds {
            let text = i.slice(start..end).trim().to_owned();
            while let Ok(tok) = i.next().cloned() {
                skip_block(i, &tok)?;
            }
            return Ok(run(&text, env));
        }
    }
}

/// After a token that opens a block: past the block.
fn skip_block(i: &mut Parser<'_>, tok: &Token<'_>) -> PResult<()> {
    if matches!(
        tok,
        Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock
    ) {
        i.parse_nested_block(|i| -> PResult<()> {
            while i.next().is_ok() {}
            Ok(())
        })?;
    }
    Ok(())
}

/// `not <test> | <test> [and <test>]* | <test> [or <test>]*`.
fn condition(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<bool> {
    if i.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(!test(i, env)?);
    }
    let mut holds = test(i, env)?;
    let mut and: Option<bool> = None;
    loop {
        let word = i.try_parse(|i| -> PResult<bool> {
            match &*lower(i.expect_ident()?) {
                "and" => Ok(true),
                "or" => Ok(false),
                _ => fail(),
            }
        });
        let Ok(word) = word else { return Ok(holds) };
        if and.is_some_and(|a| a != word) {
            return fail();
        }
        and = Some(word);
        let next = test(i, env)?;
        holds = if word { holds && next } else { holds || next };
    }
}

fn test(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<bool> {
    let tok = i.next()?.clone();
    let name = match &tok {
        Token::ParenthesisBlock => return i.parse_nested_block(|i| condition(i, env)),
        Token::Function(name) => lower(name).into_owned(),
        _ => return fail(),
    };
    let text = i.parse_nested_block(|i| {
        let mut out = String::new();
        into(i, &mut out, env)?;
        Ok::<_, ParseError<()>>(out)
    })?;
    let Some(host) = env.host else {
        return Ok(false);
    };
    let text = text.trim();
    Ok(match name.as_str() {
        "media" => {
            // `media(print)` as well as `media(width > 1px)`.
            let whole = host.media(&parse_media_list(&mut Parser::new(text)));
            whole
                || !text.starts_with('(')
                    && host.media(&parse_media_list(&mut Parser::new(&format!("({text})"))))
        }
        "supports" => {
            parse_supports(&mut Parser::new(text))
                || parse_supports(&mut Parser::new(&format!("({text})")))
        }
        "style" => {
            let query = parse_style_query(&mut Parser::new(text))?;
            let custom = std::cell::RefCell::new(&mut *env.custom);
            host.style(&query, &|n| (custom.borrow_mut())(n))
        }
        _ => return fail(),
    })
}

/// The arguments of a custom function, substituted; `None` if one is
/// invalid.
fn arguments(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<Option<Vec<String>>> {
    let mut args = Vec::new();
    if i.is_exhausted() {
        return Ok(Some(args));
    }
    loop {
        let start = i.position();
        let mut end = start;
        let mut more = false;
        while let Ok(tok) = i.next_including_whitespace().cloned() {
            if matches!(tok, Token::Comma) {
                more = true;
                break;
            }
            skip_block(i, &tok)?;
            end = i.position();
        }
        let text = i.slice(start..end).trim();
        // `{…}` holds an argument with commas.
        let text = text
            .strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .unwrap_or(text)
            .to_owned();
        match run(&text, env) {
            Some(v) => args.push(v),
            None => return Ok(None),
        }
        if !more {
            return Ok(Some(args));
        }
    }
}

/// The result of custom function `name` with `args`.
fn call(name: &str, args: Vec<String>, env: &mut Env<'_>) -> Option<String> {
    let host = env.host?;
    let rule = host.function(name)?;
    if env.depth >= MAX_DEPTH || args.len() > rule.params.len() {
        return None;
    }
    let mut args = args.into_iter();
    // The parameters as they are seen in the body: `None` is invalid.
    let mut bound: HashMap<Arc<str>, Option<Arc<str>>> = HashMap::default();
    for param in &rule.params {
        let fits = |v: &String| param.syntax.as_deref().is_none_or(|s| matches_syntax(v, s));
        let given = args.next().filter(|v| !v.trim().is_empty());
        let value = given.filter(fits).or_else(|| {
            let default = param.default.as_ref()?;
            let mut own = |n: &str| match bound.get(n) {
                Some(v) => v.clone(),
                None => (env.custom)(n),
            };
            let v = run(
                default,
                &mut Env {
                    custom: &mut own,
                    host: env.host,
                    property: env.property,
                    randoms: 0,
                    depth: env.depth + 1,
                    check: false,
                    keep_numbers: env.keep_numbers,
                },
            )?;
            fits(&v).then_some(v)
        });
        bound.insert(param.name.clone(), value.map(Arc::from));
    }
    let shown = |l: &&Local| l.media.iter().all(|m| host.media(m));
    let result = rule
        .body
        .iter()
        .filter(shown)
        .rfind(|l| &*l.name == "result")?;
    let locals: HashMap<&str, &Arc<str>> = rule
        .body
        .iter()
        .filter(shown)
        .filter(|l| &*l.name != "result")
        .map(|l| (&*l.name, &l.value))
        .collect();
    let mut scope = Scope {
        bound,
        locals,
        open: Vec::new(),
        outer: env.custom,
        host,
        property: env.property,
        depth: env.depth + 1,
        keep_numbers: env.keep_numbers,
    };
    let out = scope.run(&result.value)?;
    let typed = rule
        .returns
        .as_deref()
        .is_none_or(|s| matches_syntax(&out, s));
    typed.then_some(out)
}

/// The body of a function while it is evaluated.
struct Scope<'s> {
    bound: HashMap<Arc<str>, Option<Arc<str>>>,
    locals: HashMap<&'s str, &'s Arc<str>>,
    /// Locals being resolved.
    open: Vec<String>,
    outer: &'s mut dyn FnMut(&str) -> Option<Arc<str>>,
    host: &'s dyn Host,
    property: &'s str,
    depth: u32,
    keep_numbers: bool,
}

impl Scope<'_> {
    fn run(&mut self, text: &str) -> Option<String> {
        let (host, property, depth) = (self.host, self.property, self.depth);
        let keep_numbers = self.keep_numbers;
        let mut custom = |n: &str| self.get(n);
        run(
            text,
            &mut Env {
                custom: &mut custom,
                host: Some(host),
                property,
                randoms: 0,
                depth,
                check: false,
                keep_numbers,
            },
        )
    }

    fn get(&mut self, name: &str) -> Option<Arc<str>> {
        let Some(&local) = self.locals.get(name) else {
            return match self.bound.get(name) {
                Some(v) => v.clone(),
                None => (self.outer)(name),
            };
        };
        if self.open.iter().any(|n| n == name) {
            return None;
        }
        self.open.push(name.to_owned());
        let local = Arc::clone(local);
        let value = self.run(&local);
        self.open.pop();
        value.map(Arc::from)
    }
}

/// `random([auto | <dashed-ident>]? [element-shared]? | fixed <number>,
/// <min>, <max>, <step>?)`.
fn random(i: &mut Parser<'_>, env: &mut Env<'_>) -> PResult<Option<String>> {
    let Some(host) = env.host else {
        return Ok(None);
    };
    env.randoms += 1;
    let mut key = format!("{} {}", env.property, env.randoms);
    let mut shared = false;
    let mut fixed = None;
    let given = i.try_parse(|i| -> PResult<()> {
        let mut any = false;
        while let Ok(word) = i.try_parse(|i| i.expect_ident_cloned()) {
            any = true;
            match &*lower(&word) {
                "auto" => {}
                "element-shared" => shared = true,
                "fixed" => {
                    fixed = Some(crate::values::parse_number(i)?);
                }
                w if w.starts_with("--") => key = word.to_string(),
                _ => return fail(),
            }
        }
        if !any {
            return fail();
        }
        i.expect_comma()?;
        Ok(())
    });
    let _ = given;
    let Some(args) = arguments(i, env)? else {
        return Ok(None);
    };
    let (min, max, step) = match args.as_slice() {
        [min, max] => (min, max, None),
        [min, max, step] => (min, max, Some(step)),
        _ => return fail(),
    };
    let r = match fixed {
        Some(v) if (0.0..=1.0).contains(&v) => v.min(0.999_999),
        Some(_) => return fail(),
        None => host.random(&key, shared),
    };
    Ok(Some(match step {
        None => format!("calc(({min}) + {r} * (max({min}, {max}) - ({min})))"),
        Some(step) => format!(
            "calc(({min}) + round(down, {r} * (round(down, max({min}, {max}) - ({min}), {step}) \
             + ({step})), {step}))"
        ),
    }))
}

/// The prelude of `@function`: `--name(<param>#?) [returns <type>]?`.
pub(crate) fn parse_function_prelude(input: &mut Parser<'_>) -> PResult<FunctionRule> {
    let name = match input.next()?.clone() {
        Token::Function(name) if is_custom(&name) => Arc::from(&*name),
        _ => return fail(),
    };
    let params = input.parse_nested_block(|i| {
        let mut params: Vec<Param> = Vec::new();
        while !i.is_exhausted() {
            let start = i.position();
            let (mut colon, mut end) = (None, start);
            while let Ok(tok) = i.next_including_whitespace().cloned() {
                match tok {
                    Token::Comma => break,
                    Token::Colon if colon.is_none() => colon = Some((end, i.position())),
                    _ => skip_block(i, &tok)?,
                }
                end = i.position();
            }
            let (head, default) = match colon {
                Some((before, after)) => (
                    i.slice(start..before),
                    Some(i.slice(after..end).trim().to_owned()),
                ),
                None => (i.slice(start..end), None),
            };
            let mut h = Parser::new(head);
            let name = h.expect_ident()?.clone();
            if !is_custom(&name) || params.iter().any(|p| *p.name == *name) {
                return fail();
            }
            let syntax = parse_type(&mut h)?;
            params.push(Param {
                name: Arc::from(&*name),
                syntax,
                default: default.map(Arc::from),
            });
        }
        Ok(params)
    })?;
    let returns = if input
        .try_parse(|i| i.expect_ident_matching("returns"))
        .is_ok()
    {
        parse_type(input)?
    } else {
        None
    };
    input.expect_exhausted()?;
    Ok(FunctionRule {
        name,
        media: None,
        params,
        returns,
        body: Vec::new(),
    })
}

/// The rest of `input` as a `<css-type>`: `<length>+` or `type(…)`.
fn parse_type(input: &mut Parser<'_>) -> PResult<Option<Box<str>>> {
    input.skip_whitespace();
    let start = input.position();
    while let Ok(tok) = input.next().cloned() {
        skip_block(input, &tok)?;
    }
    let text = input.slice_from(start).trim();
    if text.is_empty() {
        return Ok(None);
    }
    let inner = text
        .get(..5)
        .filter(|t| t.eq_ignore_ascii_case("type("))
        .and_then(|_| text[5..].strip_suffix(')'))
        .unwrap_or(text)
        .trim();
    if !is_syntax(inner) {
        return fail();
    }
    Ok((inner != "*").then(|| inner.into()))
}

/// The declarations of a `@function` rule's body.
pub(crate) fn parse_function_body(input: &mut Parser<'_>, media: &[Arc<MediaList>]) -> Vec<Local> {
    let mut body = Body {
        media: media.to_vec(),
        out: Vec::new(),
    };
    for _ in RuleBodyParser::new(input, &mut body) {}
    body.out
}

struct Body {
    media: Vec<Arc<MediaList>>,
    out: Vec<Local>,
}

enum BodyRule {
    Media(MediaList),
    Supports(bool),
}

impl<'i> DeclarationParser<'i> for Body {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        let name = if name.starts_with("--") {
            name.to_string()
        } else {
            lower(&name).into_owned()
        };
        if name != "result" && !is_custom(&name) {
            return fail();
        }
        let start = input.position();
        while input.next().is_ok() {}
        self.out.push(Local {
            name: name.into(),
            value: input.slice_from(start).trim().into(),
            media: self.media.clone(),
        });
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Body {
    type Prelude = BodyRule;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<BodyRule, ParseError<()>> {
        match &*lower(&name) {
            "media" => Ok(BodyRule::Media(parse_media_list(input))),
            "supports" => Ok(BodyRule::Supports(parse_supports(input))),
            _ => fail(),
        }
    }

    fn parse_block(
        &mut self,
        prelude: BodyRule,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let mut media = self.media.clone();
        match prelude {
            BodyRule::Media(list) => media.push(Arc::new(list)),
            BodyRule::Supports(true) => {}
            BodyRule::Supports(false) => {
                while input.next().is_ok() {}
                return Ok(());
            }
        }
        self.out.extend(parse_function_body(input, &media));
        Ok(())
    }
}

impl<'i> QualifiedRuleParser<'i> for Body {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for Body {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Whether `text` matches a `<syntax>`: `*`, or `|`-separated types and
/// keywords, each possibly a list (`+`, `#`).
pub(crate) fn matches_syntax(text: &str, syntax: &str) -> bool {
    let syntax = syntax.trim();
    if syntax == "*" {
        return true;
    }
    let text = text.replace(TAINT, "");
    syntax.split('|').any(|one| {
        let one = one.trim();
        let (one, list) = match (one.strip_suffix('+'), one.strip_suffix('#')) {
            (Some(o), _) => (o, Some(false)),
            (_, Some(o)) => (o, Some(true)),
            _ => (one, None),
        };
        let fits = |parts: &[&str]| match one.strip_prefix('<').and_then(|o| o.strip_suffix('>')) {
            Some("transform-list") => crate::other::is_transform_list(&parts.join(" ")),
            Some(name) => crate::other::is_type(name, parts),
            None => parts.len() == 1 && parts[0] == one,
        };
        let parts = crate::other::split(&text);
        match list {
            None => fits(&parts),
            Some(false) => !parts.is_empty() && parts.iter().all(|p| fits(&[p])),
            Some(true) => !parts.is_empty() && parts.split(|p| *p == ",").all(fits),
        }
    })
}

/// Whether `text` is a `<syntax>` that `attr(… type())` and `@function` take.
pub(crate) fn is_syntax(text: &str) -> bool {
    let text = text.trim();
    const TYPES: [&str; 17] = [
        "angle",
        "color",
        "custom-ident",
        "image",
        "integer",
        "length",
        "length-percentage",
        "number",
        "percentage",
        "resolution",
        "string",
        "time",
        "url",
        "transform-function",
        "transform-list",
        "dashed-ident",
        "position",
    ];
    text == "*"
        || !text.is_empty()
            && text.split('|').all(|one| {
                let one = one.trim();
                match one.strip_prefix('<') {
                    Some(o) => {
                        let o = o.strip_suffix(['+', '#']).unwrap_or(o);
                        o.strip_suffix('>').is_some_and(|n| TYPES.contains(&n))
                    }
                    None => crate::other::is_ident(one.strip_suffix(['+', '#']).unwrap_or(one)),
                }
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        functions: Vec<FunctionRule>,
    }

    impl Host for Fixed {
        fn attribute(&self, name: &str) -> Option<String> {
            match name {
                "data-w" => Some("12".into()),
                "data-c" => Some("red".into()),
                "data-q" => Some("a\"b".into()),
                "data-u" => Some("https://evil.test/?q".into()),
                _ => None,
            }
        }
        fn siblings(&self) -> (u32, u32) {
            (3, 7)
        }
        fn media(&self, list: &MediaList) -> bool {
            *list == crate::media::parse_media_str("screen")
        }
        fn style(&self, _: &QueryCondition, _: &dyn Fn(&str) -> Option<Arc<str>>) -> bool {
            true
        }
        fn function(&self, name: &str) -> Option<&FunctionRule> {
            self.functions.iter().find(|f| &*f.name == name)
        }
        fn random(&self, _: &str, _: bool) -> f32 {
            0.5
        }
    }

    fn sub(text: &str) -> Option<String> {
        let custom = |n: &str| (n == "--x").then(|| Arc::from("5px"));
        let host = Fixed {
            functions: vec![FunctionRule {
                name: "--twice".into(),
                media: None,
                params: vec![Param {
                    name: "--v".into(),
                    syntax: Some("<length>".into()),
                    default: Some("1px".into()),
                }],
                returns: None,
                body: vec![
                    Local {
                        name: "result".into(),
                        value: "calc(2 * var(--both))".into(),
                        media: Vec::new(),
                    },
                    Local {
                        name: "--both".into(),
                        value: "(var(--v) + var(--x))".into(),
                        media: Vec::new(),
                    },
                ],
            }],
        };
        substitute_for(text, &mut { custom }, &host, "width").map(|t| t.replace(TAINT, ""))
    }

    #[test]
    fn attributes_have_types_and_never_load() {
        assert_eq!(sub("attr(data-w px)").as_deref(), Some("12px"));
        assert_eq!(sub("attr(data-w type(<number>))").as_deref(), Some("12"));
        assert_eq!(
            sub("attr(data-w type(<length>), 3px)").as_deref(),
            Some("3px")
        );
        assert_eq!(sub("attr(data-c type(<color>))").as_deref(), Some("red"));
        assert_eq!(sub("attr(data-q)").as_deref(), Some("\"a\\\"b\""));
        assert_eq!(sub("attr(data-none px)"), None);
        assert_eq!(sub("image-set(attr(data-u) 1x)"), None);
    }

    #[test]
    fn conditions_choose_the_first_that_holds() {
        assert_eq!(
            sub("if(media(print): 1px; media(screen): 2px; else: 3px)").as_deref(),
            Some("2px")
        );
        assert_eq!(
            sub("if(not media(screen): 1px; else: var(--x))").as_deref(),
            Some("5px")
        );
        assert_eq!(sub("if(media(print): 1px)"), None);
    }

    #[test]
    fn functions_see_their_arguments_and_locals() {
        assert_eq!(
            sub("--twice(4px)").as_deref(),
            Some("calc(2 * (4px + 5px))")
        );
        assert_eq!(sub("--twice()").as_deref(), Some("calc(2 * (1px + 5px))"));
        assert_eq!(
            sub("--twice(red)").as_deref(),
            Some("calc(2 * (1px + 5px))"),
            "a value of another type is as good as none"
        );
        assert_eq!(sub("--none()"), None);
        assert_eq!(sub("--twice(1px, 2px)"), None);
    }

    #[test]
    fn numbers_of_the_element_keep_their_place() {
        assert_eq!(
            sub("calc(sibling-index() * 1px)").as_deref(),
            Some("calc(3 * 1px)")
        );
        assert_eq!(contains("calc(sibling-count() * 1px)"), Contains::Numbers);
        assert_eq!(
            contains("calc(var(--a) * sibling-count())"),
            Contains::Anything
        );
        assert_eq!(contains("rgb(1 2 3)"), Contains::Nothing);
    }

    #[test]
    fn syntaxes() {
        assert!(matches_syntax("1px 2px", "<length>+"));
        assert!(!matches_syntax("1px 2px", "<length>"));
        assert!(matches_syntax("1px, 2px", "<length>#"));
        assert!(matches_syntax("auto", "<length> | auto"));
        assert!(is_syntax("<length> | auto") && !is_syntax("<nothing>"));
    }
}
