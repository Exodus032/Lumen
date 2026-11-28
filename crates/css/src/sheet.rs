//! Stylesheet and declaration-list parsing on top of cssparser's rule
//! iterators: style rules, `@media`, `@supports`, `@import`, `@layer`.
//! Rules inside conditional blocks are flattened into one list; each keeps
//! the chain of `@media` lists it is nested in.

use std::any::Any;
use std::sync::Arc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
};
use lumen_common::Url;
use lumen_common::style::{MediaContext, StyleImport, StyleOrigin, Stylesheet};

use crate::media::{MediaList, parse_media_list, parse_supports};
use crate::properties::{
    ALL_PROPS, Prop, PropName, Unparsed, Value, ValueCtx, Wide, lookup, parse_value_text,
};
use crate::selectors::{Selector, parse_selector_list};
use crate::values::{PResult, fail, lower};

/// One longhand declaration.
#[derive(Clone, Debug)]
pub(crate) struct Decl {
    pub prop: Prop,
    pub important: bool,
    pub value: Value,
}

/// Value of a custom property declaration.
#[derive(Clone, Debug)]
pub(crate) enum CustomValue {
    Wide(Wide),
    /// Token text (trimmed), possibly containing `var()`.
    Tokens(Arc<str>),
}

/// A `--name: value` declaration.
#[derive(Clone, Debug)]
pub(crate) struct CustomDecl {
    /// Including the leading `--`; case-sensitive.
    pub name: Arc<str>,
    pub important: bool,
    pub value: CustomValue,
}

/// The declarations of one rule (or one `style` attribute), source order.
#[derive(Clone, Debug, Default)]
pub(crate) struct DeclBlock {
    pub decls: Vec<Decl>,
    pub customs: Vec<CustomDecl>,
}

impl DeclBlock {
    pub fn is_empty(&self) -> bool {
        self.decls.is_empty() && self.customs.is_empty()
    }

    pub fn push(&mut self, prop: Prop, value: Value) {
        self.decls.push(Decl {
            prop,
            important: false,
            value,
        });
    }
}

/// Nested `@media` conditions of a rule (innermost first).
#[derive(Debug)]
pub(crate) struct MediaChain {
    pub list: MediaList,
    pub parent: Option<Arc<MediaChain>>,
}

impl MediaChain {
    pub fn matches(&self, ctx: &MediaContext) -> bool {
        self.list.matches(ctx) && self.parent.as_ref().is_none_or(|p| p.matches(ctx))
    }
}

/// A style rule.
#[derive(Debug)]
pub(crate) struct StyleRule {
    pub selectors: Box<[Selector]>,
    pub block: Arc<DeclBlock>,
    pub media: Option<Arc<MediaChain>>,
}

/// A parsed stylesheet (the engine's [`Stylesheet`] implementation).
#[derive(Debug)]
pub(crate) struct Sheet {
    pub origin: StyleOrigin,
    pub rules: Vec<StyleRule>,
    pub imports: Vec<Url>,
}

impl Stylesheet for Sheet {
    fn origin(&self) -> StyleOrigin {
        self.origin
    }

    /// Import media lists are not recorded yet (P2-Style).
    fn imports(&self) -> Vec<StyleImport> {
        self.imports
            .iter()
            .map(|url| StyleImport {
                url: url.clone(),
                media: None,
            })
            .collect()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Parse a stylesheet. Never fails; invalid rules are dropped.
pub(crate) fn parse_sheet(css: &str, base: &Url, origin: StyleOrigin) -> Sheet {
    let mut rules = Vec::new();
    let mut imports = Vec::new();
    {
        let mut input = Parser::new(css);
        let mut p = SheetParser {
            base,
            rules: &mut rules,
            imports: &mut imports,
            media: None,
            seen_rule: false,
        };
        for _ in StyleSheetParser::new(&mut input, &mut p) {}
    }
    rules.shrink_to_fit();
    Sheet {
        origin,
        rules,
        imports,
    }
}

/// Parse a declaration list (e.g. a `style` attribute).
pub(crate) fn parse_declaration_list(text: &str, base: Option<&Url>) -> DeclBlock {
    let mut input = Parser::new(text);
    parse_block(&mut input, base)
}

fn parse_block(input: &mut Parser<'_>, base: Option<&Url>) -> DeclBlock {
    let mut p = DeclListParser {
        base,
        block: DeclBlock::default(),
    };
    for _ in RuleBodyParser::new(input, &mut p) {}
    p.block
}

/// Scan a declaration value: returns `(text, important, has_substitution)`.
fn scan_value<'i>(input: &mut Parser<'i>) -> PResult<(&'i str, bool, bool)> {
    let start = input.position();
    let mut end = start;
    let mut important = false;
    let mut has_var = false;
    loop {
        let before = input.position();
        let tok = match input.next_including_whitespace() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        match &tok {
            Token::WhiteSpace(_) => continue,
            Token::Delim('!') => {
                let imp = input.try_parse(|i| -> PResult<()> {
                    i.expect_ident_matching("important")?;
                    i.expect_exhausted()?;
                    Ok(())
                });
                if imp.is_ok() {
                    important = true;
                    end = before;
                    break;
                }
            }
            Token::Function(name) => {
                if matches!(&*lower(name), "var" | "env") {
                    has_var = true;
                }
                has_var |= input.parse_nested_block(nested_has_var)?;
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                has_var |= input.parse_nested_block(nested_has_var)?;
            }
            _ => {}
        }
        end = input.position();
    }
    Ok((input.slice(start..end).trim(), important, has_var))
}

fn nested_has_var(input: &mut Parser<'_>) -> PResult<bool> {
    let mut found = false;
    while let Ok(tok) = input.next() {
        match tok.clone() {
            Token::Function(name) => {
                if matches!(&*lower(&name), "var" | "env") {
                    found = true;
                }
                found |= input.parse_nested_block(nested_has_var)?;
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                found |= input.parse_nested_block(nested_has_var)?;
            }
            _ => {}
        }
    }
    Ok(found)
}

/// Parse one declaration's value for property `name` into `block`. Nothing
/// is added if the declaration is invalid.
pub(crate) fn parse_declaration(
    name: &str,
    input: &mut Parser<'_>,
    base: Option<&Url>,
    block: &mut DeclBlock,
) -> PResult<()> {
    let (text, important, has_var) = scan_value(input)?;
    if name.starts_with("--") {
        let value = match parse_wide_text(text) {
            Some(w) => CustomValue::Wide(w),
            None => CustomValue::Tokens(Arc::from(text)),
        };
        block.customs.push(CustomDecl {
            name: Arc::from(name),
            important,
            value,
        });
        return Ok(());
    }
    let lname = lower(name);
    if lname == "all" {
        let Some(w) = parse_wide_text(text) else {
            return fail();
        };
        for &p in ALL_PROPS {
            block.decls.push(Decl {
                prop: p,
                important,
                value: Value::Wide(w),
            });
        }
        return Ok(());
    }
    // Vendor-prefixed aliases of supported properties (`-webkit-flex`…).
    let unprefixed = ["-webkit-", "-moz-", "-ms-", "-o-"]
        .iter()
        .find_map(|p| lname.strip_prefix(p));
    let Some(prop) = lookup(&lname).or_else(|| unprefixed.and_then(lookup)) else {
        return fail();
    };
    if has_var {
        if text.is_empty() {
            return fail();
        }
        let (shorthand, longhands) = match prop {
            PropName::Long(p) => (None, vec![p]),
            PropName::Short(s) => (Some(s), s.longhands().to_vec()),
        };
        let un = Arc::new(Unparsed {
            text: text.into(),
            shorthand,
            base: base.cloned(),
        });
        for p in longhands {
            block.decls.push(Decl {
                prop: p,
                important,
                value: Value::Unparsed(un.clone()),
            });
        }
        return Ok(());
    }
    let expanded = parse_value_text(prop, text, &ValueCtx { base })?;
    for (p, value) in expanded {
        block.decls.push(Decl {
            prop: p,
            important,
            value,
        });
    }
    Ok(())
}
fn parse_wide_text(text: &str) -> Option<Wide> {
    let mut p = Parser::new(text);
    p.try_parse(crate::properties::parse_wide).ok()
}

struct DeclListParser<'a> {
    base: Option<&'a Url>,
    block: DeclBlock,
}

impl<'i> DeclarationParser<'i> for DeclListParser<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        parse_declaration(&name, input, self.base, &mut self.block)
    }
}

impl<'i> AtRuleParser<'i> for DeclListParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for DeclListParser<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for DeclListParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    /// Nested rules (CSS nesting) are consumed and dropped.
    fn parse_qualified(&self) -> bool {
        true
    }
}

struct SheetParser<'a> {
    base: &'a Url,
    rules: &'a mut Vec<StyleRule>,
    imports: &'a mut Vec<Url>,
    media: Option<Arc<MediaChain>>,
    /// A style rule or block at-rule was seen (later `@import`s are invalid).
    seen_rule: bool,
}

enum AtPrelude {
    Media(MediaList),
    Supports(bool),
    Import(Option<Url>),
    Layer,
}

impl SheetParser<'_> {
    fn parse_nested_rules(&mut self, input: &mut Parser<'_>, media: Option<Arc<MediaChain>>) {
        let mut nested = SheetParser {
            base: self.base,
            rules: self.rules,
            imports: self.imports,
            media,
            seen_rule: true,
        };
        for _ in StyleSheetParser::new(input, &mut nested) {}
    }
}

impl<'i> AtRuleParser<'i> for SheetParser<'_> {
    type Prelude = AtPrelude;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<AtPrelude, ParseError<()>> {
        match &*lower(&name) {
            "media" => Ok(AtPrelude::Media(parse_media_list(input))),
            "supports" => Ok(AtPrelude::Supports(parse_supports(input))),
            "import" if !self.seen_rule => {
                let url = input.expect_url_or_string()?;
                let url = self.base.join(url.trim()).ok();
                // Layer, supports() and media conditions are not modelled.
                while input.next().is_ok() {}
                Ok(AtPrelude::Import(url))
            }
            "layer" => {
                while input.next().is_ok() {}
                Ok(AtPrelude::Layer)
            }
            _ => fail(),
        }
    }

    fn rule_without_block(&mut self, prelude: AtPrelude, _start: &ParserState) -> Result<(), ()> {
        match prelude {
            AtPrelude::Import(url) => {
                self.imports.extend(url);
                Ok(())
            }
            AtPrelude::Layer => Ok(()),
            AtPrelude::Media(_) | AtPrelude::Supports(_) => Err(()),
        }
    }

    fn parse_block(
        &mut self,
        prelude: AtPrelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        self.seen_rule = true;
        match prelude {
            AtPrelude::Media(list) => {
                let chain = Arc::new(MediaChain {
                    list,
                    parent: self.media.clone(),
                });
                self.parse_nested_rules(input, Some(chain));
            }
            AtPrelude::Supports(true) | AtPrelude::Layer => {
                let media = self.media.clone();
                self.parse_nested_rules(input, media);
            }
            AtPrelude::Supports(false) => while input.next().is_ok() {},
            AtPrelude::Import(_) => return fail(),
        }
        Ok(())
    }
}

impl<'i> QualifiedRuleParser<'i> for SheetParser<'_> {
    type Prelude = Vec<Selector>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<Selector>, ParseError<()>> {
        parse_selector_list(input)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        self.seen_rule = true;
        let mut block = parse_block(input, Some(self.base));
        let selectors: Box<[Selector]> = selectors
            .into_iter()
            .filter(|s| !s.never_matches())
            .collect();
        if !block.is_empty() && !selectors.is_empty() {
            block.decls.shrink_to_fit();
            block.customs.shrink_to_fit();
            self.rules.push(StyleRule {
                selectors,
                block: Arc::new(block),
                media: self.media.clone(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(css: &str) -> Sheet {
        parse_sheet(
            css,
            &Url::parse("https://example.com/css/main.css").unwrap(),
            StyleOrigin::Author,
        )
    }

    #[test]
    fn rules_and_error_recovery() {
        let s = sheet(
            "a { color: red; bogus: 1; width: 10px } ;;; b { } c::before { color: red } d, e::after { color: blue }",
        );
        assert_eq!(
            s.rules.len(),
            2,
            "empty and pseudo-element-only rules dropped"
        );
        assert_eq!(s.rules[0].block.decls.len(), 2);
        assert_eq!(s.rules[1].selectors.len(), 1);
        let s = sheet("a { color: red !important; margin: 0 !IMPORTANT; color: blue ! important }");
        assert!(s.rules[0].block.decls.iter().all(|d| d.important));
        let s = sheet("a { color: red; } @unknown foo { a { color: blue } } b { color: green }");
        assert_eq!(s.rules.len(), 2);
        let s = sheet("a{color:red;&:hover{color:blue}width:1px}");
        assert_eq!(
            s.rules[0].block.decls.len(),
            2,
            "nested rule skipped, later decl kept"
        );
    }

    #[test]
    fn imports_and_conditionals() {
        let s = sheet(
            "@charset \"utf-8\"; @layer a, b; @import url(a.css); @import 'b.css' screen; a{color:red} @import 'late.css';",
        );
        let urls: Vec<_> = s.imports.iter().map(Url::as_str).collect();
        assert_eq!(
            urls,
            [
                "https://example.com/css/a.css",
                "https://example.com/css/b.css"
            ]
        );
        let s = sheet(
            "@media (max-width: 600px) { @media print { a { color: red } } b { color: red } } @supports (display: bogus) { c { color: red } } @supports (display: grid) { d { color: red } } @layer x { e { color: red } }",
        );
        assert_eq!(s.rules.len(), 4);
        assert!(s.rules[0].media.as_ref().unwrap().parent.is_some());
    }

    #[test]
    fn custom_and_var_declarations() {
        let b = parse_declaration_list(
            "--Main-Color: #f00 ; color: var(--Main-Color); margin: var(--m) 0; --e:;",
            None,
        );
        assert_eq!(b.customs.len(), 2);
        assert_eq!(&*b.customs[0].name, "--Main-Color");
        assert!(matches!(&b.customs[0].value, CustomValue::Tokens(t) if &**t == "#f00"));
        assert_eq!(b.decls.len(), 5, "color + 4 margin longhands");
        assert!(
            b.decls
                .iter()
                .all(|d| matches!(d.value, Value::Unparsed(_)))
        );
    }
}
