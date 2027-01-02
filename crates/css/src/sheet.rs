//! Stylesheet and declaration-list parsing on top of cssparser's rule
//! iterators: style rules (with CSS nesting), `@media`, `@supports`,
//! `@import` (with media/supports conditions), `@layer`. Rules inside
//! conditional blocks are flattened into one list; each keeps the chain of
//! `@media` lists it is nested in. Nested style rules become ordinary rules
//! whose `&` is `:is(<parent selectors>)`; declarations after a nested rule
//! form a new rule with the parent's selectors (CSS Nesting §3.2).

use std::any::Any;
use std::sync::Arc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
};
use lumen_common::Url;
use lumen_common::style::{
    ContainerSize, Display, FontFace, MediaContext, PseudoElement, StyleImport, StyleOrigin,
    Stylesheet,
};

use crate::customs::NameSet;
use crate::deps::Deps;
use crate::font_settings::FeatureValuesRule;
use crate::media::{MediaList, parse_media_list, parse_media_str, parse_supports};
use crate::properties::{
    ALL_PROPS, Prop, PropName, Unparsed, Value, ValueCtx, Wide, is_flow_relative, lookup,
    parse_value_text,
};
use crate::selectors::{
    Selector, exclude_scope_limits, parse_nested_selector_list, parse_scoped_selector_list,
    parse_selector_list,
};
use crate::values::{LenCtx, LenSpec, PResult, fail, len_from_dimension, lower};

/// One longhand declaration.
#[derive(Clone, Debug)]
pub(crate) struct Decl {
    pub prop: Prop,
    pub important: bool,
    /// Declared by a flow-relative name: `prop` is what it sets in
    /// horizontal left-to-right text ([`Prop::in_flow`]).
    pub flow: bool,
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
    /// Declarations of properties Lumen does not model.
    pub others: Vec<OtherDecl>,
    /// Some declaration is flow-relative ([`Decl::flow`]).
    pub flow: bool,
    /// `direction` or `writing-mode` is declared.
    pub sets_flow: bool,
}

/// A declaration of an unmodelled property ([`crate::other`]).
#[derive(Clone, Debug)]
pub(crate) struct OtherDecl {
    pub target: OtherTarget,
    pub important: bool,
    pub value: OtherValue,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OtherTarget {
    /// Index in [`crate::other::OTHERS`].
    One(u8),
    /// The unmodelled longhands the named shorthand resets.
    ResetBy(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) enum OtherValue {
    Wide(Wide),
    /// Canonical specified text and the base for its URLs.
    Text(Arc<str>, Option<Arc<Url>>),
    /// With `var()`: the value and the declared (maybe shorthand) name.
    Unparsed(Arc<Unparsed>, Box<str>),
}

impl DeclBlock {
    pub fn is_empty(&self) -> bool {
        self.decls.is_empty() && self.customs.is_empty() && self.others.is_empty()
    }

    pub fn push(&mut self, prop: Prop, value: Value) {
        self.sets_flow |= matches!(prop, Prop::Direction | Prop::WritingMode);
        self.decls.push(Decl {
            prop,
            important: false,
            flow: false,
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
    /// Full `@layer` path of the rule (`a.b`); `None` = unlayered.
    pub layer: Option<Arc<str>>,
    /// `@container` gates the rule must satisfy (all of them, each against
    /// its own query container).
    pub container: Vec<Arc<ContainerQuery>>,
    /// The block declares `content` (only such pseudo-element rules can
    /// generate `::before`/`::after` boxes).
    pub has_content: bool,
    /// The inherited custom properties and grid line names the block's
    /// values depend on.
    pub reads: NameSet,
    /// Inside `@starting-style`: only for the style an element has before
    /// its first one.
    pub starting: bool,
}

/// A parsed stylesheet (the engine's [`Stylesheet`] implementation).
#[derive(Debug)]
pub(crate) struct Sheet {
    pub origin: StyleOrigin,
    pub rules: Vec<StyleRule>,
    pub imports: Vec<StyleImport>,
    /// Sheet-level conditions (`media` attribute, `@import` media); all
    /// must match for the sheet to apply.
    pub media: Vec<MediaList>,
    /// Invalidation map, built once at parse time.
    pub deps: Deps,
    /// `@font-face` rules (also those in conditional blocks).
    pub font_faces: Vec<FontFace>,
    /// Every layer declared by `@layer` statements and blocks, in composed
    /// form and first-appearance order (a declared-empty layer still orders
    /// the document's layers). Imported sheets are prefixed when merged.
    pub layer_decls: Vec<Box<str>>,
    /// `@keyframes` rules (also those in conditional blocks), in order.
    pub keyframes: Vec<Arc<crate::keyframes::Keyframes>>,
    /// `@position-try` rules, in order.
    pub tries: Vec<PositionTryRule>,
    /// `@font-feature-values` rules, in order.
    pub feature_values: Vec<Arc<FeatureValuesRule>>,
    /// `@property` registrations, in order.
    pub properties: Vec<PropertyRule>,
    /// `@page` rules without a page selector (also in conditional
    /// blocks), in order.
    pub pages: Vec<PageRule>,
    pub extras: Extras,
}

/// Rules few sheets have.
#[derive(Clone, Debug, Default)]
pub(crate) struct Extras {
    /// `@function` rules, in order.
    pub functions: Vec<Arc<crate::subst::FunctionRule>>,
    /// `@view-transition` rules, in order.
    pub view_transitions: Vec<ViewTransitionRule>,
    /// Rules with `::cue`, in order.
    pub cues: Vec<CueRule>,
}

/// A rule for the cues of a video, whose document parses it again.
#[derive(Clone, Debug)]
pub(crate) struct CueRule {
    pub selectors: Arc<str>,
    pub block: Arc<str>,
    pub media: Option<Arc<MediaChain>>,
}

/// `@view-transition { navigation; types }`.
#[derive(Clone, Debug)]
pub(crate) struct ViewTransitionRule {
    pub media: Option<Arc<MediaChain>>,
    /// `navigation: auto`.
    pub auto: bool,
    pub types: Vec<Box<str>>,
}

/// `@position-try <name> { … }`.
#[derive(Clone, Debug)]
pub(crate) struct PositionTryRule {
    pub name: Arc<str>,
    pub media: Option<Arc<MediaChain>>,
    pub block: Arc<DeclBlock>,
}

/// A length in an `@page` rule: px, or a percentage of the page width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PageLen {
    Px(f32),
    Percent(f32),
}

/// `@page { size; margin }` (only these descriptors are modelled).
#[derive(Clone, Debug, Default)]
pub(crate) struct PageRule {
    pub media: Option<Arc<MediaChain>>,
    /// `size: <width> <height>` in px (`auto` and invalid values: `None`).
    pub size: Option<(f32, f32)>,
    /// `landscape` / `portrait` in `size` (with or without a page size).
    pub landscape: Option<bool>,
    /// `margin-top/right/bottom/left`.
    pub margins: [Option<PageLen>; 4],
}

/// A registered custom property (`@property` or `CSS.registerProperty`).
#[derive(Clone, Debug)]
pub(crate) struct PropertyRule {
    pub name: Arc<str>,
    /// `initial-value` as written (`None`: the guaranteed-invalid value).
    pub initial: Option<Arc<str>>,
    pub inherits: bool,
    pub syntax: RegSyntax,
}

/// The `syntax` of a registered custom property, as far as it changes the
/// computed value: typed lengths and numbers compute (`calc(1em / 16)` →
/// `1px`, so descendants inherit the length, not the expression); every
/// other syntax keeps its tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegSyntax {
    Tokens,
    Length,
    LengthPercentage,
    Number,
    Integer,
    Percentage,
    Angle,
    Color,
}

impl RegSyntax {
    fn parse(syntax: &str) -> RegSyntax {
        match syntax.trim().to_ascii_lowercase().as_str() {
            "<length>" => RegSyntax::Length,
            "<length-percentage>" => RegSyntax::LengthPercentage,
            "<number>" => RegSyntax::Number,
            "<integer>" => RegSyntax::Integer,
            "<percentage>" => RegSyntax::Percentage,
            "<angle>" => RegSyntax::Angle,
            "<color>" => RegSyntax::Color,
            _ => RegSyntax::Tokens,
        }
    }
}

impl Sheet {
    /// Whether the sheet-level media conditions match.
    pub fn applies(&self, ctx: &MediaContext) -> bool {
        self.media.iter().all(|m| m.matches(ctx))
    }
}

impl Stylesheet for Sheet {
    fn origin(&self) -> StyleOrigin {
        self.origin
    }

    fn imports(&self) -> Vec<StyleImport> {
        self.imports.clone()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn font_faces(&self) -> &[FontFace] {
        &self.font_faces
    }

    fn cue_rules(&self, media: &MediaContext) -> Vec<(Arc<str>, Arc<str>)> {
        if self.extras.cues.is_empty() || !self.applies(media) {
            return Vec::new();
        }
        let applies = |r: &&CueRule| r.media.as_ref().is_none_or(|m| m.matches(media));
        let rules = self.extras.cues.iter().filter(applies);
        rules
            .map(|r| (r.selectors.clone(), r.block.clone()))
            .collect()
    }

    fn view_transition(&self, media: &MediaContext) -> Option<(bool, Vec<Box<str>>)> {
        if self.extras.view_transitions.is_empty() || !self.applies(media) {
            return None;
        }
        let applies = |r: &&ViewTransitionRule| r.media.as_ref().is_none_or(|m| m.matches(media));
        let rule = self.extras.view_transitions.iter().rfind(applies)?;
        Some((rule.auto, rule.types.clone()))
    }

    fn prefixed_layers(&self, prefix: &str) -> Option<Arc<dyn Stylesheet>> {
        let nest = |l: &str| format!("{prefix}.{l}");
        let rules: Vec<StyleRule> = self
            .rules
            .iter()
            .map(|r| StyleRule {
                selectors: r.selectors.clone(),
                block: r.block.clone(),
                media: r.media.clone(),
                layer: Some(Arc::from(match &r.layer {
                    Some(l) => nest(l),
                    None => prefix.to_owned(),
                })),
                container: r.container.clone(),
                has_content: r.has_content,
                reads: r.reads,
                starting: r.starting,
            })
            .collect();
        let imports: Vec<StyleImport> = self
            .imports
            .iter()
            .map(|i| StyleImport {
                url: i.url.clone(),
                media: i.media.clone(),
                layer: Some(match &i.layer {
                    Some(l) => nest(l).into_boxed_str(),
                    None => prefix.into(),
                }),
            })
            .collect();
        let layer_decls: Vec<Box<str>> = self
            .layer_decls
            .iter()
            .map(|d| nest(d).into_boxed_str())
            .collect();
        let deps = Deps::build(&rules);
        Some(Arc::new(Sheet {
            origin: self.origin,
            rules,
            imports,
            media: self.media.clone(),
            deps,
            font_faces: self.font_faces.clone(),
            layer_decls,
            keyframes: self.keyframes.clone(),
            tries: self.tries.clone(),
            feature_values: self.feature_values.clone(),
            properties: self.properties.clone(),
            pages: self.pages.clone(),
            extras: self.extras.clone(),
        }))
    }

    fn with_media(&self, media: &[&str]) -> Option<Arc<dyn Stylesheet>> {
        let rules: Vec<StyleRule> = self
            .rules
            .iter()
            .map(|r| StyleRule {
                selectors: r.selectors.clone(),
                block: r.block.clone(),
                media: r.media.clone(),
                layer: r.layer.clone(),
                container: r.container.clone(),
                has_content: r.has_content,
                reads: r.reads,
                starting: r.starting,
            })
            .collect();
        let deps = Deps::build(&rules);
        Some(Arc::new(Sheet {
            origin: self.origin,
            rules,
            imports: self.imports.clone(),
            media: media.iter().map(|m| parse_media_str(m)).collect(),
            deps,
            font_faces: self.font_faces.clone(),
            layer_decls: self.layer_decls.clone(),
            keyframes: self.keyframes.clone(),
            tries: self.tries.clone(),
            feature_values: self.feature_values.clone(),
            properties: self.properties.clone(),
            pages: self.pages.clone(),
            extras: self.extras.clone(),
        }))
    }
}

/// Parse a stylesheet. Never fails; invalid rules are dropped. `media`:
/// sheet-level media query lists (all must match). `quirks`: the owning
/// document is in quirks mode (unitless lengths in declaration blocks are
/// pixels).
pub(crate) fn parse_sheet(
    css: &str,
    base: &Url,
    origin: StyleOrigin,
    media: &[&str],
    quirks: bool,
) -> Sheet {
    let mut rules = Vec::new();
    let mut imports = Vec::new();
    let mut font_faces = Vec::new();
    let mut keyframes = Vec::new();
    let mut tries = Vec::new();
    let mut feature_values = Vec::new();
    let mut properties = Vec::new();
    let mut pages = Vec::new();
    let mut extras = Extras::default();
    let mut layer_decls: Vec<Box<str>> = Vec::new();
    let mut anon = 0u32;
    {
        let mut input = Parser::new(css);
        let mut p = SheetParser {
            base,
            rules: &mut rules,
            imports: &mut imports,
            font_faces: &mut font_faces,
            keyframes: &mut keyframes,
            tries: &mut tries,
            feature_values: &mut feature_values,
            properties: &mut properties,
            pages: &mut pages,
            extras: &mut extras,
            media: None,
            layer: None,
            containers: Vec::new(),
            layer_decls: &mut layer_decls,
            anon: &mut anon,
            seen_rule: false,
            quirks,
            scope: None,
            starting: false,
        };
        for _ in StyleSheetParser::new(&mut input, &mut p) {}
    }
    rules.shrink_to_fit();
    font_faces.shrink_to_fit();
    layer_decls.shrink_to_fit();
    let deps = Deps::build(&rules);
    Sheet {
        origin,
        rules,
        imports,
        media: media.iter().map(|m| parse_media_str(m)).collect(),
        deps,
        font_faces,
        layer_decls,
        keyframes,
        tries,
        feature_values,
        properties,
        pages,
        extras,
    }
}

/// Parse a declaration list (e.g. a `style` attribute); `quirks`: the
/// document is in quirks mode (unitless lengths are pixels).
pub(crate) fn parse_declaration_list(text: &str, base: Option<&Url>, quirks: bool) -> DeclBlock {
    let mut input = Parser::new(text);
    let mut p = DeclListParser {
        base,
        quirks,
        block: DeclBlock::default(),
    };
    for _ in RuleBodyParser::new(&mut input, &mut p) {}
    p.block
}

/// Scan a declaration value: returns `(text, important, has_substitution)`.
pub(crate) fn scan_value<'i>(input: &mut Parser<'i>) -> PResult<(&'i str, bool, bool)> {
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
                if crate::subst::is_substitution(&lower(name)) {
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
                if crate::subst::is_substitution(&lower(&name)) {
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
    if has_var && !crate::subst::well_formed(text) {
        return fail();
    }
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
        // `all` excludes `direction` and `unicode-bidi`.
        for &p in ALL_PROPS
            .iter()
            .filter(|p| !matches!(p, Prop::Direction | Prop::UnicodeBidi))
        {
            block.decls.push(Decl {
                prop: p,
                important,
                flow: false,
                value: Value::Wide(w),
            });
        }
        block.others.push(OtherDecl {
            target: OtherTarget::ResetBy("all"),
            important,
            value: OtherValue::Wide(w),
        });
        return Ok(());
    }
    let name = crate::cssom::alias(&lname);
    let has_var = has_var && substituted(name, text)?;
    let Some(prop) = lookup(name) else {
        return parse_other(name, text, important, has_var, base, block);
    };
    let text = &*legacy_value(name, text);
    let flow = is_flow_relative(name)
        || matches!(prop, PropName::Long(Prop::Float | Prop::Clear))
            && text
                .get(..6)
                .is_some_and(|t| t.eq_ignore_ascii_case("inline"));
    block.flow |= flow;
    block.sets_flow |= matches!(prop, PropName::Long(Prop::Direction | Prop::WritingMode));
    if let PropName::Short(_) = prop
        && !crate::other::reset_by(name).is_empty()
    {
        parse_partly_modelled(name, text, important, has_var, block, base)?;
    }
    let expanded = if has_var {
        if text.is_empty() {
            return fail();
        }
        None
    } else {
        let parse = || parse_value_text(prop, text, &ValueCtx { base });
        let (expanded, relative) = crate::values::relative_numbers(parse);
        let expanded = expanded?;
        relative.is_none().then_some(expanded)
    };
    let Some(expanded) = expanded else {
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
                flow,
                value: Value::Unparsed(un.clone()),
            });
        }
        return Ok(());
    };
    for (p, value) in expanded {
        block.decls.push(Decl {
            prop: p,
            important,
            flow,
            value,
        });
    }
    Ok(())
}

/// Whether `text`, which has substitution functions, can only be parsed for
/// an element. Fails where a numeric function stands in the wrong place.
pub(crate) fn substituted(name: &str, text: &str) -> PResult<bool> {
    match crate::subst::contains(text) {
        crate::subst::Contains::Nothing => Ok(false),
        crate::subst::Contains::Numbers => {
            let known = crate::subst::placeholder(text)
                .and_then(|t| crate::media::declaration_valid(name, &t));
            if known == Some(true) {
                Ok(true)
            } else {
                fail()
            }
        }
        // `content: attr(x)` is a part of the property's own grammar.
        crate::subst::Contains::Anything => Ok(name != "content"
            || crate::properties::parse_value_text(
                PropName::Long(Prop::Content),
                text,
                &ValueCtx { base: None },
            )
            .is_err()),
    }
}

/// `page-break-*: always` is `break-*: page`.
pub(crate) fn legacy_value<'t>(name: &str, text: &'t str) -> std::borrow::Cow<'t, str> {
    if name.starts_with("page-break-") && text.eq_ignore_ascii_case("always") {
        "page".into()
    } else {
        text.into()
    }
}

/// A shorthand that also sets or resets longhands Lumen does not model
/// (`background` and `background-attachment`).
fn parse_partly_modelled(
    name: &str,
    text: &str,
    important: bool,
    has_var: bool,
    block: &mut DeclBlock,
    base: Option<&Url>,
) -> PResult<()> {
    let Some(sh) = crate::cssom::shorthand(name) else {
        return fail();
    };
    block.others.push(OtherDecl {
        target: OtherTarget::ResetBy(sh.name),
        important,
        value: OtherValue::Wide(parse_wide_text(text).unwrap_or(Wide::Initial)),
    });
    if has_var {
        // (Only what is written out: most values just have a color.)
        const SAID: [&str; 12] = [
            "fixed",
            "local",
            "-box",
            "luminance",
            "alpha",
            "add",
            "subtract",
            "intersect",
            "exclude",
            "paused",
            "allow-discrete",
            "url(",
        ];
        let lower = text.to_ascii_lowercase();
        if SAID.iter().any(|word| lower.contains(word)) {
            let un = Arc::new(Unparsed {
                text: text.into(),
                shorthand: None,
                base: base.cloned(),
            });
            for i in sh.longhands.iter().filter_map(|l| crate::other::find(l)) {
                block.others.push(OtherDecl {
                    target: OtherTarget::One(i),
                    important,
                    value: OtherValue::Unparsed(un.clone(), sh.name.into()),
                });
            }
        }
        return Ok(());
    }
    if parse_wide_text(text).is_some() {
        return Ok(());
    }
    // A value the declaration-block model does not know only resets them.
    let Some(values) = crate::cssom::expand_shorthand(sh, text) else {
        return Ok(());
    };
    for (l, mut v) in sh.longhands.iter().zip(values) {
        if v.contains(crate::cssom::IMPLICIT) {
            // Said for some layers only: the others have the initial value.
            let said = |part: &&str| !part.contains(crate::cssom::IMPLICIT);
            if !crate::cssom_value::split_top(&v, ',').iter().any(said) {
                continue;
            }
            v = v.replace(crate::cssom::IMPLICIT, "");
        }
        if let Some(i) = crate::other::find(l)
            && !crate::cssom::RESET_VALUES.contains(&v.as_str())
            && crate::other::valid(i, &v)
        {
            block.others.push(OtherDecl {
                target: OtherTarget::One(i),
                important,
                value: OtherValue::Text(v.into(), base.map(|b| Arc::new(b.clone()))),
            });
        }
    }
    Ok(())
}

/// A declaration of a property (or shorthand) Lumen does not model.
fn parse_other(
    name: &str,
    text: &str,
    important: bool,
    has_var: bool,
    base: Option<&Url>,
    block: &mut DeclBlock,
) -> PResult<()> {
    let sh = crate::cssom::shorthand(name);
    let targets: Vec<u8> = match sh {
        Some(sh) => sh
            .longhands
            .iter()
            .filter_map(|l| crate::other::find(l))
            .collect(),
        None => crate::other::find(name).into_iter().collect(),
    };
    if targets.is_empty() || text.is_empty() {
        return fail();
    }
    let mut push = |i: u8, value: OtherValue| {
        block.others.push(OtherDecl {
            target: OtherTarget::One(i),
            important,
            value,
        });
    };
    if let Some(w) = parse_wide_text(text) {
        for i in targets {
            push(i, OtherValue::Wide(w));
        }
        return Ok(());
    }
    if has_var {
        let un = Arc::new(Unparsed {
            text: text.into(),
            shorthand: None,
            base: base.cloned(),
        });
        for i in targets {
            push(i, OtherValue::Unparsed(un.clone(), name.into()));
        }
        return Ok(());
    }
    let base = base.map(|b| Arc::new(b.clone()));
    for (longhand, text) in other_values(name, text).map_or_else(fail, Ok)? {
        if let Some(i) = crate::other::find(longhand) {
            push(i, OtherValue::Text(text.into(), base.clone()));
        }
    }
    Ok(())
}

/// The canonical longhand values `name: text` sets for an unmodelled
/// property or shorthand; `None` when invalid.
pub(crate) fn other_values(name: &str, text: &str) -> Option<Vec<(&'static str, String)>> {
    if let Some(i) = crate::other::find(name) {
        return crate::other::valid(i, text).then(|| {
            let name = crate::other::OTHERS[usize::from(i)].name;
            vec![(name, crate::cssom_value::canon(name, text))]
        });
    }
    let sh = crate::cssom::shorthand(name)?;
    let values = crate::cssom::expand_shorthand(sh, text)?;
    let mut out = Vec::with_capacity(values.len());
    for (&l, v) in sh.longhands.iter().zip(values) {
        let v = v.replace(crate::cssom::IMPLICIT, "");
        match crate::other::find(l) {
            Some(i) if !crate::other::valid(i, &v) => return None,
            _ => out.push((l, v)),
        }
    }
    Some(out)
}

fn parse_wide_text(text: &str) -> Option<Wide> {
    let mut p = Parser::new(text);
    p.try_parse(crate::properties::parse_wide).ok()
}

/// [`parse_declaration`], retried with the quirks-mode unitless-length
/// quirk when `quirks`: an invalid value gets bare numbers as pixels for the
/// properties the quirk covers (Quirks Mode §3.2).
fn parse_declaration_quirky(
    name: &str,
    input: &mut Parser<'_>,
    base: Option<&Url>,
    quirks: bool,
    block: &mut DeclBlock,
) -> PResult<()> {
    if !quirks {
        return parse_declaration(name, input, base, block);
    }
    let start = input.state();
    let (decls, customs, others) = (block.decls.len(), block.customs.len(), block.others.len());
    if parse_declaration(name, input, base, block).is_ok() {
        return Ok(());
    }
    block.decls.truncate(decls);
    block.customs.truncate(customs);
    block.others.truncate(others);
    input.reset(&start);
    let (text, important, _) = scan_value(input)?;
    let Some(fixed) = quirky_lengths(name, text) else {
        return fail();
    };
    let decl = if important {
        format!("{name}: {fixed} !important")
    } else {
        format!("{name}: {fixed}")
    };
    let parsed = parse_declaration_list(&decl, base, false);
    if parsed.is_empty() {
        return fail();
    }
    block.decls.extend(parsed.decls);
    block.customs.extend(parsed.customs);
    block.others.extend(parsed.others);
    Ok(())
}

/// Declarations of a `style` attribute (nested rules are not allowed there
/// and are skipped).
struct DeclListParser<'a> {
    base: Option<&'a Url>,
    quirks: bool,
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
        parse_declaration_quirky(&name, input, self.base, self.quirks, &mut self.block)
    }
}

/// `text` with its bare numbers as pixels when `name` is one of the
/// properties the unitless length quirk covers; `None` otherwise.
pub(crate) fn quirky_lengths(name: &str, text: &str) -> Option<String> {
    const QUIRKY: &[&str] = &[
        "background-position",
        "border-spacing",
        "border-top-width",
        "border-right-width",
        "border-bottom-width",
        "border-left-width",
        "border-width",
        "bottom",
        "clip",
        "font-size",
        "height",
        "left",
        "letter-spacing",
        "margin",
        "margin-top",
        "margin-right",
        "margin-bottom",
        "margin-left",
        "max-height",
        "max-width",
        "min-height",
        "min-width",
        "padding",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
        "right",
        "text-indent",
        "top",
        "vertical-align",
        "width",
        "word-spacing",
    ];
    let name = name.to_ascii_lowercase();
    if !QUIRKY.contains(&name.as_str()) {
        return None;
    }
    let mut out = String::new();
    let mut changed = false;
    for word in text.split_ascii_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if word.parse::<f32>().is_ok_and(|v| v != 0.0) {
            out.push_str("px");
            changed = true;
        }
    }
    changed.then_some(out)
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

    fn parse_qualified(&self) -> bool {
        true
    }
}

struct SheetParser<'a> {
    base: &'a Url,
    rules: &'a mut Vec<StyleRule>,
    imports: &'a mut Vec<StyleImport>,
    font_faces: &'a mut Vec<FontFace>,
    keyframes: &'a mut Vec<Arc<crate::keyframes::Keyframes>>,
    tries: &'a mut Vec<PositionTryRule>,
    feature_values: &'a mut Vec<Arc<FeatureValuesRule>>,
    properties: &'a mut Vec<PropertyRule>,
    pages: &'a mut Vec<PageRule>,
    extras: &'a mut Extras,
    media: Option<Arc<MediaChain>>,
    /// Current `@layer` path (outermost blocks included).
    layer: Option<Arc<str>>,
    /// Enclosing `@container` conditions for the rules being parsed.
    containers: Vec<Arc<ContainerQuery>>,
    /// All declared layers of the sheet, first appearance order.
    layer_decls: &'a mut Vec<Box<str>>,
    /// Next anonymous `@layer` number (`#1`, `#2`, …).
    anon: &'a mut u32,
    /// A style rule or block at-rule was seen (later `@import`s are invalid).
    seen_rule: bool,
    /// The document is in quirks mode (unitless lengths are pixels).
    quirks: bool,
    /// The enclosing `@scope` rule.
    scope: Option<Arc<ScopeSpec>>,
    /// Inside `@starting-style`.
    starting: bool,
}

/// `@scope (<roots>) to (<limits>)`.
pub(crate) struct ScopeSpec {
    /// The root list as one `:where(…)` selector (scoping adds no
    /// specificity).
    pub roots: Vec<Selector>,
    /// Scoping limits (empty: none), relative to the roots.
    pub limits: Vec<Selector>,
}

enum AtPrelude {
    Media(MediaList),
    Supports(bool),
    /// `None` when its `supports()` condition fails.
    Import(Option<StyleImport>),
    /// The prelude text of `@layer`: a (dotted) name or the layer list for
    /// a statement; empty = anonymous block.
    Layer(Box<str>),
    Container(ContainerQuery),
    FontFace,
    /// `@keyframes <name>`.
    Keyframes(Box<str>),
    /// `@position-try <dashed-ident>`.
    PositionTry(Arc<str>),
    /// `@font-feature-values <families>`.
    FeatureValues(Vec<Box<str>>),
    /// `@property <custom-property-name>`.
    Property(Arc<str>),
    /// `@scope (<root>) [to (<limit>)]`.
    Scope(ScopeSpec),
    /// `@starting-style`.
    Starting,
    /// `@page` (`false`: with a page selector such as `:first`, ignored).
    Page(bool),
    Function(crate::subst::FunctionRule),
    /// `@view-transition`.
    ViewTransition,
}

/// Preludes of the conditional/grouping at-rules shared by top-level and
/// nested parsing.
fn parse_group_prelude(name: &str, input: &mut Parser<'_>) -> PResult<AtPrelude> {
    match name {
        "media" => Ok(AtPrelude::Media(parse_media_list(input))),
        "supports" => Ok(AtPrelude::Supports(parse_supports(input))),
        "layer" => {
            let start = input.position();
            while input.next().is_ok() {}
            Ok(AtPrelude::Layer(input.slice_from(start).trim().into()))
        }
        "container" => Ok(AtPrelude::Container(parse_container_prelude(input)?)),
        "starting-style" => {
            input.expect_exhausted()?;
            Ok(AtPrelude::Starting)
        }
        _ => fail(),
    }
}

/// `@import <url> [layer | layer(…)]? [supports(…)]? <media-query-list>?`.
fn parse_import(input: &mut Parser<'_>, base: &Url) -> PResult<AtPrelude> {
    let url = input.expect_url_or_string()?;
    let url = base.join(url.trim()).ok();
    let _ = input.try_parse(|i| i.expect_ident_matching("layer"));
    let import_layer: Option<Box<str>> = input
        .try_parse(|i| -> PResult<String> {
            i.expect_function_matching("layer")?;
            i.parse_nested_block(|i| {
                let start = i.position();
                while i.next().is_ok() {}
                Ok(i.slice_from(start).trim().to_owned())
            })
        })
        .ok()
        .filter(|s| !s.is_empty())
        .map(String::into_boxed_str);
    let supported = input
        .try_parse(|i| -> PResult<bool> {
            i.expect_function_matching("supports")?;
            i.parse_nested_block(|i| {
                // `supports(display: grid)` or `supports(<condition>)`.
                let start = i.position();
                while i.next().is_ok() {}
                let text = i.slice_from(start);
                let cond = if text.trim_start().starts_with('(')
                    || text.contains(" and ")
                    || text.contains(" or ")
                    || text.trim_start().starts_with("not ")
                {
                    text.to_owned()
                } else {
                    format!("({text})")
                };
                Ok(parse_supports(&mut Parser::new(&cond)))
            })
        })
        .unwrap_or(true);
    let start = input.position();
    while input.next().is_ok() {}
    let media = input.slice_from(start).trim();
    let import = url.filter(|_| supported).map(|url| StyleImport {
        url,
        media: (!media.is_empty()).then(|| media.to_owned()),
        layer: import_layer,
    });
    Ok(AtPrelude::Import(import))
}

/// One `@container` query: an optional container name and a condition.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContainerQuery {
    /// The queried container must have this `container-name` (`None` = the
    /// nearest query container).
    pub name: Option<Arc<str>>,
    pub condition: QueryCondition,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum QueryCondition {
    Feature(QueryFeature),
    And(Vec<QueryCondition>),
    Or(Vec<QueryCondition>),
    Not(Box<QueryCondition>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum QueryFeature {
    /// A size feature (`width`, `height`, `inline-size`, `block-size`,
    /// `aspect-ratio`) with 0+ comparisons (empty = boolean "non-zero").
    Size {
        axis: SizeAxis,
        comparisons: Vec<Comparison>,
    },
    Orientation(Orientation),
    /// `style(--a > 10px)`, `style(1 < --a <= 3)`: values or custom
    /// properties compared in a chain.
    StyleRange {
        first: Arc<str>,
        rest: Vec<(CompareOp, Arc<str>)>,
    },
    /// `scroll-state(<feature>[: <value>]?)`.
    ScrollState {
        feature: ScrollFeature,
        /// The bits any of which must be set.
        sides: u16,
    },
    /// `style(--name)` or `style(--name: value)`.
    Style {
        name: Arc<str>,
        value: Option<Arc<str>>,
    },
    /// Valid syntax this engine cannot answer: never matches, negated or
    /// not.
    Unknown,
}

/// What `scroll-state()` asks of its container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollFeature {
    Stuck,
    Snapped,
    Scrollable,
    Scrolled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SizeAxis {
    Width,
    Height,
    InlineSize,
    BlockSize,
    AspectRatio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orientation {
    Portrait,
    Landscape,
}

/// A comparison already rewritten as `feature <op> value`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Comparison {
    pub op: CompareOp,
    pub value: QueryValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompareOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum QueryValue {
    Len(LenSpec),
    Num(f32),
}

/// What a container query is answered from.
pub(crate) struct QueryContext<'a> {
    /// The queried container's size (`None`: not measured yet, or no size
    /// container).
    pub size: Option<ContainerSize>,
    /// A custom property of the queried container.
    pub custom: &'a dyn Fn(&str) -> Option<Arc<str>>,
    pub media: &'a MediaContext,
    pub root_font: f32,
}

impl ContainerQuery {
    /// Whether the condition holds.
    pub(crate) fn matches(&self, ctx: &QueryContext<'_>) -> bool {
        self.condition.matches(ctx) == Some(true)
    }

    /// The condition asks for the container's size.
    pub(crate) fn needs_size(&self) -> bool {
        self.condition
            .any(&|f| matches!(f, QueryFeature::Size { .. } | QueryFeature::Orientation(_)))
    }

    /// The condition asks for custom properties of the container.
    pub(crate) fn needs_style(&self) -> bool {
        self.condition.any(&|f| {
            matches!(
                f,
                QueryFeature::Style { .. } | QueryFeature::StyleRange { .. }
            )
        })
    }

    /// The condition asks how the container is scrolled.
    pub(crate) fn needs_scroll(&self) -> bool {
        self.condition
            .any(&|f| matches!(f, QueryFeature::ScrollState { .. }))
    }
}

impl QueryCondition {
    fn any(&self, f: &dyn Fn(&QueryFeature) -> bool) -> bool {
        match self {
            QueryCondition::Feature(q) => f(q),
            QueryCondition::And(list) | QueryCondition::Or(list) => list.iter().any(|c| c.any(f)),
            QueryCondition::Not(c) => c.any(f),
        }
    }

    /// `None` = unknown (Kleene logic, CSS Conditional 5).
    pub(crate) fn matches(&self, ctx: &QueryContext<'_>) -> Option<bool> {
        match self {
            QueryCondition::Feature(f) => f.matches(ctx),
            QueryCondition::And(list) => {
                let all: Vec<_> = list.iter().map(|c| c.matches(ctx)).collect();
                if all.contains(&Some(false)) {
                    Some(false)
                } else {
                    (!all.contains(&None)).then_some(true)
                }
            }
            QueryCondition::Or(list) => {
                let all: Vec<_> = list.iter().map(|c| c.matches(ctx)).collect();
                if all.contains(&Some(true)) {
                    Some(true)
                } else {
                    (!all.contains(&None)).then_some(false)
                }
            }
            QueryCondition::Not(c) => c.matches(ctx).map(|m| !m),
        }
    }
}

impl QueryFeature {
    fn matches(&self, ctx: &QueryContext<'_>) -> Option<bool> {
        Some(match self {
            QueryFeature::Unknown => return None,
            QueryFeature::Style { name, value } => {
                let own = (ctx.custom)(name);
                match value {
                    // Set to something else than its initial value.
                    None => own.is_some(),
                    Some(v) => {
                        let same = |a: &str| crate::cssom_value::canon_generic(a);
                        own.is_some_and(|o| same(&o) == same(v))
                    }
                }
            }
            QueryFeature::StyleRange { first, rest } => {
                let mut left = measured(first, ctx)?;
                for (op, right) in rest {
                    let right = measured(right, ctx)?;
                    if left.0 != right.0 || !op.holds(left.1, right.1) {
                        return Some(false);
                    }
                    left = right;
                }
                true
            }
            QueryFeature::ScrollState { feature, sides } => {
                let state = ctx.size?.scroll;
                state.of(*feature as usize) & sides != 0
            }
            QueryFeature::Orientation(o) => {
                let size = ctx.size?;
                (*o == Orientation::Landscape) == (size.width >= size.height)
            }
            QueryFeature::Size { axis, comparisons } => {
                let size = ctx.size?;
                let v = match axis {
                    SizeAxis::Width | SizeAxis::InlineSize => size.width,
                    SizeAxis::Height | SizeAxis::BlockSize => size.height,
                    SizeAxis::AspectRatio => {
                        if size.height > 0.0 {
                            size.width / size.height
                        } else {
                            0.0
                        }
                    }
                };
                if comparisons.is_empty() {
                    return Some(v > 0.0);
                }
                comparisons.iter().all(|c| {
                    let rhs = match &c.value {
                        QueryValue::Num(n) => *n,
                        QueryValue::Len(l) => l.px(&query_len_ctx(ctx.media, ctx.root_font), 0.0),
                    };
                    c.op.holds(v, rhs)
                })
            }
        })
    }
}

impl CompareOp {
    fn holds(self, a: f32, b: f32) -> bool {
        match self {
            CompareOp::Lt => a < b,
            CompareOp::Le => a <= b,
            CompareOp::Gt => a > b,
            CompareOp::Ge => a >= b,
            CompareOp::Eq => (a - b).abs() < 1e-4,
        }
    }
}

/// The number one side of a style range stands for, with its type.
fn measured(side: &str, ctx: &QueryContext<'_>) -> Option<(u8, f32)> {
    let text = if side.starts_with("--") {
        (ctx.custom)(side)?.to_string()
    } else {
        crate::subst::substitute(side, &mut |n| (ctx.custom)(n))?
    };
    let whole = |f: &dyn Fn(&mut Parser<'_>) -> PResult<f32>| {
        Parser::new(&text).parse_entirely(|i| f(i)).ok()
    };
    if let Some(n) = whole(&|i| crate::values::parse_number(i)) {
        return Some((0, n));
    }
    let length = Parser::new(&text)
        .parse_entirely(|i| crate::values::parse_length(i, crate::values::L))
        .ok();
    if let Some(l) = length {
        return Some((1, l.px(&query_len_ctx(ctx.media, ctx.root_font), 0.0)));
    }
    if let Some(p) = text.trim().strip_suffix('%').and_then(|p| p.parse().ok()) {
        return Some((2, p));
    }
    if let Some(a) = whole(&|i| crate::values::parse_angle(i)) {
        return Some((3, a));
    }
    whole(&|i| crate::values::parse_time(i)).map(|t| (4, t))
}

fn query_len_ctx(media: &MediaContext, root_font: f32) -> LenCtx {
    LenCtx {
        em: root_font,
        rem: root_font,
        ex: root_font * 0.5,
        ch: root_font * 0.5,
        cap: root_font * 0.7,
        vw: media.viewport.width,
        vh: media.viewport.height,
        // Query conditions have no containing query container of their own:
        // `cq` units fall back to the viewport.
        cqw: media.viewport.width,
        cqh: media.viewport.height,
        lh: root_font * 1.2,
        rlh: root_font * 1.2,
    }
}

/// `@container [<name>]? <condition>`.
pub(crate) fn parse_container_prelude(input: &mut Parser<'_>) -> PResult<ContainerQuery> {
    let state = input.state();
    let name = if let Ok(id) =
        input.try_parse(|i| Ok::<_, ParseError<()>>(i.expect_ident()?.to_string()))
    {
        if id.eq_ignore_ascii_case("not") {
            input.reset(&state);
            None
        } else {
            Some(Arc::from(id.as_str()))
        }
    } else {
        None
    };
    let condition = parse_query_condition(input)?;
    Ok(ContainerQuery { name, condition })
}

fn parse_query_condition(input: &mut Parser<'_>) -> PResult<QueryCondition> {
    let mut cond = parse_query_in_parens(input)?;
    loop {
        if input.try_parse(|i| i.expect_ident_matching("and")).is_ok() {
            let rhs = parse_query_in_parens(input)?;
            cond = match cond {
                QueryCondition::And(mut list) => {
                    list.push(rhs);
                    QueryCondition::And(list)
                }
                other => QueryCondition::And(vec![other, rhs]),
            };
        } else if input.try_parse(|i| i.expect_ident_matching("or")).is_ok() {
            let rhs = parse_query_in_parens(input)?;
            cond = match cond {
                QueryCondition::Or(mut list) => {
                    list.push(rhs);
                    QueryCondition::Or(list)
                }
                other => QueryCondition::Or(vec![other, rhs]),
            };
        } else {
            return Ok(cond);
        }
    }
}

fn parse_query_in_parens(input: &mut Parser<'_>) -> PResult<QueryCondition> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(QueryCondition::Not(Box::new(parse_query_in_parens(input)?)));
    }
    if let Ok(name) = input.try_parse(|i| -> PResult<String> {
        match i.next()? {
            Token::Function(name) => Ok(name.to_ascii_lowercase()),
            _ => fail(),
        }
    }) {
        let feature = input.parse_nested_block(|i| {
            let text = {
                let start = i.position();
                while i.next().is_ok() {}
                i.slice_from(start).trim().to_owned()
            };
            Ok::<_, ParseError<()>>(match name.as_str() {
                "style" => parse_style_query(&mut Parser::new(&text)),
                "scroll-state" => parse_scroll_query(&mut Parser::new(&text)),
                _ => Ok(QueryCondition::Feature(QueryFeature::Unknown)),
            })
        })?;
        return feature;
    }
    input.expect_parenthesis_block()?;
    input.parse_nested_block(|i| {
        if let Ok(cond) = i.try_parse(parse_query_condition) {
            return Ok(cond);
        }
        parse_query_feature(i).map(QueryCondition::Feature)
    })
}

/// Inside `scroll-state(…)`: features combined with `not`, `and` and `or`.
fn parse_scroll_query(input: &mut Parser<'_>) -> PResult<QueryCondition> {
    fn part(input: &mut Parser<'_>) -> PResult<QueryCondition> {
        if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
            return Ok(QueryCondition::Not(Box::new(part(input)?)));
        }
        input.expect_parenthesis_block()?;
        input.parse_nested_block(parse_scroll_query)
    }
    use lumen_common::style::ScrollBits as S;
    let state = input.state();
    let feature = match ident_word(input).as_deref() {
        Ok("stuck") => Some(ScrollFeature::Stuck),
        Ok("snapped") => Some(ScrollFeature::Snapped),
        Ok("scrollable") => Some(ScrollFeature::Scrollable),
        Ok("scrolled") => Some(ScrollFeature::Scrolled),
        _ => None,
    };
    if let Some(feature) = feature {
        let any = QueryCondition::Feature(QueryFeature::ScrollState {
            feature,
            sides: S::ALL,
        });
        if input.is_exhausted() {
            return Ok(any);
        }
        input.expect_colon()?;
        let word = ident_word(input)?;
        input.expect_exhausted()?;
        let snap = feature == ScrollFeature::Snapped;
        let sides = match word.as_str() {
            "none" => return Ok(QueryCondition::Not(Box::new(any))),
            "x" | "inline" => S::LEFT | S::RIGHT,
            "y" | "block" => S::TOP | S::BOTTOM,
            "both" if snap => {
                let one =
                    |sides| QueryCondition::Feature(QueryFeature::ScrollState { feature, sides });
                return Ok(QueryCondition::And(vec![
                    one(S::LEFT | S::RIGHT),
                    one(S::TOP | S::BOTTOM),
                ]));
            }
            _ if snap => return fail(),
            "top" | "block-start" => S::TOP,
            "right" | "inline-end" => S::RIGHT,
            "bottom" | "block-end" => S::BOTTOM,
            "left" | "inline-start" => S::LEFT,
            _ => return fail(),
        };
        return Ok(QueryCondition::Feature(QueryFeature::ScrollState {
            feature,
            sides,
        }));
    }
    input.reset(&state);
    let mut list = vec![part(input)?];
    let mut or = None;
    while !input.is_exhausted() {
        let is_or = match ident_word(input)?.as_str() {
            "or" => true,
            "and" => false,
            _ => return fail(),
        };
        if *or.get_or_insert(is_or) != is_or {
            return fail();
        }
        list.push(part(input)?);
    }
    Ok(match or {
        None => list.remove(0),
        Some(true) => QueryCondition::Or(list),
        Some(false) => QueryCondition::And(list),
    })
}

/// `<value> [<op> <value>]{1,2}` with a custom property somewhere.
fn parse_style_range(input: &mut Parser<'_>) -> PResult<QueryFeature> {
    let mut sides: Vec<Arc<str>> = Vec::new();
    let mut ops: Vec<CompareOp> = Vec::new();
    let mut start = input.position();
    let mut end = start;
    while let Ok(tok) = input.next_including_whitespace().cloned() {
        let op = match tok {
            Token::Delim('<') => CompareOp::Lt,
            Token::Delim('>') => CompareOp::Gt,
            Token::Delim('=') => CompareOp::Eq,
            Token::Colon => return fail(),
            _ => {
                if matches!(tok, Token::Function(_) | Token::ParenthesisBlock) {
                    input.parse_nested_block(|i| -> PResult<()> {
                        while i.next().is_ok() {}
                        Ok(())
                    })?;
                }
                end = input.position();
                continue;
            }
        };
        sides.push(input.slice(start..end).trim().into());
        let equal = op != CompareOp::Eq
            && input
                .try_parse(|i| match i.next_including_whitespace() {
                    Ok(Token::Delim('=')) => Ok(()),
                    _ => fail(),
                })
                .is_ok();
        ops.push(match (op, equal) {
            (CompareOp::Lt, true) => CompareOp::Le,
            (CompareOp::Gt, true) => CompareOp::Ge,
            (op, _) => op,
        });
        start = input.position();
        end = start;
    }
    sides.push(input.slice(start..end).trim().into());
    let same_way = match ops.as_slice() {
        [_] => true,
        [a, b] => {
            let less = |o: &CompareOp| matches!(o, CompareOp::Lt | CompareOp::Le);
            *a != CompareOp::Eq && *b != CompareOp::Eq && less(a) == less(b)
        }
        _ => false,
    };
    if !same_way || sides.iter().any(|s| s.is_empty()) {
        return fail();
    }
    let mut sides = sides.into_iter();
    let first = sides.next().expect("two or three");
    Ok(QueryFeature::StyleRange {
        first,
        rest: ops.into_iter().zip(sides).collect(),
    })
}

/// Inside `style(…)`: a declaration or a custom property's name, combined
/// with `not`, `and` and `or`.
pub(crate) fn parse_style_query(input: &mut Parser<'_>) -> PResult<QueryCondition> {
    if let Ok(range) = input.try_parse(parse_style_range) {
        return Ok(QueryCondition::Feature(range));
    }
    fn part(input: &mut Parser<'_>) -> PResult<QueryCondition> {
        if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
            return Ok(QueryCondition::Not(Box::new(part(input)?)));
        }
        input.expect_parenthesis_block()?;
        input.parse_nested_block(parse_style_query)
    }
    let name = input.try_parse(|i| {
        let name = i.expect_ident()?.to_string();
        if name.eq_ignore_ascii_case("not") {
            return fail();
        }
        PResult::Ok(name)
    });
    if let Ok(name) = name {
        let value = if input.try_parse(|i| i.expect_colon()).is_ok() {
            let start = input.position();
            while input.next().is_ok() {}
            Some(Arc::from(input.slice_from(start).trim()))
        } else {
            None
        };
        input.expect_exhausted()?;
        // Chrome answers custom properties only.
        return Ok(QueryCondition::Feature(if name.starts_with("--") {
            QueryFeature::Style {
                name: name.into(),
                value,
            }
        } else {
            QueryFeature::Unknown
        }));
    }
    let mut list = vec![part(input)?];
    let mut or = None;
    while !input.is_exhausted() {
        let word = ident_word(input)?;
        let is_or = match word.as_str() {
            "or" => true,
            "and" => false,
            _ => return fail(),
        };
        if *or.get_or_insert(is_or) != is_or {
            return fail();
        }
        list.push(part(input)?);
    }
    Ok(match or {
        None => list.remove(0),
        Some(true) => QueryCondition::Or(list),
        Some(false) => QueryCondition::And(list),
    })
}

fn ident_word(input: &mut Parser<'_>) -> PResult<String> {
    Ok(input.expect_ident()?.to_ascii_lowercase())
}

enum QToken {
    Ident(String),
    Len(LenSpec),
    Num(f32),
    Colon,
    Slash,
    Cmp(CompareOp),
    Open,
    Close,
}

/// One size feature inside its parentheses (tokens already collected by
/// [`parse_query_in_parens`]): `width`, `width > 30rem`, `400px < width`,
/// `400px < width <= 700px`, `orientation: portrait`, `aspect-ratio > 1`.
fn parse_query_feature(input: &mut Parser<'_>) -> PResult<QueryFeature> {
    let mut items = Vec::new();
    while let Ok(tok) = input.next_including_whitespace().cloned() {
        match tok {
            Token::WhiteSpace(_) => continue,
            Token::Ident(id) => items.push(QToken::Ident(lower(&id).into_owned())),
            Token::Dimension { value, unit, .. } => {
                let Some(len) = len_from_dimension(value, &unit) else {
                    return fail();
                };
                items.push(QToken::Len(LenSpec::Len(len)));
            }
            Token::Number { value, .. } => items.push(QToken::Num(value)),
            Token::Percentage { .. } => return fail(),
            Token::Colon => items.push(QToken::Colon),
            Token::Delim('/') => items.push(QToken::Slash),
            Token::ParenthesisBlock => items.push(QToken::Open),
            Token::CloseParenthesis => items.push(QToken::Close),
            Token::Delim('<') | Token::Delim('>') | Token::Delim('=') => {
                let mut op = match tok {
                    Token::Delim('<') => '<',
                    Token::Delim('>') => '>',
                    _ => '=',
                };
                let _ = &mut op;
                // `<=` / `>=` are two delimiters.
                if op != '=' && input.try_parse(|i| i.expect_delim('=')).is_ok() {
                    op = if op == '<' { 'l' } else { 'g' }; // <=, >=
                }
                let op = match op {
                    '<' => CompareOp::Lt,
                    'l' => CompareOp::Le,
                    '>' => CompareOp::Gt,
                    'g' => CompareOp::Ge,
                    _ => CompareOp::Eq,
                };
                items.push(QToken::Cmp(op));
            }
            _ => return fail(),
        }
    }
    // `orientation: portrait|landscape`.
    if let [QToken::Ident(name), QToken::Colon, QToken::Ident(value)] = items.as_slice() {
        if name == "orientation" {
            return Ok(QueryFeature::Orientation(match value.as_str() {
                "portrait" => Orientation::Portrait,
                "landscape" => Orientation::Landscape,
                _ => return fail(),
            }));
        }
        return fail();
    }
    // Legacy `(min-width: 400px)` / `(max-height: 30rem)` feature form.
    if let [QToken::Ident(name), QToken::Colon, ..] = items.as_slice() {
        let (axis, op) = if let Some(rest) = name.strip_prefix("min-") {
            (size_axis(rest), CompareOp::Ge)
        } else if let Some(rest) = name.strip_prefix("max-") {
            (size_axis(rest), CompareOp::Le)
        } else {
            (None, CompareOp::Eq)
        };
        if let Some(axis) = axis {
            let value = query_value(&items, 2, axis)?;
            return Ok(QueryFeature::Size {
                axis,
                comparisons: vec![Comparison { op, value }],
            });
        }
        return fail();
    }
    // Find the feature name.
    let mut axis = None;
    let mut feature_at = 0usize;
    for (i, t) in items.iter().enumerate() {
        if let QToken::Ident(name) = t
            && let Some(a) = size_axis(name)
        {
            axis = Some(a);
            feature_at = i;
            break;
        }
    }
    let Some(axis) = axis else {
        return fail();
    };
    let comparisons = feature_comparisons(&items, feature_at, axis)?;
    Ok(QueryFeature::Size { axis, comparisons })
}

fn size_axis(name: &str) -> Option<SizeAxis> {
    Some(match name {
        "width" => SizeAxis::Width,
        "height" => SizeAxis::Height,
        "inline-size" => SizeAxis::InlineSize,
        "block-size" => SizeAxis::BlockSize,
        "aspect-ratio" => SizeAxis::AspectRatio,
        _ => return None,
    })
}

fn feature_comparisons(
    items: &[QToken],
    feature_at: usize,
    axis: SizeAxis,
) -> PResult<Vec<Comparison>> {
    let mut out = Vec::new();
    for (i, t) in items.iter().enumerate() {
        let QToken::Cmp(op) = t else { continue };
        let (value, invert) = if i > 0 && i - 1 == feature_at {
            (query_value(items, i + 1, axis)?, false)
        } else if i + 1 == feature_at {
            (query_value(items, i + 1 - 2, axis)?, true)
        } else {
            continue;
        };
        let op = if invert { flip(*op) } else { *op };
        out.push(Comparison { op, value });
    }
    Ok(out)
}

fn flip(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Lt => CompareOp::Gt,
        CompareOp::Le => CompareOp::Ge,
        CompareOp::Gt => CompareOp::Lt,
        CompareOp::Ge => CompareOp::Le,
        CompareOp::Eq => CompareOp::Eq,
    }
}

/// The constant on one side of a comparison (a length or number, or a ratio
/// `16 / 9`).
fn query_value(items: &[QToken], at: usize, axis: SizeAxis) -> PResult<QueryValue> {
    let Some(item) = items.get(at) else {
        return fail();
    };
    let num = match item {
        QToken::Num(n) => *n,
        QToken::Len(l) => {
            if axis == SizeAxis::AspectRatio {
                return fail();
            }
            return Ok(QueryValue::Len(l.clone()));
        }
        _ => return fail(),
    };
    // `n / d`
    let mut value = num;
    if let Some(QToken::Slash) = items.get(at + 1)
        && let Some(QToken::Num(d)) = items.get(at + 2)
        && *d != 0.0
    {
        value /= d;
    }
    Ok(QueryValue::Num(value))
}

impl SheetParser<'_> {
    fn parse_nested_rules(
        &mut self,
        input: &mut Parser<'_>,
        media: Option<Arc<MediaChain>>,
        layer: Option<Arc<str>>,
        containers: Vec<Arc<ContainerQuery>>,
    ) {
        let mut nested = SheetParser {
            base: self.base,
            rules: self.rules,
            imports: self.imports,
            font_faces: self.font_faces,
            keyframes: self.keyframes,
            tries: self.tries,
            feature_values: self.feature_values,
            properties: self.properties,
            pages: self.pages,
            extras: self.extras,
            media,
            layer,
            containers,
            layer_decls: self.layer_decls,
            anon: self.anon,
            seen_rule: true,
            quirks: self.quirks,
            scope: self.scope.clone(),
            starting: self.starting,
        };
        for _ in StyleSheetParser::new(input, &mut nested) {}
    }

    /// The composed name of the next anonymous layer (`#1`, `#2`, …).
    fn layer_decl_anon(&mut self) -> Arc<str> {
        *self.anon += 1;
        let name = format!("#{}", *self.anon);
        let full = compose_layer(self.layer.as_deref(), &name);
        declare_layer(self.layer_decls, full.clone());
        full.into()
    }
}

/// Compose a layer name with the enclosing layer path (`a` inside `x` =
/// `x.a`).
fn compose_layer(current: Option<&str>, name: &str) -> String {
    match current {
        Some(c) if !c.is_empty() => format!("{c}.{name}"),
        _ => name.to_owned(),
    }
}

/// Record a declared layer (first appearance only).
fn declare_layer(decls: &mut Vec<Box<str>>, name: String) {
    if !decls.iter().any(|d| &**d == name.as_str()) {
        decls.push(name.into_boxed_str());
    }
}

fn chain(list: MediaList, parent: &Option<Arc<MediaChain>>) -> Option<Arc<MediaChain>> {
    Some(Arc::new(MediaChain {
        list,
        parent: parent.clone(),
    }))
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
            "import" if !self.seen_rule => parse_import(input, self.base),
            "font-face" => Ok(AtPrelude::FontFace),
            "keyframes" | "-webkit-keyframes" => {
                crate::keyframes::parse_name(input).map(AtPrelude::Keyframes)
            }
            "container" => parse_container_prelude(input).map(AtPrelude::Container),
            "position-try" => {
                let name = input.expect_ident()?.clone();
                if !name.starts_with("--") {
                    return fail();
                }
                Ok(AtPrelude::PositionTry(Arc::from(&*name)))
            }
            "font-feature-values" => {
                crate::font_settings::parse_families(input).map(AtPrelude::FeatureValues)
            }
            "property" => {
                let name = input.expect_ident()?.clone();
                if !name.starts_with("--") {
                    return fail();
                }
                Ok(AtPrelude::Property(Arc::from(&*name)))
            }
            "scope" => parse_scope_prelude(input).map(AtPrelude::Scope),
            "function" => crate::subst::parse_function_prelude(input).map(AtPrelude::Function),
            "view-transition" => {
                input.expect_exhausted()?;
                Ok(AtPrelude::ViewTransition)
            }
            "page" => {
                let plain = input.is_exhausted();
                while input.next().is_ok() {}
                Ok(AtPrelude::Page(plain))
            }
            n => parse_group_prelude(n, input),
        }
    }

    fn rule_without_block(&mut self, prelude: AtPrelude, _start: &ParserState) -> Result<(), ()> {
        match prelude {
            AtPrelude::Import(import) => {
                self.imports.extend(import);
                Ok(())
            }
            AtPrelude::Layer(list) => {
                if list.trim().is_empty() {
                    return Err(());
                }
                for name in list.split(',') {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let full = compose_layer(self.layer.as_deref(), name);
                    declare_layer(self.layer_decls, full);
                }
                Ok(())
            }
            AtPrelude::Media(_) | AtPrelude::Supports(_) | AtPrelude::FontFace => Err(()),
            AtPrelude::Keyframes(_) | AtPrelude::PositionTry(_) => Err(()),
            AtPrelude::FeatureValues(_) => Err(()),
            AtPrelude::Container(_) | AtPrelude::Property(_) | AtPrelude::Scope(_) => Err(()),
            AtPrelude::Page(_) | AtPrelude::Starting => Err(()),
            AtPrelude::Function(_) | AtPrelude::ViewTransition => Err(()),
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
                let media = chain(list, &self.media);
                let layer = self.layer.clone();
                let containers = self.containers.clone();
                self.parse_nested_rules(input, media, layer, containers);
            }
            AtPrelude::Layer(name) => {
                let full: Arc<str> = if name.trim().is_empty() {
                    self.layer_decl_anon()
                } else {
                    let full = compose_layer(self.layer.as_deref(), name.trim());
                    declare_layer(self.layer_decls, full.clone());
                    full.into()
                };
                let media = self.media.clone();
                let containers = self.containers.clone();
                self.parse_nested_rules(input, media, Some(full), containers);
            }
            AtPrelude::Supports(true) => {
                let media = self.media.clone();
                let layer = self.layer.clone();
                let containers = self.containers.clone();
                self.parse_nested_rules(input, media, layer, containers);
            }
            AtPrelude::Container(query) => {
                let mut containers = self.containers.clone();
                containers.push(Arc::new(query));
                let media = self.media.clone();
                let layer = self.layer.clone();
                self.parse_nested_rules(input, media, layer, containers);
            }
            AtPrelude::Starting => {
                let outer = std::mem::replace(&mut self.starting, true);
                let (media, layer) = (self.media.clone(), self.layer.clone());
                let containers = self.containers.clone();
                self.parse_nested_rules(input, media, layer, containers);
                self.starting = outer;
            }
            AtPrelude::Supports(false) => while input.next().is_ok() {},
            AtPrelude::Import(_) => return fail(),
            AtPrelude::Keyframes(name) => {
                let frames = crate::keyframes::parse_body(input, self.base);
                self.keyframes.push(Arc::new(crate::keyframes::Keyframes {
                    name,
                    media: self.media.clone(),
                    frames: frames.into(),
                }));
            }
            AtPrelude::PositionTry(name) => {
                let start = input.position();
                while input.next().is_ok() {}
                let text = input.slice_from(start);
                let mut block = parse_declaration_list(text, Some(self.base), self.quirks);
                // Only what places a box, and nothing important.
                block.decls.retain(|d| !d.important && places(d.prop));
                block.others.clear();
                block.customs.clear();
                self.tries.push(PositionTryRule {
                    name,
                    media: self.media.clone(),
                    block: Arc::new(block),
                });
            }
            AtPrelude::FeatureValues(families) => {
                self.feature_values.push(Arc::new(FeatureValuesRule {
                    families,
                    media: self.media.clone(),
                    values: crate::font_settings::parse_values(input),
                }));
            }
            AtPrelude::FontFace => {
                self.font_faces
                    .extend(crate::fontface::parse_font_face(input, self.base));
            }
            AtPrelude::Function(mut rule) => {
                rule.media = self.media.clone();
                rule.body = crate::subst::parse_function_body(input, &[]);
                self.extras.functions.push(Arc::new(rule));
            }
            AtPrelude::ViewTransition => {
                let rule = parse_view_transition(input, self.media.clone());
                self.extras.view_transitions.push(rule);
            }
            AtPrelude::Property(name) => {
                if let Some(rule) = parse_property_body(name, input) {
                    self.properties.push(rule);
                }
            }
            AtPrelude::Page(plain) => {
                let rule = parse_page_body(input, self.media.clone());
                if plain {
                    self.pages.push(rule);
                }
            }
            AtPrelude::Scope(spec) => {
                // A group rule whose style rules are relative to the roots
                // (as nested rules are to their parent); nested `@layer`,
                // `@media`, … blocks keep the scope.
                let outer = self.scope.replace(Arc::new(spec));
                let (media, layer) = (self.media.clone(), self.layer.clone());
                let containers = self.containers.clone();
                self.parse_nested_rules(input, media, layer, containers);
                self.scope = outer;
            }
        }
        Ok(())
    }
}

/// The descriptors of `@view-transition`.
fn parse_view_transition(
    input: &mut Parser<'_>,
    media: Option<Arc<MediaChain>>,
) -> ViewTransitionRule {
    let mut rule = ViewTransitionRule {
        media,
        auto: false,
        types: Vec::new(),
    };
    let start = input.position();
    while input.next().is_ok() {}
    for (name, value) in lumen_common::style::declarations(input.slice_from(start)) {
        let words: Vec<&str> = value.split_ascii_whitespace().collect();
        match (&*name, words.as_slice()) {
            ("navigation", ["auto"]) => rule.auto = true,
            ("navigation", ["none"]) => rule.auto = false,
            ("types", ["none"]) => rule.types.clear(),
            ("types", list) if !list.is_empty() => {
                rule.types = list.iter().map(|&t| t.into()).collect();
            }
            _ => {}
        }
    }
    rule
}

/// Whether `@position-try` rules may set `prop` (CSS Anchor Positioning
/// §5.2): insets, margins, sizes, self-alignment and the default anchor.
fn places(prop: Prop) -> bool {
    use Prop as P;
    matches!(
        prop,
        P::Top
            | P::Right
            | P::Bottom
            | P::Left
            | P::MarginTop
            | P::MarginRight
            | P::MarginBottom
            | P::MarginLeft
            | P::Width
            | P::Height
            | P::MinWidth
            | P::MinHeight
            | P::MaxWidth
            | P::MaxHeight
            | P::AlignSelf
            | P::JustifySelf
            | P::PositionAnchor
            | P::PositionArea
    )
}

/// `@scope (<selector-list>) [to (<selector-list>)]`: the root list as
/// `:where(…)` (scoping adds no specificity); limits may use `:scope`.
/// The prelude-less form (rooted at the owner `<style>`'s parent) is not
/// supported.
pub(crate) fn parse_scope_prelude(input: &mut Parser<'_>) -> PResult<ScopeSpec> {
    let block = |input: &mut Parser<'_>| -> PResult<String> {
        input.expect_parenthesis_block()?;
        input.parse_nested_block(|i| {
            let start = i.position();
            while i.next().is_ok() {}
            Ok(i.slice_from(start).trim().to_owned())
        })
    };
    let text = block(input)?;
    if text.is_empty() {
        return fail();
    }
    let roots = parse_selector_list(&mut Parser::new(&format!(":where({text})")))?;
    let limits = match input.try_parse(|i| i.expect_ident_matching("to")) {
        Ok(()) => {
            let text = block(input)?;
            parse_scoped_selector_list(&mut Parser::new(&text), &roots)?
        }
        Err(_) => Vec::new(),
    };
    input.expect_exhausted()?;
    Ok(ScopeSpec { roots, limits })
}

/// The descriptors of `@property`: `syntax`, `inherits` (required) and
/// `initial-value` (required unless the syntax is `*`).
fn parse_property_body(name: Arc<str>, input: &mut Parser<'_>) -> Option<PropertyRule> {
    let (mut syntax, mut inherits, mut initial) = (None::<String>, None::<bool>, None::<Arc<str>>);
    while !input.is_exhausted() {
        let item = input.parse_until_after(cssparser::Delimiter::Semicolon, |i| {
            let desc = i.expect_ident()?.to_ascii_lowercase();
            i.expect_colon()?;
            let start = i.position();
            while i.next().is_ok() {}
            Ok::<_, ParseError<()>>((desc, i.slice_from(start).trim().to_owned()))
        });
        let Ok((desc, value)) = item else { continue };
        match desc.as_str() {
            "syntax" => syntax = Some(value.trim_matches(['"', '\'']).trim().to_owned()),
            "inherits" => inherits = Some(value.eq_ignore_ascii_case("true")),
            "initial-value" => initial = Some(Arc::from(value)),
            _ => {}
        }
    }
    let (syntax, inherits) = (syntax?, inherits?);
    if syntax != "*" && initial.is_none() {
        return None;
    }
    Some(PropertyRule {
        name,
        initial,
        inherits,
        syntax: RegSyntax::parse(&syntax),
    })
}

/// Named page sizes of CSS Paged Media (`size`), portrait, in mm.
const PAGE_SIZES: [(&str, f32, f32); 10] = [
    ("a5", 148.0, 210.0),
    ("a4", 210.0, 297.0),
    ("a3", 297.0, 420.0),
    ("b5", 176.0, 250.0),
    ("b4", 250.0, 353.0),
    ("jis-b5", 182.0, 257.0),
    ("jis-b4", 257.0, 364.0),
    ("letter", 215.9, 279.4),
    ("legal", 215.9, 355.6),
    ("ledger", 279.4, 431.8),
];

/// An absolute length, `em`/`rem` (16 px: no element context in a page
/// box) or a percentage (`percent`) of an `@page` descriptor value.
fn page_len(token: &Token<'_>, percent: bool) -> Option<PageLen> {
    match *token {
        Token::Dimension {
            value, ref unit, ..
        } => {
            let len = len_from_dimension(value, unit)?;
            match len.unit {
                crate::values::Unit::Px => Some(PageLen::Px(len.v)),
                crate::values::Unit::Em | crate::values::Unit::Rem => {
                    Some(PageLen::Px(len.v * 16.0))
                }
                _ => None,
            }
        }
        Token::Percentage { unit_value, .. } if percent => {
            Some(PageLen::Percent(unit_value * 100.0))
        }
        Token::Number { value: 0.0, .. } => Some(PageLen::Px(0.0)),
        _ => None,
    }
}

/// The body of an `@page` rule: `size` and the margin descriptors (later
/// declarations win; margin boxes and other descriptors are skipped).
fn parse_page_body(input: &mut Parser<'_>, media: Option<Arc<MediaChain>>) -> PageRule {
    let mut rule = PageRule {
        media,
        ..PageRule::default()
    };
    while !input.is_exhausted() {
        let item = input.parse_until_after(cssparser::Delimiter::Semicolon, |i| {
            let desc = i.expect_ident()?.to_ascii_lowercase();
            i.expect_colon()?;
            let mut tokens = Vec::new();
            while let Ok(t) = i.next() {
                if !matches!(t, Token::Delim('!')) {
                    tokens.push(t.clone());
                } else {
                    break;
                }
            }
            Ok::<_, ParseError<()>>((desc, tokens))
        });
        let Ok((desc, tokens)) = item else { continue };
        match desc.as_str() {
            "size" => page_size(&tokens, &mut rule),
            "margin" => {
                let lens: Option<Vec<PageLen>> = tokens.iter().map(|t| page_len(t, true)).collect();
                if let Some(l) = lens.filter(|l| (1..=4).contains(&l.len())) {
                    let at = |k: usize| l[k.min(l.len() - 1)];
                    let (top, right) = (at(0), at(1));
                    let bottom = if l.len() >= 3 { l[2] } else { top };
                    let left = if l.len() == 4 { l[3] } else { right };
                    rule.margins = [Some(top), Some(right), Some(bottom), Some(left)];
                }
            }
            "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
                let side = ["margin-top", "margin-right", "margin-bottom", "margin-left"]
                    .iter()
                    .position(|s| *s == desc)
                    .unwrap_or(0);
                if let [t] = tokens.as_slice()
                    && let Some(len) = page_len(t, true)
                {
                    rule.margins[side] = Some(len);
                }
            }
            _ => {}
        }
    }
    rule
}

/// `size: auto | <length>{1,2} | [<page-size> || landscape | portrait]`.
fn page_size(tokens: &[Token<'_>], rule: &mut PageRule) {
    let px = |t: &Token<'_>| match page_len(t, false) {
        Some(PageLen::Px(v)) if v > 0.0 => Some(v),
        _ => None,
    };
    let lens: Vec<f32> = tokens.iter().filter_map(px).collect();
    let idents: Vec<String> = tokens
        .iter()
        .filter_map(|t| match t {
            Token::Ident(s) => Some(s.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if lens.len() + idents.len() != tokens.len() || tokens.is_empty() {
        return;
    }
    if !lens.is_empty() {
        if idents.is_empty() && lens.len() <= 2 {
            rule.size = Some((lens[0], *lens.get(1).unwrap_or(&lens[0])));
            rule.landscape = None;
        }
        return;
    }
    let (mut size, mut landscape) = (None, None);
    for id in &idents {
        match id.as_str() {
            "auto" if idents.len() == 1 => {
                rule.size = None;
                rule.landscape = None;
                return;
            }
            "landscape" if landscape.is_none() => landscape = Some(true),
            "portrait" if landscape.is_none() => landscape = Some(false),
            name => match PAGE_SIZES.iter().find(|(n, ..)| *n == name) {
                Some(&(_, w, h)) if size.is_none() => {
                    size = Some((w * 96.0 / 25.4, h * 96.0 / 25.4));
                }
                _ => return,
            },
        }
    }
    rule.size = size.map(|(w, h)| {
        if landscape == Some(true) {
            (h, w)
        } else {
            (w, h)
        }
    });
    rule.landscape = if size.is_some() { None } else { landscape };
}

impl<'i> QualifiedRuleParser<'i> for SheetParser<'_> {
    type Prelude = Vec<Selector>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<Selector>, ParseError<()>> {
        let Some(scope) = &self.scope else {
            return parse_selector_list(input);
        };
        let mut list = parse_nested_selector_list(input, &scope.roots, Some(&scope.roots))?;
        if !scope.limits.is_empty() {
            for s in &mut list {
                exclude_scope_limits(s, &scope.roots, &scope.limits);
            }
        }
        Ok(list)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        self.seen_rule = true;
        let source = Source {
            text: prelude_of(start, input),
            around: None,
        };
        let begin = input.position();
        parse_style_body(
            &mut self.extras.cues,
            source,
            input,
            self.base,
            self.rules,
            &selectors,
            self.media.clone(),
            self.layer.clone(),
            self.containers.clone(),
            self.quirks,
            self.starting,
        );
        source.keep(input.slice_from(begin), &self.media, &mut self.extras.cues);
        Ok(())
    }
}

/// The selectors of the rules around, as written.
#[derive(Clone, Copy)]
struct Source<'a> {
    text: &'a str,
    around: Option<&'a Source<'a>>,
}

impl Source<'_> {
    /// Whether the rule is about the cues of a video.
    fn has_cue(&self) -> bool {
        self.text.contains("::")
            && (self.text.as_bytes().windows(5)).any(|w| w.eq_ignore_ascii_case(b"::cue"))
    }

    /// The selectors without nesting; `None`: too long (each `&` stands for
    /// all of those around).
    fn flat(&self) -> Option<String> {
        const LONGEST: usize = 1 << 16;
        let Some(around) = self.around else {
            return Some(self.text.to_owned());
        };
        let parent = format!(":is({})", around.flat()?);
        let mut out = String::new();
        let mut selector = String::new();
        let (mut depth, mut quote, mut named) = (0_u32, None, false);
        let mut chars = self.text.chars();
        loop {
            if out.len() + selector.len() > LONGEST {
                return None;
            }
            let c = chars.next();
            if c.is_none() || c == Some(',') && depth == 0 && quote.is_none() {
                if !named {
                    out.push_str(&parent);
                    out.push(' ');
                }
                out.push_str(selector.trim());
                (selector, named) = (String::new(), false);
                let Some(c) = c else { return Some(out) };
                out.push(c);
                continue;
            }
            let c = c.unwrap_or_default();
            match c {
                _ if quote.is_some() => {
                    if quote == Some(c) {
                        quote = None;
                    }
                }
                '"' | '\'' => quote = Some(c),
                '(' | '[' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                '&' => {
                    selector.push_str(&parent);
                    named = true;
                    continue;
                }
                _ => {}
            }
            selector.push(c);
        }
    }

    /// Keep the rule for the cues' document; `block`: its body.
    fn keep(&self, block: &str, media: &Option<Arc<MediaChain>>, cues: &mut Vec<CueRule>) {
        if self.has_cue()
            && let Some(selectors) = self.flat()
        {
            cues.push(CueRule {
                selectors: selectors.into(),
                block: block.into(),
                media: media.clone(),
            });
        }
    }
}

/// The selectors of a rule that began at `start`; `input` is in its block.
fn prelude_of<'i>(start: &ParserState, input: &Parser<'i>) -> &'i str {
    let text = input.slice_from(start.position());
    text.strip_suffix('{').unwrap_or(text).trim()
}

/// Parse the body of a style rule with selectors `selectors`: declarations
/// plus nested style rules and conditional at-rules. The parameters are the
/// parser's whole nesting context; bundling them would add a struct that only
/// this recursive chain uses.
#[allow(clippy::too_many_arguments)]
fn parse_style_body(
    cues: &mut Vec<CueRule>,
    source: Source<'_>,
    input: &mut Parser<'_>,
    base: &Url,
    rules: &mut Vec<StyleRule>,
    selectors: &[Selector],
    media: Option<Arc<MediaChain>>,
    layer: Option<Arc<str>>,
    containers: Vec<Arc<ContainerQuery>>,
    quirks: bool,
    starting: bool,
) {
    let mut p = NestedParser {
        cues,
        source,
        base,
        rules,
        selectors,
        media,
        layer,
        containers,
        block: DeclBlock::default(),
        quirks,
        starting,
    };
    for _ in RuleBodyParser::new(input, &mut p) {}
    p.flush();
}

/// A `::-webkit-scrollbar` block that hides the scrollbar.
fn hides_scrollbar(block: &DeclBlock) -> bool {
    block.decls.iter().any(|d| match (&d.prop, &d.value) {
        (Prop::Display, Value::Display(Display::None, _)) => true,
        (Prop::Width | Prop::Height, Value::Length(l)) => *l == LenSpec::ZERO,
        _ => false,
    })
}

/// Body parser of a style rule (CSS nesting).
struct NestedParser<'a, 'r> {
    cues: &'r mut Vec<CueRule>,
    source: Source<'a>,
    base: &'a Url,
    rules: &'r mut Vec<StyleRule>,
    /// The rule's own selectors (what `&` refers to in nested rules).
    selectors: &'a [Selector],
    media: Option<Arc<MediaChain>>,
    /// The enclosing `@layer` path.
    layer: Option<Arc<str>>,
    /// Enclosing `@container` gates.
    containers: Vec<Arc<ContainerQuery>>,
    /// Declarations since the last nested rule.
    block: DeclBlock,
    /// The document is in quirks mode (unitless lengths are pixels).
    quirks: bool,
    /// Inside `@starting-style`.
    starting: bool,
}

impl NestedParser<'_, '_> {
    /// Emit the pending declarations as a rule with the parent selectors.
    fn flush(&mut self) {
        let mut block = std::mem::take(&mut self.block);
        let (bars, selectors): (Vec<Selector>, Vec<Selector>) = self
            .selectors
            .iter()
            .filter(|s| !s.never_matches())
            .cloned()
            .partition(|s| s.pseudo == Some(PseudoElement::Scrollbar));
        // `X::-webkit-scrollbar { display: none }` (or a zero width or
        // height) hides X's scrollbars: `X { scrollbar-width: none }`.
        // Other scrollbar styling is not supported.
        if !bars.is_empty() && hides_scrollbar(&block) {
            let mut hide = DeclBlock::default();
            hide.push(
                Prop::ScrollbarWidth,
                Value::ScrollbarWidth(lumen_common::style::ScrollbarWidth::None),
            );
            self.rules.push(StyleRule {
                selectors: bars
                    .into_iter()
                    .map(|mut s| {
                        s.pseudo = None;
                        s
                    })
                    .collect(),
                block: Arc::new(hide),
                media: self.media.clone(),
                layer: self.layer.clone(),
                container: self.containers.clone(),
                has_content: false,
                reads: NameSet::NONE,
                starting: self.starting,
            });
        }
        let selectors: Box<[Selector]> = selectors.into();
        if block.is_empty() || selectors.is_empty() {
            return;
        }
        block.decls.shrink_to_fit();
        block.others.shrink_to_fit();
        block.customs.shrink_to_fit();
        let has_content = block.decls.iter().any(|d| d.prop == Prop::Content);
        let mut reads = NameSet::NONE;
        for d in &block.decls {
            match &d.value {
                Value::Unparsed(u) => reads |= NameSet::in_text(&u.text) | NameSet::GRID,
                Value::GridLine(crate::grid::GridLineSpec::Named { .. }) => reads |= NameSet::GRID,
                _ => {}
            }
        }
        for d in &block.others {
            if let OtherValue::Unparsed(u, _) = &d.value {
                reads |= NameSet::in_text(&u.text);
            }
        }
        // (One that says what the parent's says keeps nothing of its own: it
        // is looked at again when that changes.)
        for d in &block.customs {
            reads |= NameSet::in_text(&d.name);
            if let CustomValue::Tokens(t) = &d.value {
                reads |= NameSet::in_text(t);
            }
        }
        if self.containers.iter().any(|c| c.needs_style()) {
            reads = NameSet::ALL;
        }
        self.rules.push(StyleRule {
            selectors,
            block: Arc::new(block),
            media: self.media.clone(),
            layer: self.layer.clone(),
            container: self.containers.clone(),
            has_content,
            reads,
            starting: self.starting,
        });
    }
}

impl<'i> DeclarationParser<'i> for NestedParser<'_, '_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        parse_declaration_quirky(&name, input, Some(self.base), self.quirks, &mut self.block)
    }
}

impl<'i> AtRuleParser<'i> for NestedParser<'_, '_> {
    type Prelude = AtPrelude;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<AtPrelude, ParseError<()>> {
        parse_group_prelude(&lower(&name), input)
    }

    fn parse_block(
        &mut self,
        prelude: AtPrelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let mut media = self.media.clone();
        let mut containers = self.containers.clone();
        let mut starting = self.starting;
        match prelude {
            AtPrelude::Media(list) => media = chain(list, &self.media),
            AtPrelude::Supports(true) => {}
            AtPrelude::Container(query) => containers.push(Arc::new(query)),
            AtPrelude::Starting => starting = true,
            // `@layer` inside a style rule is not supported.
            AtPrelude::Layer(_)
            | AtPrelude::Supports(false)
            | AtPrelude::Import(_)
            | AtPrelude::FontFace
            | AtPrelude::Keyframes(_)
            | AtPrelude::Property(_)
            | AtPrelude::Scope(_)
            | AtPrelude::PositionTry(_)
            | AtPrelude::FeatureValues(_)
            | AtPrelude::Function(_)
            | AtPrelude::ViewTransition
            | AtPrelude::Page(_) => {
                while input.next().is_ok() {}
                return Ok(());
            }
        }
        self.flush();
        let layer = self.layer.clone();
        parse_style_body(
            self.cues,
            self.source,
            input,
            self.base,
            self.rules,
            self.selectors,
            media,
            layer,
            containers,
            self.quirks,
            starting,
        );
        Ok(())
    }
}

impl<'i> QualifiedRuleParser<'i> for NestedParser<'_, '_> {
    type Prelude = Vec<Selector>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<Selector>, ParseError<()>> {
        parse_nested_selector_list(input, self.selectors, None)
    }

    fn parse_block(
        &mut self,
        selectors: Vec<Selector>,
        start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        self.flush();
        let media = self.media.clone();
        let layer = self.layer.clone();
        let containers = self.containers.clone();
        let around = self.source;
        let source = Source {
            text: prelude_of(start, input),
            around: Some(&around),
        };
        let begin = input.position();
        parse_style_body(
            self.cues,
            source,
            input,
            self.base,
            self.rules,
            &selectors,
            media,
            layer,
            containers,
            self.quirks,
            self.starting,
        );
        source.keep(input.slice_from(begin), &self.media, self.cues);
        Ok(())
    }
}

impl<'i> RuleBodyItemParser<'i, (), ()> for NestedParser<'_, '_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        true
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
            &[],
            false,
        )
    }

    fn in_size(q: &ContainerQuery, size: ContainerSize, media: &MediaContext, em: f32) -> bool {
        q.matches(&QueryContext {
            size: Some(size),
            custom: &|_| None,
            media,
            root_font: em,
        })
    }

    #[test]
    fn rules_and_error_recovery() {
        let s = sheet(
            "a { color: red; bogus: 1; width: 10px } ;;; b { } c::-moz-selection { color: red } d, e::-webkit-x { color: blue }",
        );
        assert_eq!(
            s.rules.len(),
            2,
            "empty and unsupported-pseudo-element-only rules dropped"
        );
        assert_eq!(s.rules[0].block.decls.len(), 2);
        assert_eq!(s.rules[1].selectors.len(), 1);
        let s = sheet("a { color: red !important; margin: 0 !IMPORTANT; color: blue ! important }");
        assert!(s.rules[0].block.decls.iter().all(|d| d.important));
        let s = sheet("a { color: red; } @unknown foo { a { color: blue } } b { color: green }");
        assert_eq!(s.rules.len(), 2);
    }

    #[test]
    fn nesting() {
        let s = sheet(
            "a{color:red;&:hover{color:blue}width:1px; .b{color:green} @media (min-width: 1px) { color: black; > i { color: white } }}",
        );
        // a{color} / a:hover / a{width} / a .b / @media a{color} / @media a > i
        assert_eq!(s.rules.len(), 6);
        assert_eq!(s.rules[0].block.decls.len(), 1);
        assert_eq!(s.rules[1].selectors[0].compounds.len(), 1);
        assert_eq!(s.rules[2].block.decls[0].prop, Prop::Width);
        assert_eq!(s.rules[3].selectors[0].compounds.len(), 2);
        assert!(s.rules[4].media.is_some() && s.rules[5].media.is_some());
        assert!(s.rules[0].media.is_none());
    }

    #[test]
    fn nested_at_rule_inside_part_rule_keeps_later_rules() {
        let s = sheet("::part(x){color:red;@media (min-width:1px){color:blue}} .a{color:green}");
        assert_eq!(s.rules.len(), 3, "part rule, nested @media rule, .a");
    }

    #[test]
    fn imports_and_conditionals() {
        let s = sheet(
            "@charset \"utf-8\"; @layer a, b; @import url(a.css); @import 'b.css' screen and (min-width: 40em); \
             @import 'c.css' layer(x) supports(display: grid) print; @import 'd.css' supports(display: bogus); a{color:red} @import 'late.css';",
        );
        let got: Vec<(&str, Option<&str>)> = s
            .imports
            .iter()
            .map(|i| (i.url.as_str(), i.media.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("https://example.com/css/a.css", None),
                (
                    "https://example.com/css/b.css",
                    Some("screen and (min-width: 40em)")
                ),
                ("https://example.com/css/c.css", Some("print")),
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
            false,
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

    #[test]
    fn layer_paths_and_declaration_order() {
        let s = sheet(
            "@layer base, comp; @layer comp { a { color: red } } \
             @layer { b { color: blue } } \
             @layer outer { @layer inner { c { color: green } } } \
             d { color: black }",
        );
        let layers: Vec<_> = s.rules.iter().map(|r| r.layer.as_deref()).collect();
        assert_eq!(
            layers,
            [Some("comp"), Some("#1"), Some("outer.inner"), None]
        );
        let decls: Vec<&str> = s.layer_decls.iter().map(|d| &**d).collect();
        assert_eq!(decls, ["base", "comp", "#1", "outer", "outer.inner"]);
    }

    #[test]
    fn container_queries_parse_and_match() {
        let media = MediaContext {
            viewport: lumen_common::geom::Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: lumen_common::style::ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let s = sheet(
            "@container card (width > 30rem) and (orientation: landscape) { a { color: red } } \
             @container (400px <= width <= 700px) { b { color: blue } } \
             @container not (width < 100px) { c { color: green } }",
        );
        assert_eq!(s.rules.len(), 3);
        assert_eq!(s.rules[0].container.len(), 1);
        assert_eq!(s.rules[0].container[0].name.as_deref(), Some("card"));
        let q = &s.rules[0].container[0];
        assert!(in_size(
            q,
            ContainerSize {
                width: 600.0,
                height: 400.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        assert!(!in_size(
            q,
            ContainerSize {
                width: 400.0,
                height: 500.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        let q = &s.rules[1].container[0];
        assert!(in_size(
            q,
            ContainerSize {
                width: 500.0,
                height: 100.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        assert!(!in_size(
            q,
            ContainerSize {
                width: 800.0,
                height: 100.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        let q = &s.rules[2].container[0];
        assert!(in_size(
            q,
            ContainerSize {
                width: 150.0,
                height: 10.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        assert!(!in_size(
            q,
            ContainerSize {
                width: 50.0,
                height: 10.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
    }

    #[test]
    fn legacy_min_max_size_features() {
        let media = MediaContext {
            viewport: lumen_common::geom::Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: lumen_common::style::ColorScheme::Light,
            scripting: false,
            print: false,
        };
        let s = sheet("@container (min-width: 100px) and (max-height: 50px) { a { color: red } }");
        let q = &s.rules[0].container[0];
        assert!(in_size(
            q,
            ContainerSize {
                width: 150.0,
                height: 40.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        assert!(!in_size(
            q,
            ContainerSize {
                width: 90.0,
                height: 40.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
        assert!(!in_size(
            q,
            ContainerSize {
                width: 150.0,
                height: 60.0,
                ..Default::default()
            },
            &media,
            16.0
        ));
    }

    #[test]
    fn import_layer_is_recorded_and_prefixed() {
        let s = sheet("@import 'a.css' layer(foo.bar); @layer m { a { color: red } }");
        assert_eq!(s.imports[0].layer.as_deref(), Some("foo.bar"));
        let prefixed = s.prefixed_layers("x").unwrap();
        let p = prefixed.as_any().downcast_ref::<Sheet>().unwrap();
        // A rule already in `m` nests as `x.m`; unlayered import entries
        // become `x`.
        assert_eq!(p.rules[0].layer.as_deref(), Some("x.m"));
        assert_eq!(
            p.layer_decls.iter().map(|d| &**d).collect::<Vec<_>>(),
            ["x.m"]
        );
        let s = sheet("@import 'b.css'; a { color: red }");
        let p = s.prefixed_layers("x").unwrap();
        let p = p.as_any().downcast_ref::<Sheet>().unwrap();
        assert_eq!(p.imports[0].layer.as_deref(), Some("x"));
        assert_eq!(p.rules[0].layer.as_deref(), Some("x"));
    }
}
