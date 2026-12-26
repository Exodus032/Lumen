//! Formulas (`<math>`, MathML Core): a `<math>` is one box whose inside is
//! laid out here when the box tree is built, since nothing in a formula
//! depends on the width around it. Sizes and distances come from the `MATH`
//! table of the font, as in Chrome.
//!
//! Not done: `dir=rtl`, spanning table cells, elements of HTML in tokens
//! (their text shows).

use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, Namespace, NodeId as DomId};
use lumen_common::geom::{EdgeSizes, Point, Rect};
use lumen_common::layout::{Fragment, FragmentId, FragmentKind, PositionedGlyph, TextFragment};
use lumen_common::mathfont::{MathConstant as C, MathFont, MathPart};
use lumen_common::style::{ComputedStyle, Direction, Display, Position, TextAlign};
use lumen_common::text::{FontDescriptor, FontKey, FontMetrics, GlyphKey, ShapedText, TextSystem};

use crate::emit::Emitter;
use crate::mathops::{Form, Operator, is_horizontal, italic, operator};

/// Elements deeper in a formula than this show nothing.
const MAX_DEPTH: usize = 128;
/// Most glyphs a stretched operator is put together from.
const MAX_PIECES: usize = 1000;

/// What the elements of a formula inherit from the formula.
#[derive(Clone, Copy)]
struct Env {
    /// `math-style: normal`.
    display: bool,
    /// `math-shift: compact`.
    cramped: bool,
    script: i32,
    depth: usize,
}

impl Env {
    fn script(self, cramped: bool) -> Env {
        Env {
            display: false,
            cramped: self.cramped || cramped,
            script: self.script.saturating_add(1),
            ..self
        }
    }
}

/// What an operator is stretched to.
#[derive(Clone, Copy)]
enum Stretch {
    /// Above and below the baseline.
    Down(f32, f32),
    Across(f32),
}

/// A laid out element. Vertical places count down from its baseline.
#[derive(Debug)]
pub(crate) struct MathBox {
    node: Option<DomId>,
    style: Arc<ComputedStyle>,
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    /// Border and padding.
    border: EdgeSizes,
    padding: EdgeSizes,
    /// How far the top of a slanted large operator leans over.
    lean: f32,
    items: Vec<Item>,
}

#[derive(Debug)]
enum Item {
    Box(f32, f32, MathBox),
    Text(Box<Text>),
    /// A line in the text color.
    Rule(Rect),
}

#[derive(Debug)]
struct Text {
    node: Option<DomId>,
    range: std::ops::Range<usize>,
    size: f32,
    metrics: FontMetrics,
    baseline: f32,
    glyphs: Vec<PositionedGlyph>,
}

/// A glyph or several, stretched.
struct Grown {
    glyphs: Vec<PositionedGlyph>,
    width: f32,
    ascent: f32,
    descent: f32,
    lean: f32,
}

/// The font of an element.
struct Font {
    size: f32,
    descriptor: FontDescriptor,
    metrics: FontMetrics,
    key: Option<FontKey>,
    math: Option<Arc<MathFont>>,
}

impl Font {
    /// A length of the font's table in px, or MathML Core's stand-in for a
    /// font without one.
    fn get(&self, c: C) -> f32 {
        if let Some(math) = &self.math {
            return math.constant(c) * self.size / math.units_per_em;
        }
        let x = self.metrics.x_height;
        let line = self.metrics.underline_thickness.max(1.0);
        match c {
            C::AxisHeight => x / 2.0,
            C::SubscriptShiftDown => 0.14 * self.size,
            C::SubscriptTopMax | C::SuperscriptBottomMaxWithSubscript => 0.8 * x,
            C::SuperscriptShiftUp | C::SuperscriptShiftUpCramped => 0.48 * self.size,
            C::SuperscriptBottomMin => x / 4.0,
            C::SubSuperscriptGapMin => 4.0 * line,
            C::SpaceAfterScript => self.size / 24.0,
            C::StackGapMin | C::FractionNumDisplayStyleGapMin => 3.0 * line,
            C::FractionDenomDisplayStyleGapMin => 3.0 * line,
            C::StackDisplayStyleGapMin => 7.0 * line,
            C::FractionRuleThickness
            | C::FractionNumeratorGapMin
            | C::FractionDenominatorGapMin
            | C::RadicalRuleThickness => line,
            C::RadicalVerticalGap => 1.25 * line,
            C::RadicalDisplayStyleVerticalGap => line + x / 4.0,
            C::RadicalKernBeforeDegree => 5.0 / 18.0 * self.size,
            C::RadicalKernAfterDegree => -10.0 / 18.0 * self.size,
            _ => 0.0,
        }
    }

    fn axis(&self) -> f32 {
        self.get(C::AxisHeight)
    }

    /// How large `script` levels down are written.
    fn scale(&self, script: i32) -> f32 {
        if script <= 0 {
            // (A smaller level than the formula's: larger.)
            return 0.71_f32.powi(script.max(-20));
        }
        let percent = |c| self.math.as_ref().map_or(0.0, |m| m.constant(c)) / 100.0;
        let or = |v: f32, other: f32| if v > 0.0 { v } else { other };
        let one = or(percent(C::ScriptPercentScaleDown), 0.71);
        if script == 1 {
            return one;
        }
        let two = or(percent(C::ScriptScriptPercentScaleDown), one * 0.71);
        two * 0.71_f32.powi((script - 2).min(40))
    }
}

pub(crate) struct Math<'a> {
    pub doc: &'a Document,
    pub style: &'a dyn Fn(DomId) -> Option<Arc<ComputedStyle>>,
    pub text: &'a dyn TextSystem,
}

/// Whether `e` starts a formula.
pub(crate) fn is_math(e: &ElementData) -> bool {
    e.namespace == Namespace::MathMl && e.name == "math"
}

impl Math<'_> {
    /// The formula of the `<math>` `id` (its border and padding are not in
    /// the box).
    pub fn layout(&self, id: DomId, e: &ElementData, style: &Arc<ComputedStyle>) -> MathBox {
        let env = Env {
            display: style.display == Display::Block
                || e.attr("display")
                    .is_some_and(|v| v.eq_ignore_ascii_case("block")),
            cramped: false,
            script: 0,
            depth: 0,
        };
        let env = attributes(e, env);
        let font = self.font(style, env);
        let mut row = self.row(&self.children(id), env, &font, None);
        row.node = None;
        row.style = style.clone();
        row
    }

    fn font(&self, style: &ComputedStyle, env: Env) -> Font {
        let mut descriptor = FontDescriptor::from_style(style);
        let mut font = self.font_of(descriptor.clone());
        let scale = font.scale(env.script);
        if scale != 1.0 {
            descriptor.size *= scale;
            font = self.font_of(descriptor);
        }
        font
    }

    fn font_of(&self, descriptor: FontDescriptor) -> Font {
        let key = self
            .text
            .shape("x", &descriptor)
            .glyphs
            .first()
            .map(|g| g.font);
        Font {
            size: descriptor.size,
            metrics: self.text.font_metrics(&descriptor),
            math: key.and_then(|k| self.text.math_font(k)),
            key,
            descriptor,
        }
    }

    /// The child elements that are laid out.
    fn children(&self, id: DomId) -> Vec<DomId> {
        self.doc
            .layout_children(id)
            .filter(|&c| {
                self.doc.element(c).is_some()
                    && (self.style)(c).is_some_and(|s| {
                        s.display != Display::None
                            && !matches!(s.position, Position::Absolute | Position::Fixed)
                    })
            })
            .collect()
    }

    fn name(&self, id: DomId) -> &str {
        match self.doc.element(id) {
            Some(e) if e.namespace == Namespace::MathMl => &e.name,
            _ => "",
        }
    }

    // --- operators -----------------------------------------------------------

    fn is_space(&self, id: DomId, depth: usize) -> bool {
        match self.name(id) {
            "mspace" => true,
            "mtext" => self.doc.text_content(id).trim().is_empty(),
            "mstyle" | "mrow" | "mphantom" | "mpadded" if depth < MAX_DEPTH => self
                .children(id)
                .iter()
                .all(|&c| self.is_space(c, depth + 1)),
            _ => false,
        }
    }

    /// The operator that `id` is, or that is dressed up with scripts and
    /// such by it.
    fn core(&self, mut id: DomId) -> Option<DomId> {
        for depth in 0..MAX_DEPTH {
            id = match self.name(id) {
                "mo" => return Some(id),
                "mrow" | "mstyle" | "mphantom" | "mpadded" | "merror" => {
                    let kids = self.children(id);
                    let mut solid = kids.iter().filter(|&&c| !self.is_space(c, depth));
                    let only = *solid.next()?;
                    if solid.next().is_some() {
                        return None;
                    }
                    only
                }
                "msub" | "msup" | "msubsup" | "munder" | "mover" | "munderover"
                | "mmultiscripts" | "mfrac" | "semantics" => *self.children(id).first()?,
                _ => return None,
            };
        }
        None
    }

    /// The properties of the `<mo>` `id` in `form`, and its spaces in px.
    fn operator(&self, id: DomId, form: Form, size: f32) -> (Operator, f32, f32) {
        let e = self.doc.element(id).expect("an <mo>");
        let form = match e.attr("form").map(str::trim) {
            Some("prefix") => Form::Prefix,
            Some("infix") => Form::Infix,
            Some("postfix") => Form::Postfix,
            _ => form,
        };
        let text = self.doc.text_content(id);
        let mut op = operator(text.trim(), form);
        let space = |name: &str, given: u8| {
            let given = f32::from(given) / 18.0 * size;
            e.attr(name)
                .and_then(|v| length(v, size, 0.5 * size, given))
                .unwrap_or(given)
        };
        let (before, after) = (space("lspace", op.before), space("rspace", op.after));
        for (name, value) in [
            ("stretchy", &mut op.stretchy),
            ("symmetric", &mut op.symmetric),
            ("largeop", &mut op.large),
            ("movablelimits", &mut op.movable_limits),
        ] {
            *value = flag(e, name).unwrap_or(*value);
        }
        (op, before, after)
    }

    /// The place of a lone operator: what holds it decides nothing.
    fn grows(&self, mo: DomId, form: Form, across: bool) -> bool {
        let text = self.doc.text_content(mo);
        let mut chars = text.trim().chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return false;
        };
        is_horizontal(c) == across && self.operator(mo, form, 1.0).0.stretchy
    }

    // --- elements ------------------------------------------------------------

    fn empty(&self, id: Option<DomId>, style: &Arc<ComputedStyle>) -> MathBox {
        MathBox {
            node: id,
            style: style.clone(),
            width: 0.0,
            ascent: 0.0,
            descent: 0.0,
            border: EdgeSizes::ZERO,
            padding: EdgeSizes::ZERO,
            lean: 0.0,
            items: Vec::new(),
        }
    }

    fn element(&self, id: DomId, env: Env, form: Form, stretch: Option<Stretch>) -> MathBox {
        let e = self.doc.element(id).expect("children are elements");
        let style = (self.style)(id).expect("children have styles");
        if env.depth >= MAX_DEPTH {
            return self.empty(Some(id), &style);
        }
        let env = attributes(
            e,
            Env {
                depth: env.depth + 1,
                ..env
            },
        );
        let font = self.font(&style, env);
        let kids = || self.children(id);
        let mut out = match self.name(id) {
            "mi" | "mn" | "mtext" | "ms" | "" => self.token(id, e, &font),
            "mo" => self.mo(id, form, env, &font, stretch),
            "mspace" => {
                let get = |n| e.attr(n).and_then(|v| font.length(v, 0.0)).unwrap_or(0.0);
                let mut space = self.empty(None, &style);
                space.width = get("width").max(0.0);
                space.descent = get("depth");
                space.ascent = get("height");
                space
            }
            "mfrac" => match kids()[..] {
                [over, under] => self.fraction(e, [over, under], env, &font, stretch),
                _ => self.row(&kids(), env, &font, None),
            },
            "msqrt" => {
                let inside = Env {
                    cramped: true,
                    ..env
                };
                let base = self.row(&kids(), inside, &font, None);
                self.root(base, None, env, &font)
            }
            "mroot" => match kids()[..] {
                [base, small] => {
                    let inside = Env {
                        cramped: true,
                        ..env
                    };
                    let base = self.element(base, inside, Form::Infix, None);
                    let degree = Env {
                        script: env.script.saturating_add(2),
                        display: false,
                        ..inside
                    };
                    let degree = self.element(small, degree, Form::Infix, None);
                    self.root(base, Some(degree), env, &font)
                }
                _ => self.row(&kids(), env, &font, None),
            },
            name @ ("msub" | "msup" | "msubsup" | "mmultiscripts") => {
                match self.script_pairs(name, &kids()) {
                    Some((base, after, before)) => {
                        self.scripts(base, &after, &before, env, &font, form, stretch)
                    }
                    None => self.row(&kids(), env, &font, None),
                }
            }
            name @ ("munder" | "mover" | "munderover") => {
                let kids = kids();
                match (name, &kids[..]) {
                    ("munder", &[base, under]) => {
                        self.limits(e, base, Some(under), None, env, &font, form, stretch)
                    }
                    ("mover", &[base, over]) => {
                        self.limits(e, base, None, Some(over), env, &font, form, stretch)
                    }
                    ("munderover", &[base, under, over]) => {
                        self.limits(e, base, Some(under), Some(over), env, &font, form, stretch)
                    }
                    _ => self.row(&kids, env, &font, None),
                }
            }
            "mtable" => self.table(&kids(), env, &font),
            "semantics" | "maction" => {
                let first: Vec<DomId> = kids().into_iter().take(1).collect();
                self.row(&first, env, &font, stretch)
            }
            "mpadded" => {
                let mut row = self.row(&kids(), env, &font, stretch);
                let get = |n, own| e.attr(n).and_then(|v| font.length(v, own));
                let (x, up) = (get("lspace", 0.0), get("voffset", 0.0));
                let (x, up) = (x.unwrap_or(0.0).max(0.0), up.unwrap_or(0.0));
                for item in &mut row.items {
                    item.shift(x, -up);
                }
                row.width = get("width", row.width).unwrap_or(row.width).max(0.0);
                row.ascent = get("height", row.ascent).unwrap_or(row.ascent);
                row.descent = get("depth", row.descent).unwrap_or(row.descent);
                row
            }
            _ => self.row(&kids(), env, &font, stretch),
        };
        out.node = Some(id);
        out.style = style;
        out.edged()
    }

    /// The elements `kids` next to each other. `stretch` is for the operator
    /// the row dresses up.
    fn row(&self, kids: &[DomId], env: Env, font: &Font, stretch: Option<Stretch>) -> MathBox {
        struct Child {
            form: Form,
            grows: bool,
            space: (f32, f32),
            laid: Option<MathBox>,
        }
        let solid = |id: &&DomId| !self.is_space(**id, 0);
        let first = kids.iter().find(solid);
        let last = kids.iter().rev().find(solid);
        let several = first != last;
        let mut line: Vec<Child> = Vec::with_capacity(kids.len());
        for id in kids {
            let form = match () {
                () if several && Some(id) == first => Form::Prefix,
                () if several && Some(id) == last => Form::Postfix,
                () => Form::Infix,
            };
            let core = self.core(*id);
            let space = core.map_or((0.0, 0.0), |mo| {
                let size = (self.style)(mo).map_or(font.size, |s| self.font(&s, env).size);
                let (_, before, after) = self.operator(mo, form, size);
                (before, after)
            });
            let grows = core.is_some_and(|mo| self.grows(mo, form, false));
            let laid = (!grows).then(|| {
                let passed = stretch.filter(|_| core.is_some());
                self.element(*id, env, form, passed)
            });
            line.push(Child {
                form,
                grows,
                space,
                laid,
            });
        }
        let tallest = |boxes: &mut dyn Iterator<Item = (f32, f32)>| {
            boxes.reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
        };
        let around = match stretch {
            Some(Stretch::Down(up, down)) => Some((up, down)),
            _ => tallest(&mut line.iter().filter_map(|c| {
                let b = c.laid.as_ref()?;
                Some((b.ascent, b.descent))
            })),
        };
        let mut out = self.empty(None, &Arc::default());
        let around = around.unwrap_or_else(|| {
            // Nothing but operators that grow: as high as they are.
            let cores = kids.iter().filter_map(|&id| self.core(id));
            let mut sizes = cores.filter_map(|mo| {
                let style = (self.style)(mo)?;
                let e = self.doc.element(mo)?;
                let b = self.token(mo, e, &self.font(&style, env));
                Some((b.ascent, b.descent))
            });
            tallest(&mut sizes).unwrap_or((0.0, 0.0))
        });
        let mut size: Option<(f32, f32)> = None;
        for (id, child) in kids.iter().zip(line) {
            let b = child.laid.unwrap_or_else(|| {
                debug_assert!(child.grows);
                let to = Stretch::Down(around.0, around.1);
                self.element(*id, env, child.form, Some(to))
            });
            let (up, down) = size.unwrap_or((b.ascent, b.descent));
            size = Some((up.max(b.ascent), down.max(b.descent)));
            out.width += child.space.0;
            let (at, width) = (out.width, b.width);
            if kids.len() == 1 {
                out.lean = b.lean;
            }
            out.items.push(Item::Box(at, 0.0, b));
            out.width += width + child.space.1;
        }
        (out.ascent, out.descent) = size.unwrap_or((0.0, 0.0));
        out
    }

    /// The text of `id` with the white space around it taken off and that in
    /// it collapsed, the place of each byte in its text node, and the node
    /// if the text is all in one.
    fn words(&self, id: DomId) -> (String, Vec<usize>, Option<DomId>) {
        let mut kids = self.doc.layout_children(id);
        let only = kids
            .next()
            .filter(|&t| kids.next().is_none() && self.doc.text(t).is_some());
        let text = self.doc.text_content(id);
        let mut out = String::with_capacity(text.len());
        let mut from = Vec::with_capacity(text.len());
        for (at, c) in text.char_indices() {
            if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c') {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                    from.push(at);
                }
            } else {
                out.push(c);
                from.resize(out.len(), at);
            }
        }
        if out.ends_with(' ') {
            out.pop();
            from.pop();
        }
        (out, from, only)
    }

    fn token(&self, id: DomId, e: &ElementData, font: &Font) -> MathBox {
        let (mut words, mut from, node) = self.words(id);
        let mut chars = words.chars();
        if self.name(id) == "mi"
            && let (Some(c), None) = (chars.next(), chars.next())
            && !e
                .attr("mathvariant")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("normal"))
        {
            words = italic(c).to_string();
            from = vec![from[0]; words.len()];
        }
        let direction = (self.style)(id).map_or(Direction::Ltr, |s| s.direction);
        let shaped = self
            .text
            .shape_with_direction(&words, &font.descriptor, direction);
        let mut out = self.empty(None, &Arc::default());
        out.width = shaped.width;
        let (mut top, mut bottom) = (None::<f32>, None::<f32>);
        let glyphs = placed(&shaped, &from);
        for g in &glyphs {
            if let Some((up, down)) = self.ink(g.font, g.glyph_id, font.size) {
                let (up, down) = (up - g.y, down + g.y);
                top = Some(top.map_or(up, |t| t.max(up)));
                bottom = Some(bottom.map_or(down, |b| b.max(down)));
            }
        }
        out.ascent = top.unwrap_or(0.0);
        out.descent = bottom.unwrap_or(0.0);
        if !glyphs.is_empty() {
            let end = node.and_then(|n| self.doc.text(n)).map_or(0, str::len);
            out.items.push(Item::Text(Box::new(Text {
                node: node.or(Some(id)),
                range: 0..end,
                size: font.size,
                metrics: shaped.metrics,
                baseline: 0.0,
                glyphs,
            })));
        }
        out
    }

    /// How far a glyph reaches above and below the baseline, in the whole px
    /// it covers.
    fn ink(&self, font: FontKey, glyph: u16, size: f32) -> Option<(f32, f32)> {
        let image = self
            .text
            .rasterize_glyph(&GlyphKey::new(font, glyph, size, 0))?;
        let top = image.top as f32;
        Some((top, image.height as f32 - top))
    }

    fn mo(
        &self,
        id: DomId,
        form: Form,
        env: Env,
        font: &Font,
        stretch: Option<Stretch>,
    ) -> MathBox {
        let e = self.doc.element(id).expect("an <mo>");
        let mut out = self.token(id, e, font);
        let (op, ..) = self.operator(id, form, font.size);
        let Some(Item::Text(text)) = out.items.first_mut() else {
            return out;
        };
        let [glyph] = text.glyphs[..] else {
            return out;
        };
        let height = out.ascent + out.descent;
        let axis = font.axis();
        let mut large = false;
        let (vertical, to) = match stretch {
            Some(Stretch::Down(up, down)) if op.stretchy && self.grows(id, form, false) => {
                let (mut up, mut down) = (up, down);
                if op.symmetric {
                    let half = (up - axis).max(down + axis);
                    (up, down) = (half + axis, half - axis);
                }
                let limit = |n| e.attr(n).and_then(|v| font.length(v, height));
                let full = up + down;
                let to = full.min(limit("maxsize").unwrap_or(f32::MAX));
                let to = to.max(limit("minsize").unwrap_or(height));
                if to != full && full > 0.0 {
                    // (The middle stays.)
                    (up, down) = ((to + up - down) / 2.0, (to - up + down) / 2.0);
                }
                (true, (up, down))
            }
            Some(Stretch::Across(width)) if op.stretchy && self.grows(id, form, true) => {
                (false, (width, 0.0))
            }
            _ if op.large && env.display => {
                large = true;
                // (And clearly larger than in a line, as in Chrome.)
                let to = font
                    .get(C::DisplayOperatorMinHeight)
                    .max(height * std::f32::consts::SQRT_2);
                (true, (to / 2.0 + axis, to / 2.0 - axis))
            }
            _ => return out,
        };
        let Some(grown) = self.grow(font, glyph, vertical, large, to.0 + to.1) else {
            return out;
        };
        text.glyphs = grown.glyphs;
        for g in &mut text.glyphs {
            g.cluster = glyph.cluster;
        }
        out.width = grown.width;
        out.lean = if op.large { grown.lean } else { 0.0 };
        (out.ascent, out.descent) = (grown.ascent, grown.descent);
        if vertical {
            let high = grown.ascent + grown.descent;
            let ascent = (high + to.0 - to.1) / 2.0;
            let moved = grown.ascent - ascent;
            for item in &mut out.items {
                item.shift(0.0, moved);
            }
            (out.ascent, out.descent) = (ascent, high - ascent);
        }
        out
    }

    /// The glyph for `glyph` at least `to` px high (or wide): the smallest
    /// larger one of the font, or one put together from pieces.
    fn grow(
        &self,
        font: &Font,
        glyph: PositionedGlyph,
        vertical: bool,
        own_width: bool,
        to: f32,
    ) -> Option<Grown> {
        let key = glyph.font;
        let own;
        let math = if Some(key) == font.key {
            font.math.as_ref()?
        } else {
            own = self.text.math_font(key)?;
            &own
        };
        let scale = font.size / math.units_per_em;
        let variants = math.variants(glyph.glyph_id, vertical);
        let parts = math.assembly(glyph.glyph_id, vertical);
        // What grows down takes the width of its widest glyph at any height.
        let widest = || {
            let glyphs = parts.iter().map(|p| p.glyph);
            let widths = variants.iter().copied().chain(glyphs);
            let widths = widths.filter_map(|g| self.text.glyph_advance(key, g, font.size));
            widths.fold(0.0, f32::max)
        };
        let settled = |mut grown: Grown| {
            if vertical && !own_width {
                let room = widest() - grown.width;
                for g in &mut grown.glyphs {
                    g.x += room / 2.0;
                }
                grown.width += room;
            }
            grown
        };
        let mut largest = None;
        for &id in &variants {
            let width = self.text.glyph_advance(key, id, font.size)?;
            let (ascent, descent) = self.ink(key, id, font.size).unwrap_or((0.0, 0.0));
            let reached = if vertical { ascent + descent } else { width };
            largest = Some(Grown {
                glyphs: vec![PositionedGlyph {
                    glyph_id: id,
                    x: 0.0,
                    y: 0.0,
                    ..glyph
                }],
                width,
                ascent,
                descent,
                lean: math.italic_correction(id) * scale,
            });
            if reached >= to {
                return largest.map(settled);
            }
        }
        let Some((count, overlap, long)) = repeats(&parts, math.min_overlap(), to / scale) else {
            return largest.map(settled);
        };
        let mut out = Grown {
            glyphs: Vec::new(),
            width: 0.0,
            ascent: if vertical { long * scale } else { 0.0 },
            descent: 0.0,
            lean: 0.0,
        };
        let mut at = 0.0;
        let mut high: Option<(f32, f32)> = None;
        for part in &parts {
            let width = self.text.glyph_advance(key, part.glyph, font.size)?;
            let outline = self.text.glyph_outline(key, part.glyph);
            let ys = outline.iter().flat_map(|o| o.points.iter().map(|p| p.1));
            let low = ys.fold(f32::MAX, f32::min) * scale;
            let low = if low.abs() < 1e6 { low } else { 0.0 };
            if vertical {
                out.width = out.width.max(width);
            } else if let Some((up, down)) = self.ink(key, part.glyph, font.size) {
                let (a, d) = high.unwrap_or((up, down));
                high = Some((a.max(up), d.max(down)));
            }
            for _ in 0..if part.extender { count } else { 1 } {
                let (x, y) = if vertical {
                    (0.0, -(at * scale) + low)
                } else {
                    (at * scale, 0.0)
                };
                out.glyphs.push(PositionedGlyph {
                    glyph_id: part.glyph,
                    x,
                    y,
                    ..glyph
                });
                at += f32::from(part.full_advance) - overlap;
            }
        }
        if !vertical {
            out.width = long * scale;
            (out.ascent, out.descent) = high.unwrap_or_default();
        }
        Some(settled(out))
    }

    fn fraction(
        &self,
        e: &ElementData,
        [over, under]: [DomId; 2],
        env: Env,
        font: &Font,
        stretch: Option<Stretch>,
    ) -> MathBox {
        let inside = Env {
            display: false,
            script: env.script.saturating_add(i32::from(!env.display)),
            ..env
        };
        let below = Env {
            cramped: true,
            ..inside
        };
        let over = self.element(over, inside, Form::Infix, stretch);
        let under = self.element(under, below, Form::Infix, None);
        let rule = font.get(C::FractionRuleThickness);
        let thick = e
            .attr("linethickness")
            .and_then(|v| font.length(v, rule))
            .unwrap_or(rule)
            .max(0.0);
        let axis = font.axis();
        let pick = |display, plain| font.get(if env.display { display } else { plain });
        let (up, down);
        if thick > 0.0 {
            let line = thick / 2.0;
            let gap = pick(C::FractionNumDisplayStyleGapMin, C::FractionNumeratorGapMin);
            up = pick(
                C::FractionNumeratorDisplayStyleShiftUp,
                C::FractionNumeratorShiftUp,
            )
            .max(axis + line + gap + over.descent);
            let gap = pick(
                C::FractionDenomDisplayStyleGapMin,
                C::FractionDenominatorGapMin,
            );
            down = pick(
                C::FractionDenominatorDisplayStyleShiftDown,
                C::FractionDenominatorShiftDown,
            )
            .max(line + gap + under.ascent - axis);
        } else {
            let top = pick(C::StackTopDisplayStyleShiftUp, C::StackTopShiftUp);
            let bottom = pick(C::StackBottomDisplayStyleShiftDown, C::StackBottomShiftDown);
            let gap = pick(C::StackDisplayStyleGapMin, C::StackGapMin);
            let lack = (gap - (top - over.descent + bottom - under.ascent)).max(0.0);
            (up, down) = (top + lack / 2.0, bottom + lack / 2.0);
        }
        let mut out = self.empty(None, &Arc::default());
        out.width = over.width.max(under.width);
        out.ascent = (up + over.ascent).max(under.ascent - down);
        out.descent = (down + under.descent).max(over.descent - up);
        let middle = |b: &MathBox| (out.width - b.width) / 2.0;
        let (x, y) = (middle(&over), middle(&under));
        out.items.push(Item::Box(x, -up, over));
        out.items.push(Item::Box(y, down, under));
        if thick > 0.0 {
            let line = Rect::new(0.0, -axis - thick / 2.0, out.width, thick);
            out.items.push(Item::Rule(line));
        }
        out
    }

    fn root(&self, base: MathBox, degree: Option<MathBox>, env: Env, font: &Font) -> MathBox {
        let thick = font.get(C::RadicalRuleThickness);
        let gap = font.get(if env.display {
            C::RadicalDisplayStyleVerticalGap
        } else {
            C::RadicalVerticalGap
        });
        let extra = font.get(C::RadicalExtraAscender);
        let inside = base.ascent + base.descent;
        let shaped = self.text.shape("√", &font.descriptor);
        let mut sign = placed(&shaped, &[0; 3]).first().map(|&glyph| {
            let grown = self.grow(font, glyph, true, true, inside + gap + thick);
            grown.unwrap_or_else(|| {
                let ink = self.ink(glyph.font, glyph.glyph_id, font.size);
                let (ascent, descent) = ink.unwrap_or((0.0, 0.0));
                Grown {
                    glyphs: vec![glyph],
                    width: shaped.width,
                    ascent,
                    descent,
                    lean: 0.0,
                }
            })
        });
        let (sign_width, high) = sign
            .as_ref()
            .map_or((0.0, 0.0), |s| (s.width, s.ascent + s.descent));
        let top = base.ascent + gap + thick;
        let mut out = self.empty(None, &Arc::default());
        out.ascent = top + extra;
        out.descent = base.descent.max(high - top);
        let mut x = 0.0;
        if let Some(degree) = degree {
            let before = font.get(C::RadicalKernBeforeDegree).max(0.0);
            let after = font
                .get(C::RadicalKernAfterDegree)
                .max(-(degree.width + before));
            let raise = match &font.math {
                Some(m) => m.constant(C::RadicalDegreeBottomRaisePercent) / 100.0,
                None => 0.6,
            };
            let y = high - top - raise * high - degree.descent;
            out.ascent = out.ascent.max(degree.ascent - y);
            x = before + degree.width + after;
            out.items.push(Item::Box(before, y, degree));
        }
        if let Some(s) = &mut sign {
            let down = s.ascent - top;
            for g in &mut s.glyphs {
                g.x += x;
                g.y += down;
            }
            out.items.push(Item::Text(Box::new(Text {
                node: None,
                range: 0..0,
                size: font.size,
                metrics: shaped.metrics,
                baseline: 0.0,
                glyphs: std::mem::take(&mut s.glyphs),
            })));
        }
        x += sign_width;
        out.width = x + base.width;
        let line = Rect::new(x, -top, base.width, thick);
        out.items.push(Item::Rule(line));
        out.items.push(Item::Box(x, 0.0, base));
        out
    }

    /// The base, and the scripts after and before it in pairs (sub, super).
    #[allow(clippy::type_complexity)]
    fn script_pairs(
        &self,
        name: &str,
        kids: &[DomId],
    ) -> Option<(DomId, Vec<[Option<DomId>; 2]>, Vec<[Option<DomId>; 2]>)> {
        let (&base, scripts) = kids.split_first()?;
        Some(match (name, scripts) {
            ("msub", &[sub]) => (base, vec![[Some(sub), None]], Vec::new()),
            ("msup", &[sup]) => (base, vec![[None, Some(sup)]], Vec::new()),
            ("msubsup", &[sub, sup]) => (base, vec![[Some(sub), Some(sup)]], Vec::new()),
            ("mmultiscripts", _) => {
                let mut parts = scripts.splitn(2, |&s| self.name(s) == "mprescripts");
                let mut next = || -> Option<Vec<[Option<DomId>; 2]>> {
                    let list = parts.next().unwrap_or_default();
                    let pairs = list.chunks_exact(2);
                    pairs
                        .remainder()
                        .is_empty()
                        .then(|| pairs.map(|p| [Some(p[0]), Some(p[1])]).collect())
                };
                (base, next()?, next()?)
            }
            _ => return None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn scripts(
        &self,
        base: DomId,
        after: &[[Option<DomId>; 2]],
        before: &[[Option<DomId>; 2]],
        env: Env,
        font: &Font,
        form: Form,
        stretch: Option<Stretch>,
    ) -> MathBox {
        let base = self.element(base, env, form, stretch);
        let lay = |pairs: &[[Option<DomId>; 2]]| -> Vec<[Option<MathBox>; 2]> {
            let one = |id: Option<DomId>, cramped| {
                Some(self.element(id?, env.script(cramped), Form::Infix, None))
            };
            pairs
                .iter()
                .map(|&[sub, sup]| [one(sub, true), one(sup, false)])
                .collect()
        };
        let (after, before) = (lay(after), lay(before));
        // One height for all of them.
        let (mut up, mut down) = (0.0_f32, 0.0_f32);
        for [sub, sup] in before.iter().chain(&after) {
            let mut low = sub.as_ref().map_or(0.0, |sub| {
                font.get(C::SubscriptShiftDown)
                    .max(base.descent + font.get(C::SubscriptBaselineDropMin))
                    .max(sub.ascent - font.get(C::SubscriptTopMax))
            });
            let mut high = sup.as_ref().map_or(0.0, |sup| {
                let shift = if env.cramped {
                    C::SuperscriptShiftUpCramped
                } else {
                    C::SuperscriptShiftUp
                };
                font.get(shift)
                    .max(base.ascent - font.get(C::SuperscriptBaselineDropMax))
                    .max(sup.descent + font.get(C::SuperscriptBottomMin))
            });
            if let (Some(sub), Some(sup)) = (sub, sup) {
                let bottom = high - sup.descent;
                let lack = font.get(C::SubSuperscriptGapMin) - (bottom - (sub.ascent - low));
                if lack > 0.0 {
                    let room = font.get(C::SuperscriptBottomMaxWithSubscript) - bottom;
                    let raised = lack.min(room.max(0.0));
                    high += raised;
                    low += lack - raised;
                }
            }
            up = up.max(high);
            down = down.max(low);
        }
        let space = font.get(C::SpaceAfterScript);
        let mut out = self.empty(None, &Arc::default());
        out.ascent = base.ascent;
        out.descent = base.descent;
        let mut x = 0.0;
        let place = |out: &mut MathBox, x: &mut f32, pair: [Option<MathBox>; 2], lean: f32, pre| {
            let [sub, sup] = pair;
            let wide = |b: &Option<MathBox>| b.as_ref().map_or(0.0, |b| b.width);
            let width = (wide(&sub) - lean).max(wide(&sup));
            // (Those before the base end at it.)
            let start = |b: &MathBox| if pre { width - b.width } else { 0.0 };
            if let Some(sub) = sub {
                out.ascent = out.ascent.max(sub.ascent - down);
                out.descent = out.descent.max(sub.descent + down);
                let at = *x + start(&sub) - lean;
                out.items.push(Item::Box(at, down, sub));
            }
            if let Some(sup) = sup {
                out.ascent = out.ascent.max(sup.ascent + up);
                out.descent = out.descent.max(sup.descent - up);
                let at = *x + start(&sup);
                out.items.push(Item::Box(at, -up, sup));
            }
            *x += width;
        };
        for pair in before {
            x += space;
            place(&mut out, &mut x, pair, 0.0, true);
        }
        let mut lean = base.lean;
        let at = x;
        x += base.width;
        out.items.push(Item::Box(at, 0.0, base));
        for pair in after {
            place(&mut out, &mut x, pair, lean, false);
            x += space;
            lean = 0.0;
        }
        out.width = x;
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn limits(
        &self,
        e: &ElementData,
        base: DomId,
        under: Option<DomId>,
        over: Option<DomId>,
        env: Env,
        font: &Font,
        form: Form,
        stretch: Option<Stretch>,
    ) -> MathBox {
        let core = self.core(base);
        let op = core.map(|mo| self.operator(mo, form, font.size).0);
        if op.is_some_and(|o| o.movable_limits) && !env.display {
            return self.scripts(base, &[[under, over]], &[], env, font, form, stretch);
        }
        let accent = flag(e, "accent") == Some(true);
        let accent_under = flag(e, "accentunder") == Some(true);
        let inside = |accent: bool, cramped| {
            if accent {
                Env {
                    display: false,
                    cramped: env.cramped || cramped,
                    ..env
                }
            } else {
                env.script(cramped)
            }
        };
        let wide = |id: DomId| {
            self.core(id)
                .is_some_and(|mo| self.grows(mo, Form::Postfix, true))
        };
        let base_env = Env {
            cramped: env.cramped || over.is_some() && accent,
            ..env
        };
        // Operators that grow sideways become as wide as the rest.
        let parts = [
            (Some(base), base_env, form),
            (under, inside(accent_under, true), Form::Postfix),
            (over, inside(accent, false), Form::Postfix),
        ];
        let grown = matches!(stretch, Some(Stretch::Across(_)));
        let all_wide = parts.iter().all(|p| p.0.is_none_or(wide));
        let mut laid = parts.map(|(id, env, form)| {
            let id = id?;
            let first = id == base;
            let to = stretch.filter(|_| first);
            (all_wide && !grown || !wide(id) || first && grown)
                .then(|| self.element(id, env, form, to))
        });
        let width = laid.iter().flatten().map(|b| b.width).fold(0.0, f32::max);
        for (slot, (id, env, form)) in laid.iter_mut().zip(parts) {
            if slot.is_none()
                && let Some(id) = id
            {
                *slot = Some(self.element(id, env, form, Some(Stretch::Across(width))));
            }
        }
        let [base_box, under, over] = laid;
        let base_box = base_box.expect("the base is laid out");
        let large = op.is_some_and(|o| o.large);
        let sideways = !large && wide(base);
        let limits = |gap, shift| (font.get(gap), font.get(shift));
        let mut out = self.empty(None, &Arc::default());
        out.width = [Some(&base_box), under.as_ref(), over.as_ref()]
            .into_iter()
            .flatten()
            .map(|b| b.width)
            .fold(0.0, f32::max);
        out.ascent = base_box.ascent;
        out.descent = base_box.descent;
        let middle = |b: &MathBox, out: &MathBox| (out.width - b.width) / 2.0;
        let lean = base_box.lean / 2.0;
        if let Some(over) = over {
            let up = if large || sideways {
                let (gap, shift) = if large {
                    limits(C::UpperLimitGapMin, C::UpperLimitBaselineRiseMin)
                } else {
                    limits(C::StretchStackGapAboveMin, C::StretchStackTopShiftUp)
                };
                base_box.ascent + shift.max(gap + over.descent)
            } else if accent {
                let gap = font.get(C::AccentBaseHeight) - base_box.ascent;
                base_box.ascent + gap.max(0.0) + over.descent
            } else {
                base_box.ascent + font.get(C::OverbarVerticalGap) + over.descent
            };
            let extra = if large || sideways {
                0.0
            } else {
                font.get(C::OverbarExtraAscender)
            };
            out.ascent = out.ascent.max(up + over.ascent + extra);
            let x = middle(&over, &out) + lean;
            out.items.push(Item::Box(x, -up, over));
        }
        if let Some(under) = under {
            let (down, extra) = if large || sideways {
                let (gap, shift) = if large {
                    limits(C::LowerLimitGapMin, C::LowerLimitBaselineDropMin)
                } else {
                    limits(C::StretchStackGapBelowMin, C::StretchStackBottomShiftDown)
                };
                (base_box.descent + shift.max(gap + under.ascent), 0.0)
            } else {
                let gap = if accent_under {
                    0.0
                } else {
                    font.get(C::UnderbarVerticalGap)
                };
                (
                    base_box.descent + gap + under.ascent,
                    font.get(C::UnderbarExtraDescender),
                )
            };
            out.descent = out.descent.max(down + under.descent + extra);
            let x = middle(&under, &out) - lean;
            out.items.push(Item::Box(x, down, under));
        }
        let x = middle(&base_box, &out);
        out.items.push(Item::Box(x, 0.0, base_box));
        out
    }

    fn table(&self, rows: &[DomId], env: Env, font: &Font) -> MathBox {
        let env = Env {
            display: false,
            ..env
        };
        let mut widths: Vec<f32> = Vec::new();
        let mut laid = Vec::with_capacity(rows.len());
        for &row in rows {
            let e = self.doc.element(row).expect("children are elements");
            let env = attributes(e, env);
            let is_row = self.name(row) == "mtr";
            let cells = if is_row {
                self.children(row)
            } else {
                vec![row]
            };
            let cells: Vec<MathBox> = cells
                .into_iter()
                .map(|c| self.element(c, env, Form::Infix, None))
                .collect();
            for (i, cell) in cells.iter().enumerate() {
                match widths.get_mut(i) {
                    Some(w) => *w = w.max(cell.width),
                    None => widths.push(cell.width),
                }
            }
            laid.push((row, is_row, cells));
        }
        let mut out = self.empty(None, &Arc::default());
        out.width = widths.iter().sum();
        let mut y = 0.0;
        let mut placed_rows = Vec::with_capacity(laid.len());
        for (row, is_row, cells) in laid {
            let ascent = cells.iter().map(|c| c.ascent).fold(0.0, f32::max);
            let descent = cells.iter().map(|c| c.descent).fold(0.0, f32::max);
            let style = (self.style)(row).expect("children have styles");
            let mut line = self.empty(is_row.then_some(row), &style);
            (line.width, line.ascent, line.descent) = (out.width, ascent, descent);
            let mut x = 0.0;
            for (mut cell, &width) in cells.into_iter().zip(&widths) {
                let room = width - cell.width;
                let rtl = cell.style.direction == Direction::Rtl;
                let share = match cell.style.text_align {
                    TextAlign::Center | TextAlign::WebkitCenter => 0.5,
                    TextAlign::Right | TextAlign::WebkitRight => 1.0,
                    TextAlign::End if !rtl => 1.0,
                    TextAlign::Start if rtl => 1.0,
                    _ => 0.0,
                };
                for item in &mut cell.items {
                    item.shift(share * room, 0.0);
                }
                (cell.width, cell.ascent, cell.descent) = (width, ascent, descent);
                line.items.push(Item::Box(x, 0.0, cell));
                x += width;
            }
            placed_rows.push((y + ascent, line));
            y += ascent + descent;
        }
        let axis = font.axis();
        out.ascent = y / 2.0 + axis;
        out.descent = y / 2.0 - axis;
        for (at, row) in placed_rows {
            out.items.push(Item::Box(0.0, at - out.ascent, row));
        }
        out
    }
}

impl Font {
    fn length(&self, text: &str, own: f32) -> Option<f32> {
        length(text, self.size, self.metrics.x_height, own)
    }
}

/// How often the extenders of `parts` are used to get `to` font units, how
/// much the pieces overlap, and how long that is.
fn repeats(parts: &[MathPart], min_overlap: f32, to: f32) -> Option<(usize, f32, f32)> {
    let sum = |extender: bool| {
        let of = parts.iter().filter(|p| p.extender == extender);
        of.fold((0.0, 0.0), |(n, s), p| {
            (n + 1.0, s + f32::from(p.full_advance))
        })
    };
    let (fixed, fixed_long) = sum(false);
    let (loose, loose_long) = sum(true);
    let gain = loose_long - min_overlap * loose;
    if parts.is_empty() || loose > 0.0 && gain <= 0.0 {
        return None;
    }
    let mut count = 0.0;
    if loose > 0.0 {
        count = ((to - fixed_long + min_overlap * (fixed - 1.0)) / gain).ceil();
        count = count.clamp(0.0, (MAX_PIECES as f32 / loose).floor());
        if fixed == 0.0 {
            count = f32::max(count, 1.0);
        }
    }
    let pieces = fixed + count * loose;
    let long = fixed_long + count * loose_long;
    let mut overlap = 0.0;
    if pieces > 1.0 {
        let most = parts
            .iter()
            .flat_map(|p| [p.start_connector, p.end_connector])
            .filter(|&c| c > 0)
            .min()
            .map_or(min_overlap, f32::from);
        overlap = ((long - to) / (pieces - 1.0)).min(most).max(min_overlap);
    }
    Some((count as usize, overlap, long - overlap * (pieces - 1.0)))
}

/// `displaystyle` and `scriptlevel`.
fn attributes(e: &ElementData, mut env: Env) -> Env {
    if let Some(display) = flag(e, "displaystyle") {
        env.display = display;
    }
    if let Some(level) = e.attr("scriptlevel").map(str::trim)
        && let Ok(n) = level.parse::<i32>()
    {
        env.script = if level.starts_with(['+', '-']) {
            env.script.saturating_add(n)
        } else {
            n
        };
    }
    env
}

fn flag(e: &ElementData, name: &str) -> Option<bool> {
    match e.attr(name)? {
        v if v.eq_ignore_ascii_case("true") => Some(true),
        v if v.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// A length attribute in px; percentages are of `own`.
fn length(text: &str, em: f32, ex: f32, own: f32) -> Option<f32> {
    let text = text.trim();
    let end = text
        .find(|c: char| !matches!(c, '0'..='9' | '.' | '-' | '+'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let n: f32 = number.parse().ok()?;
    let px = match unit.to_ascii_lowercase().as_str() {
        "px" => n,
        "em" => n * em,
        "ex" => n * ex,
        "pt" => n * 4.0 / 3.0,
        "pc" => n * 16.0,
        "in" => n * 96.0,
        "cm" => n * 96.0 / 2.54,
        "mm" => n * 96.0 / 25.4,
        "q" => n * 96.0 / 101.6,
        "%" => n / 100.0 * own,
        "" if n == 0.0 => 0.0,
        _ => return None,
    };
    Some(px.clamp(-1e6, 1e6))
}

fn placed(shaped: &ShapedText, from: &[usize]) -> Vec<PositionedGlyph> {
    let mut pen = 0.0;
    let place = |g: &lumen_common::text::ShapedGlyph| {
        let at = from.get(g.cluster as usize).copied().unwrap_or(0);
        let out = PositionedGlyph {
            font: g.font,
            glyph_id: g.glyph_id,
            cluster: at.min(usize::from(u16::MAX)) as u16,
            x: pen + g.x_offset,
            y: g.y_offset,
        };
        pen += g.x_advance;
        out
    };
    shaped.glyphs.iter().map(place).collect()
}

impl MathBox {
    /// With the border and padding of its style around it.
    fn edged(mut self) -> MathBox {
        let s = &self.style;
        let (b, p) = (s.border_width, s.padding);
        self.border = EdgeSizes {
            top: b.top,
            right: b.right,
            bottom: b.bottom,
            left: b.left,
        };
        self.padding = EdgeSizes {
            top: p.top.resolve(0.0),
            right: p.right.resolve(0.0),
            bottom: p.bottom.resolve(0.0),
            left: p.left.resolve(0.0),
        };
        let left = self.border.left + self.padding.left;
        if left != 0.0 {
            for item in &mut self.items {
                item.shift(left, 0.0);
            }
        }
        self.width += left + self.border.right + self.padding.right;
        self.ascent += self.border.top + self.padding.top;
        self.descent += self.border.bottom + self.padding.bottom;
        self
    }
}

impl Item {
    fn shift(&mut self, dx: f32, dy: f32) {
        match self {
            Item::Box(x, y, _) => {
                *x += dx;
                *y += dy;
            }
            Item::Rule(r) => {
                r.x += dx;
                r.y += dy;
            }
            Item::Text(t) => {
                t.baseline += dy;
                for g in &mut t.glyphs {
                    g.x += dx;
                    g.y += dy;
                }
            }
        }
    }
}

impl Emitter<'_> {
    /// The inside of `math`, its baseline starting at (`x`, `y`).
    pub(crate) fn emit_math(
        &mut self,
        math: &MathBox,
        parent: FragmentId,
        at: Point,
        x: f32,
        y: f32,
    ) {
        let fragment = |node, style: &Arc<ComputedStyle>, rect, kind| Fragment {
            node,
            style: style.clone(),
            rect,
            border: EdgeSizes::ZERO,
            padding: EdgeSizes::ZERO,
            kind,
            margin: EdgeSizes::ZERO,
            sub: [0; 4],
            children: Vec::new(),
        };
        for item in &math.items {
            match item {
                Item::Box(dx, dy, b) => {
                    let (x, y) = (x + dx, y + dy);
                    let rect = Rect::new(x, y - b.ascent, b.width, b.ascent + b.descent);
                    let own = self.push_at(
                        parent,
                        at,
                        Fragment {
                            border: b.border,
                            padding: b.padding,
                            ..fragment(b.node, &b.style, rect, FragmentKind::Box)
                        },
                    );
                    self.emit_math(b, own, at, x, y);
                }
                Item::Rule(r) => {
                    let mut line = ComputedStyle::inherit_from(&math.style);
                    line.display = Display::Block;
                    line.background_color = math.style.color;
                    let rect = Rect::new(x + r.x, y + r.y, r.width, r.height);
                    self.push_at(
                        parent,
                        at,
                        fragment(None, &Arc::new(line), rect, FragmentKind::Box),
                    );
                }
                Item::Text(t) => {
                    let mut glyphs = t.glyphs.clone();
                    for g in &mut glyphs {
                        g.x += x;
                        g.y += y;
                    }
                    let baseline = y + t.baseline;
                    let rect = Rect::new(
                        x,
                        baseline - t.metrics.ascent,
                        math.width,
                        t.metrics.ascent + t.metrics.descent,
                    );
                    let text = TextFragment {
                        font_size: t.size,
                        metrics: t.metrics,
                        baseline,
                        glyphs,
                        text_range: t.range.clone(),
                        bidi_level: 0,
                        turn: 0,
                        sub: 0,
                    };
                    self.push_at(
                        parent,
                        at,
                        fragment(t.node, &math.style, rect, FragmentKind::Text(text)),
                    );
                }
            }
        }
    }
}
