//! CSS Animations, settled: `@keyframes` rules and the `animation-*`
//! properties.
//!
//! Lumen does not run animations frame by frame. An element's animations
//! are treated as finished the moment they apply: an animation that fills
//! forwards contributes its final keyframe as an animation-origin layer
//! (above every normal declaration, below `!important` ones), so content
//! that fades or slides in ends up where the page puts it after the
//! animation; one that does not fill forwards leaves the underlying style.
//! Infinite animations never finish and contribute nothing.

use std::sync::Arc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
};
use lumen_common::Url;
use lumen_common::style::TimingFunction;

use crate::properties::{Expanded, Prop, Value};
use crate::sheet::{DeclBlock, MediaChain, parse_declaration};
use crate::values::{PResult, fail, ident_lower, parse_integer, parse_number, parse_time};

/// The longhands the `animation` shorthand sets, in item order.
pub(crate) const ANIMATION_LONGHANDS: [Prop; 7] = [
    Prop::AnimationName,
    Prop::AnimationDuration,
    Prop::AnimationDelay,
    Prop::AnimationIterationCount,
    Prop::AnimationDirection,
    Prop::AnimationFillMode,
    Prop::AnimationTimingFunction,
];

/// One `@keyframes` rule.
#[derive(Debug)]
pub(crate) struct Keyframes {
    pub name: Box<str>,
    /// Enclosing `@media` conditions.
    pub media: Option<Arc<MediaChain>>,
    /// In source order; a selector list (`0%, 50% {…}`) yields one entry
    /// per offset.
    pub frames: Arc<[Keyframe]>,
}

/// One keyframe of an animation.
#[derive(Clone, Debug)]
pub(crate) struct Keyframe {
    /// `0..=1`.
    pub offset: f32,
    pub block: Arc<DeclBlock>,
    /// How values go from here to the next keyframe (`None`: as the
    /// animation says).
    pub easing: Option<TimingFunction>,
    /// The values add to the element's own (`composite: add`).
    pub add: bool,
}

/// The prelude of `@keyframes`: a custom ident or a string (`none` and the
/// CSS-wide keywords are not valid names).
pub(crate) fn parse_name(input: &mut Parser<'_>) -> PResult<Box<str>> {
    let name: Box<str> = match input.next()?.clone() {
        Token::Ident(s) => {
            let l = s.to_ascii_lowercase();
            if matches!(
                l.as_str(),
                "none" | "initial" | "inherit" | "unset" | "revert" | "default"
            ) {
                return fail();
            }
            Box::from(&*s)
        }
        Token::QuotedString(s) => Box::from(&*s),
        _ => return fail(),
    };
    input.expect_exhausted()?;
    Ok(name)
}

/// The keyframe blocks of a `@keyframes` rule body.
pub(crate) fn parse_body(input: &mut Parser<'_>, base: &Url) -> Vec<Keyframe> {
    let mut p = FramesParser {
        base,
        frames: Vec::new(),
    };
    for _ in StyleSheetParser::new(input, &mut p) {}
    p.frames
}

struct FramesParser<'a> {
    base: &'a Url,
    frames: Vec<Keyframe>,
}

impl<'i> QualifiedRuleParser<'i> for FramesParser<'_> {
    type Prelude = Vec<f32>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Vec<f32>, ParseError<()>> {
        input.parse_comma_separated(|i| {
            let offset = match i.next()?.clone() {
                Token::Ident(s) if s.eq_ignore_ascii_case("from") => 0.0,
                Token::Ident(s) if s.eq_ignore_ascii_case("to") => 1.0,
                Token::Percentage { unit_value, .. } if (0.0..=1.0).contains(&unit_value) => {
                    unit_value
                }
                _ => return fail(),
            };
            Ok(offset)
        })
    }

    fn parse_block(
        &mut self,
        offsets: Vec<f32>,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let mut decls = KeyframeDecls {
            base: self.base,
            block: DeclBlock::default(),
        };
        for _ in RuleBodyParser::new(input, &mut decls) {}
        // `!important` is ignored inside keyframes (the declaration is
        // dropped), as are the animation properties themselves, except for
        // the easing.
        let mut block = decls.block;
        let easing = block.decls.iter().rev().find_map(|d| match &d.value {
            Value::Anim(l) if d.prop == Prop::AnimationTimingFunction && !d.important => {
                TimingFunction::from_css(l.first()?)
            }
            _ => None,
        });
        block
            .decls
            .retain(|d| !d.important && !ANIMATION_LONGHANDS.contains(&d.prop));
        block.customs.retain(|d| !d.important);
        let block = Arc::new(block);
        for offset in offsets {
            self.frames.push(Keyframe {
                offset,
                block: Arc::clone(&block),
                easing,
                add: false,
            });
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for FramesParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

struct KeyframeDecls<'a> {
    base: &'a Url,
    block: DeclBlock,
}

impl<'i> DeclarationParser<'i> for KeyframeDecls<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        parse_declaration(&name, input, Some(self.base), &mut self.block)
    }
}

impl<'i> AtRuleParser<'i> for KeyframeDecls<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for KeyframeDecls<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for KeyframeDecls<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// What one token of an `animation` item can be.
enum Part {
    Time(f32),
    Count(Box<str>),
    Direction(&'static str),
    Fill(&'static str),
    /// A timing function, normalized to text.
    Timing(Box<str>),
    /// Play states: valid, unused.
    Ignored,
    Name(Box<str>),
}

fn direction_kw(s: &str) -> Option<&'static str> {
    Some(match s {
        "normal" => "normal",
        "reverse" => "reverse",
        "alternate" => "alternate",
        "alternate-reverse" => "alternate-reverse",
        _ => return None,
    })
}

fn fill_kw(s: &str) -> Option<&'static str> {
    Some(match s {
        "none" => "none",
        "forwards" => "forwards",
        "backwards" => "backwards",
        "both" => "both",
        _ => return None,
    })
}

/// The normalized text of a keyword timing function.
fn timing_ident(s: &str) -> Option<&'static str> {
    Some(match s {
        "linear" => "linear",
        "ease" => "ease",
        "ease-in" => "ease-in",
        "ease-out" => "ease-out",
        "ease-in-out" => "ease-in-out",
        "step-start" => "step-start",
        "step-end" => "step-end",
        _ => return None,
    })
}

/// A timing function call's arguments, normalized to text.
fn timing_call(name: &str, input: &mut Parser<'_>) -> PResult<Box<str>> {
    let l = name.to_ascii_lowercase();
    match l.as_str() {
        "cubic-bezier" => {
            let nums = input.parse_comma_separated(parse_number)?;
            let x_ok = |x: &f32| (0.0..=1.0).contains(x);
            if nums.len() != 4
                || nums.iter().any(|n| !n.is_finite())
                || !x_ok(&nums[0])
                || !x_ok(&nums[2])
            {
                return fail();
            }
            Ok(format!(
                "cubic-bezier({},{},{},{})",
                nums[0], nums[1], nums[2], nums[3]
            )
            .into())
        }
        "steps" => {
            let n = parse_integer(input)?;
            if n <= 0 {
                return fail();
            }
            let pos = if input.try_parse(|i| i.expect_comma()).is_ok() {
                match &*ident_lower(input)? {
                    "start" | "jump-start" => "jump-start",
                    "end" | "jump-end" => "jump-end",
                    "jump-none" => "jump-none",
                    "jump-both" => "jump-both",
                    _ => return fail(),
                }
            } else {
                "jump-end"
            };
            Ok(format!("steps({n},{pos})").into())
        }
        "linear" => {
            let points = input.parse_comma_separated(|i| -> PResult<String> {
                let mut value = None;
                let mut inputs = String::new();
                let mut count = 0;
                while !i.is_exhausted() {
                    if value.is_none()
                        && let Ok(v) = i.try_parse(parse_number)
                    {
                        value = Some(v);
                        continue;
                    }
                    match i.next()? {
                        Token::Percentage { unit_value, .. } if count < 2 => {
                            count += 1;
                            inputs.push_str(&format!(" {}%", unit_value * 100.0));
                        }
                        _ => return fail(),
                    }
                }
                match value {
                    Some(v) => Ok(format!("{v}{inputs}")),
                    None => fail(),
                }
            })?;
            if points.len() < 2 {
                return fail();
            }
            Ok(format!("linear({})", points.join(",")).into())
        }
        _ => fail(),
    }
}

fn part(input: &mut Parser<'_>) -> PResult<Part> {
    if let Ok(t) = input.try_parse(parse_time) {
        return Ok(Part::Time(t));
    }
    if let Ok(n) = input.try_parse(parse_number) {
        return if n >= 0.0 {
            Ok(Part::Count(n.to_string().into()))
        } else {
            fail()
        };
    }
    Ok(match input.next()?.clone() {
        Token::Ident(s) => {
            let l = s.to_ascii_lowercase();
            if l == "infinite" {
                Part::Count("infinite".into())
            } else if let Some(d) = direction_kw(&l) {
                Part::Direction(d)
            } else if let Some(f) = fill_kw(&l) {
                Part::Fill(f)
            } else if let Some(t) = timing_ident(&l) {
                Part::Timing(t.into())
            } else if matches!(l.as_str(), "running" | "paused") {
                Part::Ignored
            } else {
                Part::Name(Box::from(&*s))
            }
        }
        Token::QuotedString(s) => Part::Name(Box::from(&*s)),
        Token::Function(name) => {
            let name = name.to_string();
            Part::Timing(input.parse_nested_block(|i| timing_call(&name, i))?)
        }
        _ => return fail(),
    })
}

/// One longhand's comma-separated list, normalized: names verbatim, times
/// in seconds, keywords lowercase.
pub(crate) fn parse_longhand(prop: Prop, input: &mut Parser<'_>) -> PResult<Arc<[Box<str>]>> {
    let items = input.parse_comma_separated(|i| {
        let item: Box<str> = match (prop, part(i)?) {
            (Prop::AnimationName, Part::Name(n)) => n,
            (Prop::AnimationName, Part::Fill("none")) => "none".into(),
            (Prop::AnimationDuration, Part::Time(t)) if t < 0.0 => return fail(),
            // Without a scroll timeline `auto` is 0s.
            (Prop::AnimationDuration, Part::Name(n)) if n.eq_ignore_ascii_case("auto") => {
                "0".into()
            }
            (Prop::AnimationDuration | Prop::AnimationDelay, Part::Time(t)) => t.to_string().into(),
            (Prop::AnimationIterationCount, Part::Count(c)) => c,
            (Prop::AnimationDirection, Part::Direction(d)) => d.into(),
            (Prop::AnimationFillMode, Part::Fill(f)) => f.into(),
            (Prop::AnimationTimingFunction, Part::Timing(t)) => t,
            _ => return fail(),
        };
        Ok(item)
    })?;
    Ok(items.into())
}

/// The `animation` shorthand: each item's parts in any order (the first
/// time is the duration, the second the delay).
pub(crate) fn parse_shorthand(input: &mut Parser<'_>) -> PResult<Expanded> {
    let items = input.parse_comma_separated(|i| {
        let mut name: Option<Box<str>> = None;
        let mut times: Vec<f32> = Vec::new();
        let mut count: Option<Box<str>> = None;
        let mut direction: Option<&'static str> = None;
        let mut fill: Option<&'static str> = None;
        let mut timing: Option<Box<str>> = None;
        while !i.is_exhausted() {
            match part(i)? {
                Part::Time(t) if times.len() < 2 => times.push(t),
                Part::Count(c) if count.is_none() => count = Some(c),
                Part::Direction(d) if direction.is_none() => direction = Some(d),
                // `none` fills the fill-mode first, then the name.
                Part::Fill(f) if fill.is_none() => fill = Some(f),
                Part::Fill("none") if name.is_none() => name = Some("none".into()),
                Part::Timing(t) if timing.is_none() => timing = Some(t),
                Part::Ignored => {}
                // `auto` is the duration (0s without a scroll timeline): so
                // `style.animation = 'none'` is written.
                Part::Name(n) if times.is_empty() && n.eq_ignore_ascii_case("auto") => {
                    times.push(0.0)
                }
                Part::Name(n) if name.is_none() => name = Some(n),
                _ => return fail(),
            }
        }
        Ok([
            name.unwrap_or_else(|| "none".into()),
            times
                .first()
                .map_or_else(|| "0".into(), |t| t.to_string().into()),
            times
                .get(1)
                .map_or_else(|| "0".into(), |t| t.to_string().into()),
            count.unwrap_or_else(|| "1".into()),
            direction.unwrap_or("normal").into(),
            fill.unwrap_or("none").into(),
            timing.unwrap_or_else(|| "ease".into()),
        ])
    })?;
    Ok(ANIMATION_LONGHANDS
        .iter()
        .enumerate()
        .map(|(k, &prop)| {
            let list: Arc<[Box<str>]> = items.iter().map(|item| item[k].clone()).collect();
            (prop, Value::Anim(list))
        })
        .collect())
}

/// The longhands the `transition` shorthand sets, in item order.
pub(crate) const TRANSITION_LONGHANDS: [Prop; 4] = [
    Prop::TransitionProperty,
    Prop::TransitionDuration,
    Prop::TransitionDelay,
    Prop::TransitionTimingFunction,
];

/// A `transition-*` longhand's list: property names lowercase, times in
/// seconds, timing functions normalized to text.
pub(crate) fn parse_transition_longhand(
    prop: Prop,
    input: &mut Parser<'_>,
) -> PResult<Arc<[Box<str>]>> {
    let items = input.parse_comma_separated(|i| -> PResult<Box<str>> {
        if matches!(prop, Prop::TransitionDuration | Prop::TransitionDelay) {
            let t = parse_time(i)?;
            return if t >= 0.0 || prop == Prop::TransitionDelay {
                Ok(t.to_string().into())
            } else {
                fail()
            };
        }
        match (prop, i.next()?.clone()) {
            (Prop::TransitionProperty, Token::Ident(s)) => Ok(s.to_ascii_lowercase().into()),
            (Prop::TransitionTimingFunction, Token::Ident(s)) => {
                timing_ident(&s.to_ascii_lowercase()).map_or_else(fail, |t| Ok(t.into()))
            }
            (Prop::TransitionTimingFunction, Token::Function(name)) => {
                let name = name.to_string();
                i.parse_nested_block(|i| timing_call(&name, i))
            }
            _ => fail(),
        }
    })?;
    if prop == Prop::TransitionProperty && items.len() > 1 && items.iter().any(|p| &**p == "none") {
        return fail();
    }
    Ok(items.into())
}

/// The `transition` shorthand: per item an optional property, up to two
/// times (duration, delay) and an optional timing function.
pub(crate) fn parse_transition(input: &mut Parser<'_>) -> PResult<Expanded> {
    let items = input.parse_comma_separated(|i| {
        let mut property: Option<Box<str>> = None;
        let mut times: Vec<f32> = Vec::new();
        let mut timing: Option<Box<str>> = None;
        while !i.is_exhausted() {
            if times.len() < 2
                && let Ok(t) = i.try_parse(parse_time)
            {
                times.push(t);
                continue;
            }
            match i.next()?.clone() {
                Token::Number { value, .. } if value == 0.0 && times.len() < 2 => times.push(0.0),
                Token::Ident(s) => {
                    let l = s.to_ascii_lowercase();
                    if let Some(t) = timing_ident(&l) {
                        if timing.is_none() {
                            timing = Some(t.into());
                        }
                    } else if matches!(
                        l.as_str(),
                        "normal" | "allow-discrete" | "running" | "paused"
                    ) {
                    } else if property.is_none() {
                        property = Some(l.into());
                    } else {
                        return fail();
                    }
                }
                Token::Function(name) => {
                    let name = name.to_string();
                    let t = i.parse_nested_block(|i| timing_call(&name, i))?;
                    if timing.is_none() {
                        timing = Some(t);
                    }
                }
                _ => return fail(),
            }
        }
        Ok([
            property.unwrap_or_else(|| "all".into()),
            times
                .first()
                .map_or_else(|| "0".into(), |t| t.to_string().into()),
            times
                .get(1)
                .map_or_else(|| "0".into(), |t| t.to_string().into()),
            timing.unwrap_or_else(|| "ease".into()),
        ])
    })?;
    Ok(TRANSITION_LONGHANDS
        .iter()
        .enumerate()
        .map(|(k, &prop)| {
            let list: Arc<[Box<str>]> = items.iter().map(|item| item[k].clone()).collect();
            (prop, Value::Anim(list))
        })
        .collect())
}

/// One normalized list item of longhand `prop` as computed text.
pub(crate) fn item_text(prop: Prop, item: &str) -> String {
    use lumen_common::style::TimingFunction;
    match prop {
        Prop::AnimationDuration
        | Prop::AnimationDelay
        | Prop::TransitionDuration
        | Prop::TransitionDelay => format!("{item}s"),
        Prop::AnimationTimingFunction | Prop::TransitionTimingFunction => {
            match TimingFunction::from_css(item) {
                Some(t) => t.css_text(),
                None => item.to_owned(),
            }
        }
        _ => item.to_owned(),
    }
}

/// The cascaded `animation-*` lists of one element.
#[derive(Default)]
pub(crate) struct AnimLists<'v> {
    pub names: Option<&'v [Box<str>]>,
    pub counts: Option<&'v [Box<str>]>,
    pub directions: Option<&'v [Box<str>]>,
    pub fills: Option<&'v [Box<str>]>,
}

/// Item `i` of a list, repeating the list as the spec requires; `default`
/// when the property is unset.
fn item<'v>(list: Option<&'v [Box<str>]>, i: usize, default: &'v str) -> &'v str {
    match list {
        Some(l) if !l.is_empty() => &l[i % l.len()],
        _ => default,
    }
}

/// The keyframe blocks that hold once every animation of `lists` finished
/// (in application order: later animations win), looked up with `find`;
/// `running` names an animation still interpolating (its block must not
/// apply yet).
pub(crate) fn settled_blocks<'k>(
    lists: &AnimLists<'_>,
    find: impl Fn(&str) -> Option<&'k Keyframes>,
    running: impl Fn(&str) -> bool,
) -> Vec<&'k DeclBlock> {
    let Some(names) = lists.names else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if &**name == "none" || running(name) {
            continue;
        }
        let fill = item(lists.fills, i, "none");
        if !matches!(fill, "forwards" | "both") {
            continue;
        }
        let count = item(lists.counts, i, "1");
        let Ok(count) = count.parse::<f32>() else {
            // `infinite`: never finishes.
            continue;
        };
        if !(count > 0.0 && count.is_finite()) {
            continue;
        }
        let Some(kf) = find(name) else {
            continue;
        };
        // Direction of the last iteration, and how far it got.
        let whole = count.ceil();
        let last_forward = match item(lists.directions, i, "normal") {
            "reverse" => false,
            "alternate" => whole as u64 % 2 == 1,
            "alternate-reverse" => (whole as u64).is_multiple_of(2),
            _ => true,
        };
        let frac = count - (whole - 1.0);
        let progress = if last_forward { frac } else { 1.0 - frac };
        // Without interpolation: the keyframe at `progress`, else the
        // nearest one before it in the iteration's direction.
        let target = kf
            .frames
            .iter()
            .map(|f| f.offset)
            .filter(|o| {
                if last_forward {
                    *o <= progress + 1e-4
                } else {
                    *o >= progress - 1e-4
                }
            })
            .fold(None::<f32>, |best, o| match best {
                Some(b) if (last_forward && b >= o) || (!last_forward && b <= o) => Some(b),
                _ => Some(o),
            });
        // An offset without an explicit keyframe takes the underlying style.
        let Some(target) = target.filter(|t| (t - progress).abs() < 1e-4) else {
            continue;
        };
        out.extend(
            kf.frames
                .iter()
                .filter(|f| (f.offset - target).abs() < 1e-4)
                .map(|f| &*f.block),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sheet::parse_sheet;
    use lumen_common::style::StyleOrigin;

    fn sheet(css: &str) -> crate::sheet::Sheet {
        let base = Url::parse("https://example.com/").unwrap();
        parse_sheet(css, &base, StyleOrigin::Author, &[], false)
    }

    fn lists(css: &str) -> Vec<(Prop, Value)> {
        let s = sheet(css);
        s.rules[0]
            .block
            .decls
            .iter()
            .filter(|d| ANIMATION_LONGHANDS.contains(&d.prop))
            .map(|d| (d.prop, d.value.clone()))
            .collect()
    }

    fn list_of(decls: &[(Prop, Value)], prop: Prop) -> Vec<String> {
        decls
            .iter()
            .rev()
            .find(|(p, _)| *p == prop)
            .map(|(_, v)| match v {
                Value::Anim(l) => l.iter().map(|s| s.to_string()).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default()
    }

    #[test]
    fn shorthand_assigns_parts_in_any_order() {
        let d = lists(
            ".a{animation: 0.5s ease-out 200ms both fadeIn, spin 2s infinite linear reverse}",
        );
        assert_eq!(list_of(&d, Prop::AnimationName), ["fadeIn", "spin"]);
        assert_eq!(list_of(&d, Prop::AnimationDuration), ["0.5", "2"]);
        assert_eq!(list_of(&d, Prop::AnimationDelay), ["0.2", "0"]);
        assert_eq!(
            list_of(&d, Prop::AnimationIterationCount),
            ["1", "infinite"]
        );
        assert_eq!(list_of(&d, Prop::AnimationDirection), ["normal", "reverse"]);
        assert_eq!(list_of(&d, Prop::AnimationFillMode), ["both", "none"]);
        // As the shorthand is serialized.
        let d = lists(".a{animation: auto ease 0s 1 normal none running none}");
        assert_eq!(list_of(&d, Prop::AnimationName), ["none"]);
        assert_eq!(list_of(&d, Prop::AnimationDuration), ["0"]);
    }

    #[test]
    fn keyframes_parse_offsets_and_drop_important() {
        let s = sheet(
            "@keyframes fade { from { opacity: 0 } 50%, 75% { opacity: .5 } to { opacity: 1; color: red !important } }",
        );
        assert_eq!(s.keyframes.len(), 1);
        let kf = &s.keyframes[0];
        assert_eq!(&*kf.name, "fade");
        let offsets: Vec<f32> = kf.frames.iter().map(|f| f.offset).collect();
        assert_eq!(offsets, [0.0, 0.5, 0.75, 1.0]);
        assert_eq!(kf.frames[3].block.decls.len(), 1, "!important dropped");
    }

    #[test]
    fn settled_blocks_follow_fill_count_and_direction() {
        let s = sheet("@keyframes k { from { opacity: 0 } to { opacity: 1 } }");
        let find = |n: &str| s.keyframes.iter().find(|k| &*k.name == n).map(|k| &**k);
        let to = &*s.keyframes[0].frames[1].block as *const DeclBlock;
        let from = &*s.keyframes[0].frames[0].block as *const DeclBlock;
        let run = |names: &[&str], fills: &[&str], counts: &[&str], dirs: &[&str]| {
            let b = |l: &[&str]| -> Vec<Box<str>> { l.iter().map(|s| Box::from(*s)).collect() };
            let (n, f, c, d) = (b(names), b(fills), b(counts), b(dirs));
            let lists = AnimLists {
                names: Some(&n),
                fills: (!f.is_empty()).then_some(&f[..]),
                counts: (!c.is_empty()).then_some(&c[..]),
                directions: (!d.is_empty()).then_some(&d[..]),
            };
            settled_blocks(&lists, find, |_| false)
                .into_iter()
                .map(|b| b as *const DeclBlock)
                .collect::<Vec<_>>()
        };
        assert_eq!(run(&["k"], &["forwards"], &[], &[]), [to]);
        assert_eq!(run(&["k"], &["both"], &["2"], &["alternate"]), [from]);
        assert_eq!(run(&["k"], &["forwards"], &[], &["reverse"]), [from]);
        assert!(
            run(&["k"], &["none"], &[], &[]).is_empty(),
            "no fill: underlying style"
        );
        assert!(
            run(&["k"], &["both"], &["infinite"], &[]).is_empty(),
            "infinite never ends"
        );
        assert!(run(&["missing"], &["both"], &[], &[]).is_empty());
    }
}
