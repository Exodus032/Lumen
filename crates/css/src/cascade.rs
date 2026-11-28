//! Selector matching, cascade, custom properties / `var()`, inheritance and
//! computed values for a whole document, with style sharing.
//!
//! Style sharing: an element's computed style is a pure function of its
//! parent's computed style (and custom properties), the rules it matched
//! (with their specificities) and its `style` attribute. Elements with an
//! equal key reuse the same `Arc<ComputedStyle>`; the cache lives only for
//! one `compute_styles` call.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use cssparser::{ParseError, Parser, Token};
use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, NodeId};
use lumen_common::geom::Edges;
use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, CornerRadius, Display, Float, FontWeight, LengthPercentage,
    LengthPercentageAuto, LineHeight, MediaContext, Position, StyleMap, StyleOrigin,
    TextDecorationLine, TrackSize, VerticalAlign,
};

use crate::hints::presentational_hints;
use crate::properties::{
    ALL_PROPS, Expanded, LineHeightSpec, PROP_COUNT, Prop, PropName, TrackSpec, Unparsed,
    VAlignSpec, Value, ValueCtx, WeightSpec, Wide, parse_value_text,
};
use crate::selectors::{BucketKey, MatchCtx};
use crate::sheet::{CustomDecl, CustomValue, DeclBlock, Sheet, StyleRule, parse_declaration_list};
use crate::values::{Len, LenCtx, LenSpec, PResult, Unit, fail, lower};

/// Computed custom properties of an element (`--name` → token text).
type CustomMap = HashMap<Arc<str>, Arc<str>>;

/// CSS initial values (`ComputedStyle::default()` plus `border-width: medium`).
static INITIAL: LazyLock<ComputedStyle> = LazyLock::new(|| ComputedStyle {
    border_width: Edges::all(3.0),
    ..ComputedStyle::default()
});

fn initial_style() -> &'static ComputedStyle {
    &INITIAL
}

fn origin_level(o: StyleOrigin) -> u8 {
    match o {
        StyleOrigin::UserAgent => 0,
        StyleOrigin::User => 1,
        StyleOrigin::Author => 2,
    }
}

const AUTHOR: u8 = 2;

/// A rule that survived media filtering.
struct RuleRef<'a> {
    rule: &'a StyleRule,
    origin: u8,
}

#[derive(Clone, Copy)]
struct Entry {
    rule: u32,
    sel: u32,
}

/// Rules bucketed by the subject compound's id / class / tag.
#[derive(Default)]
struct Index<'a> {
    ids: HashMap<Cow<'a, str>, Vec<Entry>>,
    classes: HashMap<Cow<'a, str>, Vec<Entry>>,
    tags: HashMap<&'a str, Vec<Entry>>,
    universal: Vec<Entry>,
}

impl<'a> Index<'a> {
    fn build(rules: &[RuleRef<'a>], quirks: bool) -> Index<'a> {
        let mut index = Index::default();
        let key = |s: &'a str| {
            if quirks {
                Cow::Owned(s.to_ascii_lowercase())
            } else {
                Cow::Borrowed(s)
            }
        };
        for (ri, r) in rules.iter().enumerate() {
            for (si, sel) in r.rule.selectors.iter().enumerate() {
                let e = Entry {
                    rule: ri as u32,
                    sel: si as u32,
                };
                match sel.bucket_key() {
                    BucketKey::Id(id) => index.ids.entry(key(id)).or_default().push(e),
                    BucketKey::Class(c) => index.classes.entry(key(c)).or_default().push(e),
                    BucketKey::Tag(t) => index.tags.entry(t).or_default().push(e),
                    BucketKey::Universal => index.universal.push(e),
                }
            }
        }
        index
    }

    fn for_candidates(&self, el: &ElementData, quirks: bool, mut f: impl FnMut(Entry)) {
        let key = |s: &str| -> String {
            if quirks {
                s.to_ascii_lowercase()
            } else {
                s.to_owned()
            }
        };
        if let Some(id) = el.id() {
            let list = if quirks {
                self.ids.get(key(id).as_str())
            } else {
                self.ids.get(id)
            };
            list.into_iter().flatten().copied().for_each(&mut f);
        }
        for c in el.classes() {
            let list = if quirks {
                self.classes.get(key(c).as_str())
            } else {
                self.classes.get(c)
            };
            list.into_iter().flatten().copied().for_each(&mut f);
        }
        if let Some(list) = self.tags.get(&*lower(&el.name)) {
            list.iter().copied().for_each(&mut f);
        }
        self.universal.iter().copied().for_each(f);
    }
}

/// One matched declaration block with its cascade position.
#[derive(Clone, Copy)]
struct Matched<'a> {
    block: &'a DeclBlock,
    origin: u8,
}

/// Style-sharing cache key.
#[derive(Hash, PartialEq, Eq)]
struct ShareKey<'d> {
    parent: usize,
    parent_customs: usize,
    rules: Vec<(u32, u32)>,
    inline: Option<&'d str>,
}

/// Compute styles for every connected element of `doc`.
pub(crate) fn compute_styles(doc: &Document, sheets: &[&Sheet], media: &MediaContext) -> StyleMap {
    // 1. Media filtering (memoized per @media chain).
    let mut memo: HashMap<*const crate::sheet::MediaChain, bool> = HashMap::new();
    let mut rules = Vec::new();
    for sheet in sheets {
        let origin = origin_level(sheet.origin);
        for rule in &sheet.rules {
            let ok = match &rule.media {
                None => true,
                Some(chain) => *memo
                    .entry(Arc::as_ptr(chain))
                    .or_insert_with(|| chain.matches(media)),
            };
            if ok {
                rules.push(RuleRef { rule, origin });
            }
        }
    }
    let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let index = Index::build(&rules, quirks);
    let mctx = MatchCtx { doc, quirks };
    let base = doc.base_url();

    let mut ctx = Ctx {
        doc,
        rules: &rules,
        index: &index,
        mctx: &mctx,
        base: &base,
        media,
        quirks,
        root_font: 16.0,
        cache: HashMap::new(),
        matched_buf: Vec::new(),
        empty_customs: Arc::new(CustomMap::new()),
    };

    let mut map = StyleMap::new(doc.len());
    let mut customs: Vec<Option<Arc<CustomMap>>> = vec![None; doc.len()];
    let mut stack: Vec<NodeId> = doc.children(doc.root()).collect();
    stack.reverse();
    let mut children = Vec::new();
    while let Some(id) = stack.pop() {
        let Some(el) = doc.element(id) else { continue };
        let parent = doc.node(id).parent().filter(|&p| doc.node(p).is_element());
        let parent_style = parent.and_then(|p| map.get(p).cloned());
        let parent_customs = parent.and_then(|p| customs[p.index()].clone());
        let (style, cmap) =
            ctx.style_element(id, el, parent_style.as_ref(), parent_customs.as_ref());
        if parent.is_none() && doc.node(id).parent() == Some(NodeId::ROOT) {
            ctx.root_font = style.font_size;
        }
        let displayed = style.display != Display::None;
        map.set(id, style);
        if displayed {
            customs[id.index()] = Some(cmap);
            children.clear();
            children.extend(doc.children(id));
            stack.extend(children.iter().rev());
        }
    }
    map
}

struct Ctx<'a> {
    doc: &'a Document,
    rules: &'a [RuleRef<'a>],
    index: &'a Index<'a>,
    mctx: &'a MatchCtx<'a>,
    base: &'a Url,
    media: &'a MediaContext,
    quirks: bool,
    root_font: f32,
    cache: HashMap<ShareKey<'a>, (Arc<ComputedStyle>, Arc<CustomMap>)>,
    matched_buf: Vec<(u32, u32)>,
    empty_customs: Arc<CustomMap>,
}

impl<'a> Ctx<'a> {
    fn style_element(
        &mut self,
        id: NodeId,
        el: &'a ElementData,
        parent: Option<&Arc<ComputedStyle>>,
        parent_customs: Option<&Arc<CustomMap>>,
    ) -> (Arc<ComputedStyle>, Arc<CustomMap>) {
        // Selector matching.
        let mut buf = std::mem::take(&mut self.matched_buf);
        buf.clear();
        let rules = self.rules;
        let mctx = self.mctx;
        self.index.for_candidates(el, self.quirks, |e| {
            let sel = &rules[e.rule as usize].rule.selectors[e.sel as usize];
            if mctx.matches(sel, id) {
                buf.push((e.rule, sel.specificity));
            }
        });
        // One entry per rule (highest matching specificity), in cascade order.
        buf.sort_unstable_by_key(|&(r, s)| (r, std::cmp::Reverse(s)));
        buf.dedup_by_key(|e| e.0);
        buf.sort_unstable_by_key(|&(r, s)| (rules[r as usize].origin, s, r));

        let inline = el.attr("style").filter(|s| !s.trim().is_empty());
        let hints = presentational_hints(self.doc, id, el, self.base);

        let parent_customs = parent_customs.unwrap_or(&self.empty_customs).clone();
        let key = hints.is_none().then(|| ShareKey {
            parent: parent.map_or(0, |p| Arc::as_ptr(p) as usize),
            parent_customs: Arc::as_ptr(&parent_customs) as usize,
            rules: buf.clone(),
            inline,
        });
        if let Some(k) = &key
            && let Some(hit) = self.cache.get(k)
        {
            self.matched_buf = buf;
            return hit.clone();
        }

        let inline_block = inline.map(|s| parse_declaration_list(s, Some(self.base)));
        let mut matched: Vec<Matched<'_>> = Vec::with_capacity(buf.len() + 2);
        // Presentational hints: author level, specificity 0, before author rules.
        let first_author = buf
            .iter()
            .position(|&(r, _)| rules[r as usize].origin == AUTHOR)
            .unwrap_or(buf.len());
        for (i, &(r, _)) in buf.iter().enumerate() {
            if i == first_author
                && let Some(h) = &hints
            {
                matched.push(Matched {
                    block: h,
                    origin: AUTHOR,
                });
            }
            let rr = &rules[r as usize];
            matched.push(Matched {
                block: &rr.rule.block,
                origin: rr.origin,
            });
        }
        if first_author == buf.len()
            && let Some(h) = &hints
        {
            matched.push(Matched {
                block: h,
                origin: AUTHOR,
            });
        }
        if let Some(b) = &inline_block {
            matched.push(Matched {
                block: b,
                origin: AUTHOR,
            });
        }

        let customs = compute_customs(&parent_customs, &matched);
        let is_root = self.doc.node(id).parent() == Some(NodeId::ROOT);
        let parent_style: &ComputedStyle = parent.map_or(initial_style(), |p| p);
        let style = Builder::new(parent_style, is_root, self, &customs).build(&matched);
        let style = Arc::new(style);
        let customs = if customs.is_empty() && parent_customs.is_empty() {
            parent_customs
        } else {
            customs
        };
        self.matched_buf = buf;
        if let Some(k) = key {
            self.cache.insert(k, (style.clone(), customs.clone()));
        }
        (style, customs)
    }
}

// ---------------------------------------------------------------------------
// Custom properties and var() substitution
// ---------------------------------------------------------------------------

fn compute_customs(parent: &Arc<CustomMap>, matched: &[Matched<'_>]) -> Arc<CustomMap> {
    // Cascade: normal declarations in order, then important ones.
    let mut winners: Vec<&CustomDecl> = Vec::new();
    for important in [false, true] {
        for m in matched {
            for d in m.block.customs.iter().filter(|d| d.important == important) {
                match winners.iter_mut().find(|w| w.name == d.name) {
                    Some(w) => *w = d,
                    None => winners.push(d),
                }
            }
        }
    }
    if winners.is_empty() {
        return parent.clone();
    }
    let mut map: CustomMap = (**parent).clone();
    let mut pending: HashMap<Arc<str>, Arc<str>> = HashMap::new();
    for d in winners {
        match &d.value {
            CustomValue::Tokens(t) => {
                if contains_substitution(t) {
                    map.remove(&d.name);
                    pending.insert(d.name.clone(), t.clone());
                } else {
                    map.insert(d.name.clone(), t.clone());
                }
            }
            CustomValue::Wide(Wide::Initial) => {
                map.remove(&d.name);
            }
            CustomValue::Wide(_) => match parent.get(&d.name) {
                Some(v) => {
                    map.insert(d.name.clone(), v.clone());
                }
                None => {
                    map.remove(&d.name);
                }
            },
        }
    }
    if !pending.is_empty() {
        let mut r = CustomResolver {
            base: &map,
            pending: &pending,
            done: HashMap::new(),
            stack: Vec::new(),
            cyclic: Vec::new(),
        };
        let names: Vec<Arc<str>> = pending.keys().cloned().collect();
        for n in &names {
            r.resolve(n);
        }
        let done = std::mem::take(&mut r.done);
        for (name, v) in done {
            match v {
                Some(v) => map.insert(name, v),
                None => map.remove(&name),
            };
        }
    }
    Arc::new(map)
}

fn contains_substitution(text: &str) -> bool {
    let l = text.to_ascii_lowercase();
    l.contains("var(") || l.contains("env(")
}

struct CustomResolver<'m> {
    base: &'m CustomMap,
    pending: &'m HashMap<Arc<str>, Arc<str>>,
    done: HashMap<Arc<str>, Option<Arc<str>>>,
    stack: Vec<Arc<str>>,
    cyclic: Vec<Arc<str>>,
}

impl CustomResolver<'_> {
    fn resolve(&mut self, name: &str) -> Option<Arc<str>> {
        if let Some(v) = self.done.get(name) {
            return v.clone();
        }
        if let Some(pos) = self.stack.iter().position(|n| &**n == name) {
            let cycle: Vec<Arc<str>> = self.stack[pos..].to_vec();
            self.cyclic.extend(cycle);
            return None;
        }
        let (key, text) = self
            .pending
            .get_key_value(name)
            .map(|(k, v)| (k.clone(), v.clone()))?;
        self.stack.push(key.clone());
        let out = substitute(&text, &mut |r| self.lookup(r));
        self.stack.pop();
        let out = if self.cyclic.contains(&key) {
            None
        } else {
            out.map(Arc::from)
        };
        self.done.insert(key, out.clone());
        out
    }

    fn lookup(&mut self, name: &str) -> Option<Arc<str>> {
        if self.pending.contains_key(name) {
            self.resolve(name)
        } else {
            self.base.get(name).cloned()
        }
    }
}

/// Replace `var()`/`env()` in `text`; `None` if a reference without
/// fallback is missing (invalid at computed-value time).
pub(crate) fn substitute(
    text: &str,
    lookup: &mut dyn FnMut(&str) -> Option<Arc<str>>,
) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16);
    let mut input = Parser::new(text);
    subst_into(&mut input, &mut out, lookup).ok()?;
    Some(out)
}

fn subst_into(
    input: &mut Parser<'_>,
    out: &mut String,
    lookup: &mut dyn FnMut(&str) -> Option<Arc<str>>,
) -> PResult<()> {
    loop {
        let start = input.position();
        let tok = match input.next_including_whitespace_and_comments() {
            Ok(t) => t.clone(),
            Err(_) => return Ok(()),
        };
        match &tok {
            Token::Function(name) if matches!(&*lower(name), "var" | "env") => {
                let is_var = name.eq_ignore_ascii_case("var");
                let piece = input.parse_nested_block(|i| -> PResult<Option<String>> {
                    let refname = i.expect_ident()?.clone();
                    let value = if is_var && refname.starts_with("--") {
                        lookup(&refname)
                    } else {
                        None
                    };
                    if i.try_parse(|i| i.expect_comma()).is_ok() {
                        if let Some(v) = value {
                            while i.next().is_ok() {}
                            return Ok(Some(v.to_string()));
                        }
                        let mut fb = String::new();
                        subst_into(i, &mut fb, lookup)?;
                        return Ok(Some(fb));
                    }
                    i.expect_exhausted()?;
                    Ok(value.map(|v| v.to_string()))
                })?;
                let Some(piece) = piece else { return fail() };
                // Empty comments keep token boundaries (`var(--a)px` ≠ `1px`).
                out.push_str("/**/");
                out.push_str(piece.trim());
                out.push_str("/**/");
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
                input.parse_nested_block(|i| -> Result<(), ParseError<()>> {
                    subst_into(i, out, lookup)
                })?;
                out.push_str(close);
            }
            _ => out.push_str(input.slice_from(start)),
        }
    }
}

// ---------------------------------------------------------------------------
// Computed values
// ---------------------------------------------------------------------------

/// Per-element state not representable in `ComputedStyle` while building it.
struct Flags {
    /// Border color sides still at their initial `currentColor`.
    border_color_current: [bool; 4],
    /// Own `text-decoration-line`.
    own_deco: Option<TextDecorationLine>,
    /// Own `text-decoration-color`.
    deco_color: Option<Color>,
    /// Percentage parts of border radii (resolved in `finish`).
    radius_pct: [f32; 4],
}

struct Builder<'b, 'a> {
    parent: &'b ComputedStyle,
    is_root: bool,
    ctx: &'b Ctx<'a>,
    customs: &'b CustomMap,
    s: ComputedStyle,
    f: Flags,
}

fn side(p: Prop) -> usize {
    use Prop as P;
    match p {
        P::Top
        | P::MarginTop
        | P::PaddingTop
        | P::BorderTopWidth
        | P::BorderTopStyle
        | P::BorderTopColor => 0,
        P::Right
        | P::MarginRight
        | P::PaddingRight
        | P::BorderRightWidth
        | P::BorderRightStyle
        | P::BorderRightColor => 1,
        P::Bottom
        | P::MarginBottom
        | P::PaddingBottom
        | P::BorderBottomWidth
        | P::BorderBottomStyle
        | P::BorderBottomColor => 2,
        P::BorderTopLeftRadius => 0,
        P::BorderTopRightRadius => 1,
        P::BorderBottomRightRadius => 2,
        P::BorderBottomLeftRadius => 3,
        _ => 3,
    }
}

fn edge<T>(e: &mut Edges<T>, i: usize) -> &mut T {
    match i {
        0 => &mut e.top,
        1 => &mut e.right,
        2 => &mut e.bottom,
        _ => &mut e.left,
    }
}

fn edge_get<T: Copy>(e: &Edges<T>, i: usize) -> T {
    match i {
        0 => e.top,
        1 => e.right,
        2 => e.bottom,
        _ => e.left,
    }
}

/// Copy the computed value of `prop` from `src` into `dst`.
fn copy_prop(prop: Prop, dst: &mut ComputedStyle, src: &ComputedStyle) {
    use Prop as P;
    let i = side(prop);
    match prop {
        P::Display => dst.display = src.display,
        P::Position => dst.position = src.position,
        P::Float => dst.float = src.float,
        P::Clear => dst.clear = src.clear,
        P::BoxSizing => dst.box_sizing = src.box_sizing,
        P::OverflowX => dst.overflow_x = src.overflow_x,
        P::OverflowY => dst.overflow_y = src.overflow_y,
        P::Visibility => dst.visibility = src.visibility,
        P::Opacity => dst.opacity = src.opacity,
        P::ZIndex => dst.z_index = src.z_index,
        P::Top | P::Right | P::Bottom | P::Left => {
            *edge(&mut dst.inset, i) = edge_get(&src.inset, i)
        }
        P::Width => dst.width = src.width,
        P::Height => dst.height = src.height,
        P::MinWidth => dst.min_width = src.min_width,
        P::MinHeight => dst.min_height = src.min_height,
        P::MaxWidth => dst.max_width = src.max_width,
        P::MaxHeight => dst.max_height = src.max_height,
        P::AspectRatio => dst.aspect_ratio = src.aspect_ratio,
        P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => {
            *edge(&mut dst.margin, i) = edge_get(&src.margin, i)
        }
        P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
            *edge(&mut dst.padding, i) = edge_get(&src.padding, i)
        }
        P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth => {
            *edge(&mut dst.border_width, i) = edge_get(&src.border_width, i)
        }
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            *edge(&mut dst.border_style, i) = edge_get(&src.border_style, i)
        }
        P::BorderTopColor | P::BorderRightColor | P::BorderBottomColor | P::BorderLeftColor => {
            *edge(&mut dst.border_color, i) = edge_get(&src.border_color, i)
        }
        P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius => dst.border_radius[i] = src.border_radius[i],
        P::BackgroundColor => dst.background_color = src.background_color,
        P::BackgroundImage => dst.background_image.clone_from(&src.background_image),
        P::Color => dst.color = src.color,
        P::FontFamily => dst.font_family = src.font_family.clone(),
        P::FontSize => dst.font_size = src.font_size,
        P::FontWeight => dst.font_weight = src.font_weight,
        P::FontStyle => dst.font_style = src.font_style,
        P::LineHeight => dst.line_height = src.line_height,
        P::LetterSpacing => dst.letter_spacing = src.letter_spacing,
        P::WordSpacing => dst.word_spacing = src.word_spacing,
        P::TextAlign => dst.text_align = src.text_align,
        P::TextDecorationLine => dst.text_decoration_line = src.text_decoration_line,
        P::TextDecorationColor => dst.text_decoration_color = src.text_decoration_color,
        P::TextTransform => dst.text_transform = src.text_transform,
        P::TextIndent => dst.text_indent = src.text_indent,
        P::WhiteSpace => dst.white_space = src.white_space,
        P::VerticalAlign => dst.vertical_align = src.vertical_align,
        P::ListStyleType => dst.list_style_type = src.list_style_type,
        P::ListStylePosition => dst.list_style_position = src.list_style_position,
        P::Cursor => dst.cursor = src.cursor,
        P::FlexDirection => dst.flex_direction = src.flex_direction,
        P::FlexWrap => dst.flex_wrap = src.flex_wrap,
        P::FlexGrow => dst.flex_grow = src.flex_grow,
        P::FlexShrink => dst.flex_shrink = src.flex_shrink,
        P::FlexBasis => dst.flex_basis = src.flex_basis,
        P::Order => dst.order = src.order,
        P::JustifyContent => dst.justify_content = src.justify_content,
        P::AlignContent => dst.align_content = src.align_content,
        P::AlignItems => dst.align_items = src.align_items,
        P::AlignSelf => dst.align_self = src.align_self,
        P::RowGap => dst.row_gap = src.row_gap,
        P::ColumnGap => dst.column_gap = src.column_gap,
        P::GridTemplateColumns => dst
            .grid_template_columns
            .clone_from(&src.grid_template_columns),
        P::GridTemplateRows => dst.grid_template_rows.clone_from(&src.grid_template_rows),
        P::GridColumnStart => dst.grid_column_start = src.grid_column_start,
        P::GridColumnEnd => dst.grid_column_end = src.grid_column_end,
        P::GridRowStart => dst.grid_row_start = src.grid_row_start,
        P::GridRowEnd => dst.grid_row_end = src.grid_row_end,
    }
}

/// Winning declaration per longhand.
type Winners<'m> = [Option<(&'m Value, u8)>; PROP_COUNT];

/// Cascade `matched` (already in ascending origin/specificity/order) for
/// origins `< origin_limit`.
fn cascade<'m>(matched: &[Matched<'m>], origin_limit: u8) -> Winners<'m> {
    let mut w: Winners<'m> = [None; PROP_COUNT];
    for m in matched.iter().filter(|m| m.origin < origin_limit) {
        for d in m.block.decls.iter().filter(|d| !d.important) {
            w[d.prop as usize] = Some((&d.value, m.origin));
        }
    }
    // Important declarations: reverse origin order (UA important wins).
    for origin in (0..origin_limit).rev() {
        for m in matched.iter().filter(|m| m.origin == origin) {
            for d in m.block.decls.iter().filter(|d| d.important) {
                w[d.prop as usize] = Some((&d.value, m.origin));
            }
        }
    }
    w
}

impl<'b, 'a> Builder<'b, 'a> {
    fn new(
        parent: &'b ComputedStyle,
        is_root: bool,
        ctx: &'b Ctx<'a>,
        customs: &'b CustomMap,
    ) -> Self {
        let mut s = ComputedStyle::inherit_from(parent);
        s.border_width = Edges::all(3.0);
        Builder {
            parent,
            is_root,
            ctx,
            customs,
            s,
            f: Flags {
                border_color_current: [true; 4],
                own_deco: None,
                deco_color: None,
                radius_pct: [0.0; 4],
            },
        }
    }

    /// Length context for the element's own properties (`em` = own font
    /// size; on the root, `rem` is its own font size too).
    fn lctx(&self) -> LenCtx {
        LenCtx {
            em: self.s.font_size,
            rem: if self.is_root {
                self.s.font_size
            } else {
                self.ctx.root_font
            },
            vw: self.ctx.media.viewport.width,
            vh: self.ctx.media.viewport.height,
        }
    }

    fn build(mut self, matched: &[Matched<'_>]) -> ComputedStyle {
        let winners = cascade(matched, 3);
        let mut shorthand_cache: Vec<(*const Unparsed, Option<Expanded>)> = Vec::new();
        // `color` and `font-size` first: other values depend on them.
        let order = [Prop::Color, Prop::FontSize].into_iter().chain(
            ALL_PROPS
                .iter()
                .copied()
                .filter(|p| !matches!(p, Prop::Color | Prop::FontSize)),
        );
        for prop in order {
            let Some((value, origin)) = winners[prop as usize] else {
                continue;
            };
            let mut owned: Option<Value> = None;
            let mut value = value;
            if let Value::Wide(Wide::Revert) = value {
                // Roll back to the cascade of the lower origins.
                match (origin > 0)
                    .then(|| cascade(matched, origin)[prop as usize])
                    .flatten()
                {
                    Some((v, _)) if !matches!(v, Value::Wide(Wide::Revert)) => value = v,
                    _ => {
                        self.apply_wide(prop, Wide::Unset);
                        continue;
                    }
                }
            }
            if let Value::Unparsed(u) = value {
                owned = Some(
                    self.resolve_unparsed(prop, u, &mut shorthand_cache)
                        .unwrap_or(Value::Wide(Wide::Unset)),
                );
            }
            let v = owned.as_ref().unwrap_or(value);
            match v {
                Value::Wide(w) => {
                    let w = if *w == Wide::Revert { Wide::Unset } else { *w };
                    self.apply_wide(prop, w);
                }
                v => self.apply(prop, v),
            }
        }
        self.finish()
    }

    fn resolve_unparsed(
        &self,
        prop: Prop,
        u: &Arc<Unparsed>,
        cache: &mut Vec<(*const Unparsed, Option<Expanded>)>,
    ) -> Option<Value> {
        let ptr = Arc::as_ptr(u);
        let pos = match cache.iter().position(|(p, _)| *p == ptr) {
            Some(pos) => pos,
            None => {
                let customs = self.customs;
                let parsed =
                    substitute(&u.text, &mut |n| customs.get(n).cloned()).and_then(|text| {
                        let name = match u.shorthand {
                            Some(s) => PropName::Short(s),
                            None => PropName::Long(prop),
                        };
                        parse_value_text(
                            name,
                            &text,
                            &ValueCtx {
                                base: u.base.as_ref(),
                            },
                        )
                        .ok()
                    });
                cache.push((ptr, parsed));
                cache.len() - 1
            }
        };
        cache[pos]
            .1
            .as_ref()?
            .iter()
            .find(|(p, _)| *p == prop)
            .map(|(_, v)| v.clone())
    }

    fn apply_wide(&mut self, prop: Prop, w: Wide) {
        let inherit = match w {
            Wide::Inherit => true,
            Wide::Initial => false,
            Wide::Unset | Wide::Revert => prop.inherited(),
        };
        let src = if inherit {
            self.parent
        } else {
            initial_style()
        };
        copy_prop(prop, &mut self.s, src);
        match prop {
            Prop::BorderTopColor
            | Prop::BorderRightColor
            | Prop::BorderBottomColor
            | Prop::BorderLeftColor => {
                self.f.border_color_current[side(prop)] = !inherit;
            }
            Prop::TextDecorationLine => {
                self.f.own_deco = (w == Wide::Inherit).then_some(self.parent.text_decoration_line);
            }
            Prop::TextDecorationColor => {
                self.f.deco_color =
                    (w == Wide::Inherit).then_some(self.parent.text_decoration_color);
            }
            Prop::BorderTopLeftRadius
            | Prop::BorderTopRightRadius
            | Prop::BorderBottomRightRadius
            | Prop::BorderBottomLeftRadius => self.f.radius_pct[side(prop)] = 0.0,
            _ => {}
        }
    }

    /// `<length-percentage> | auto` → computed. Mixed `px + %` (from calc)
    /// is approximated as a percentage using the viewport width.
    fn lpa(&self, spec: &LenSpec) -> LengthPercentageAuto {
        if let LenSpec::Len(Len {
            v,
            unit: Unit::Percent,
        }) = spec
        {
            return LengthPercentageAuto::Percent(*v);
        }
        match spec.eval(&self.lctx()) {
            None => LengthPercentageAuto::Auto,
            Some((px, 0.0)) => LengthPercentageAuto::Px(px),
            Some((0.0, pct)) => LengthPercentageAuto::Percent(pct),
            Some((px, pct)) => {
                let vw = self.ctx.media.viewport.width;
                if vw > 0.0 {
                    LengthPercentageAuto::Percent(pct + px / vw)
                } else {
                    LengthPercentageAuto::Percent(pct)
                }
            }
        }
    }

    fn lp(&self, spec: &LenSpec) -> LengthPercentage {
        match self.lpa(spec) {
            LengthPercentageAuto::Auto => LengthPercentage::ZERO,
            LengthPercentageAuto::Px(v) => LengthPercentage::Px(v),
            LengthPercentageAuto::Percent(p) => LengthPercentage::Percent(p),
            LengthPercentageAuto::Calc(c) => LengthPercentage::Calc(c),
        }
    }

    fn px(&self, spec: &LenSpec, basis: f32) -> f32 {
        spec.px(&self.lctx(), basis)
    }

    fn track(&self, t: &TrackSpec) -> TrackSize {
        match t {
            TrackSpec::Auto => TrackSize::Auto,
            TrackSpec::Fr(f) => TrackSize::Fr(*f),
            TrackSpec::MinContent => TrackSize::MinContent,
            TrackSpec::MaxContent => TrackSize::MaxContent,
            TrackSpec::MinMax(a, b) => {
                TrackSize::MinMax(Box::new(self.track(a)), Box::new(self.track(b)))
            }
            TrackSpec::Len(l) => match self.lpa(l) {
                LengthPercentageAuto::Auto => TrackSize::Auto,
                LengthPercentageAuto::Px(v) => TrackSize::Px(v),
                LengthPercentageAuto::Percent(p) => TrackSize::Percent(p),
                LengthPercentageAuto::Calc(_) => TrackSize::Auto,
            },
        }
    }

    fn apply(&mut self, prop: Prop, v: &Value) {
        use Prop as P;
        use Value as V;
        let i = side(prop);
        let s = &mut self.s;
        match (prop, v) {
            (P::Display, V::Display(d)) => s.display = *d,
            (P::Position, V::Position(p)) => s.position = *p,
            (P::Float, V::Float(f)) => s.float = *f,
            (P::Clear, V::Clear(c)) => s.clear = *c,
            (P::BoxSizing, V::BoxSizing(b)) => s.box_sizing = *b,
            (P::OverflowX, V::Overflow(o)) => s.overflow_x = *o,
            (P::OverflowY, V::Overflow(o)) => s.overflow_y = *o,
            (P::Visibility, V::Visibility(x)) => s.visibility = *x,
            (P::Opacity, V::Number(n)) => s.opacity = n.clamp(0.0, 1.0),
            (P::ZIndex, V::ZIndex(z)) => s.z_index = *z,
            (P::Top | P::Right | P::Bottom | P::Left, V::Length(l)) => {
                let c = self.lpa(l);
                *edge(&mut self.s.inset, i) = c;
            }
            (P::Width, V::Length(l)) => self.s.width = self.lpa(l),
            (P::Height, V::Length(l)) => self.s.height = self.lpa(l),
            (P::MinWidth, V::Length(l)) => self.s.min_width = self.lpa(l),
            (P::MinHeight, V::Length(l)) => self.s.min_height = self.lpa(l),
            (P::MaxWidth, V::Length(l)) => self.s.max_width = self.lpa(l),
            (P::MaxHeight, V::Length(l)) => self.s.max_height = self.lpa(l),
            (P::AspectRatio, V::AspectRatio(a)) => s.aspect_ratio = *a,
            (P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft, V::Length(l)) => {
                let c = self.lpa(l);
                *edge(&mut self.s.margin, i) = c;
            }
            (P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft, V::Length(l)) => {
                let c = self.lp(l);
                *edge(&mut self.s.padding, i) = c;
            }
            (
                P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth,
                V::Length(l),
            ) => {
                let c = self.px(l, 0.0).max(0.0);
                *edge(&mut self.s.border_width, i) = c;
            }
            (
                P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle,
                V::BorderStyle(b),
            ) => *edge(&mut s.border_style, i) = *b,
            (
                P::BorderTopColor | P::BorderRightColor | P::BorderBottomColor | P::BorderLeftColor,
                V::Color(c),
            ) => {
                *edge(&mut s.border_color, i) = c.resolve(s.color);
                self.f.border_color_current[i] = false;
            }
            (
                P::BorderTopLeftRadius
                | P::BorderTopRightRadius
                | P::BorderBottomRightRadius
                | P::BorderBottomLeftRadius,
                V::Length(l),
            ) => {
                let (px, pct) = l.eval(&self.lctx()).unwrap_or((0.0, 0.0));
                self.s.border_radius[i] = CornerRadius::px(px.max(0.0));
                self.f.radius_pct[i] = pct.max(0.0);
            }
            (P::BackgroundColor, V::Color(c)) => s.background_color = c.resolve(s.color),
            (P::BackgroundImage, V::Image(u)) => s.background_image = u.as_deref().cloned(),
            (P::Color, V::Color(c)) => s.color = c.resolve(self.parent.color),
            (P::FontFamily, V::FontFamily(f)) => s.font_family = f.clone(),
            (P::FontSize, V::Length(l)) => {
                let pf = self.parent.font_size;
                let lctx = LenCtx {
                    em: pf,
                    rem: if self.is_root {
                        16.0
                    } else {
                        self.ctx.root_font
                    },
                    ..self.lctx()
                };
                self.s.font_size = l.px(&lctx, pf).max(0.0);
            }
            (P::FontWeight, V::FontWeight(w)) => {
                let p = self.parent.font_weight.0;
                s.font_weight = FontWeight(match w {
                    WeightSpec::Abs(n) => *n,
                    WeightSpec::Bolder => match p {
                        0..350 => 400,
                        350..550 => 700,
                        _ => 900,
                    },
                    WeightSpec::Lighter => match p {
                        0..100 => p,
                        100..550 => 100,
                        550..750 => 400,
                        _ => 700,
                    },
                });
            }
            (P::FontStyle, V::FontStyle(f)) => s.font_style = *f,
            (P::LineHeight, V::LineHeight(l)) => {
                let fs = self.s.font_size;
                self.s.line_height = match l {
                    LineHeightSpec::Normal => LineHeight::Normal,
                    LineHeightSpec::Number(n) => LineHeight::Number(*n),
                    LineHeightSpec::Len(len) => LineHeight::Px(self.px(len, fs).max(0.0)),
                };
            }
            (P::LetterSpacing, V::Length(l)) => self.s.letter_spacing = self.px(l, 0.0),
            (P::WordSpacing, V::Length(l)) => self.s.word_spacing = self.px(l, 0.0),
            (P::TextAlign, V::TextAlign(t)) => s.text_align = *t,
            (P::TextDecorationLine, V::TextDecoration(d)) => self.f.own_deco = Some(*d),
            (P::TextDecorationColor, V::Color(c)) => self.f.deco_color = Some(c.resolve(s.color)),
            (P::TextTransform, V::TextTransform(t)) => s.text_transform = *t,
            (P::TextIndent, V::Length(l)) => self.s.text_indent = self.lp(l),
            (P::WhiteSpace, V::WhiteSpace(w)) => s.white_space = *w,
            (P::VerticalAlign, V::VerticalAlign(va)) => {
                self.s.vertical_align = match va {
                    VAlignSpec::Kw(k) => *k,
                    VAlignSpec::Len(l) => VerticalAlign::Px(self.px(l, self.s.line_height_px())),
                };
            }
            (P::ListStyleType, V::ListStyleType(t)) => s.list_style_type = *t,
            (P::ListStylePosition, V::ListStylePosition(p)) => s.list_style_position = *p,
            (P::Cursor, V::Cursor(c)) => s.cursor = *c,
            (P::FlexDirection, V::FlexDirection(d)) => s.flex_direction = *d,
            (P::FlexWrap, V::FlexWrap(w)) => s.flex_wrap = *w,
            (P::FlexGrow, V::Number(n)) => s.flex_grow = *n,
            (P::FlexShrink, V::Number(n)) => s.flex_shrink = *n,
            (P::FlexBasis, V::Length(l)) => self.s.flex_basis = self.lpa(l),
            (P::Order, V::Integer(n)) => s.order = *n,
            (P::JustifyContent, V::Content(c)) => s.justify_content = *c,
            (P::AlignContent, V::Content(c)) => s.align_content = *c,
            (P::AlignItems, V::Items(a)) => s.align_items = *a,
            (P::AlignSelf, V::AlignSelf(a)) => s.align_self = *a,
            (P::RowGap, V::Length(l)) => self.s.row_gap = self.lp(l),
            (P::ColumnGap, V::Length(l)) => self.s.column_gap = self.lp(l),
            (P::GridTemplateColumns, V::Tracks(t)) => {
                self.s.grid_template_columns = t.iter().map(|t| self.track(t)).collect();
            }
            (P::GridTemplateRows, V::Tracks(t)) => {
                self.s.grid_template_rows = t.iter().map(|t| self.track(t)).collect();
            }
            (P::GridColumnStart, V::GridLine(g)) => s.grid_column_start = *g,
            (P::GridColumnEnd, V::GridLine(g)) => s.grid_column_end = *g,
            (P::GridRowStart, V::GridLine(g)) => s.grid_row_start = *g,
            (P::GridRowEnd, V::GridLine(g)) => s.grid_row_end = *g,
            // A value of the wrong type cannot come out of the parsers.
            _ => {}
        }
    }

    fn finish(mut self) -> ComputedStyle {
        let parent = self.parent;
        let s = &mut self.s;

        // CSS 2 §9.7: position vs. float vs. display.
        if matches!(s.position, Position::Absolute | Position::Fixed) {
            s.float = Float::None;
        }
        let parent_is_container = !self.is_root
            && matches!(
                parent.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            );
        if self.is_root || s.is_out_of_flow() || parent_is_container {
            s.display = blockify(s.display);
        }

        // Text decorations propagate to in-flow, non-atomic descendants.
        let atomic = matches!(
            s.display,
            Display::InlineBlock | Display::InlineTable | Display::InlineFlex | Display::InlineGrid
        );
        let propagate = !self.is_root && !atomic && !s.is_out_of_flow();
        let (mut lines, mut deco_color) = if propagate {
            (parent.text_decoration_line, parent.text_decoration_color)
        } else {
            (TextDecorationLine::NONE, s.color)
        };
        if let Some(own) = self.f.own_deco
            && !own.is_none()
        {
            lines.underline |= own.underline;
            lines.overline |= own.overline;
            lines.line_through |= own.line_through;
            deco_color = self.f.deco_color.unwrap_or(s.color);
        }
        if lines.is_none() {
            deco_color = s.color;
        }
        s.text_decoration_line = lines;
        s.text_decoration_color = deco_color;

        // Borders: `currentColor` initial, widths zeroed without a style,
        // snapped to device pixels like browsers do.
        let dpr = self.ctx.media.device_pixel_ratio.max(0.01);
        for i in 0..4 {
            if self.f.border_color_current[i] {
                *edge(&mut s.border_color, i) = s.color;
            }
            let style = edge_get(&s.border_style, i);
            let w = edge(&mut s.border_width, i);
            if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
                *w = 0.0;
            } else if *w > 0.0 {
                *w = ((*w * dpr).floor() / dpr).max(1.0 / dpr);
            }
        }

        // Percentage radii need the box size; use a px width/height if
        // known, else a large radius (painters clamp overlapping radii).
        for i in 0..4 {
            let pct = self.f.radius_pct[i];
            if pct > 0.0 {
                let basis = match (s.width, s.height) {
                    (LengthPercentageAuto::Px(w), LengthPercentageAuto::Px(h)) => Some(w.min(h)),
                    (LengthPercentageAuto::Px(w), _) => Some(w),
                    (_, LengthPercentageAuto::Px(h)) => Some(h),
                    _ => None,
                };
                let extra = match basis {
                    Some(b) => pct * b,
                    None if pct >= 0.5 => 1.0e4,
                    None => pct * 100.0,
                };
                s.border_radius[i] = CornerRadius::px(s.border_radius[i].x.resolve(0.0) + extra);
            }
        }
        self.s
    }
}

/// CSS Display §2.7 blockification.
fn blockify(d: Display) -> Display {
    match d {
        Display::Inline | Display::InlineBlock => Display::Block,
        Display::InlineFlex => Display::Flex,
        Display::InlineGrid => Display::Grid,
        Display::InlineTable => Display::Table,
        Display::TableRowGroup
        | Display::TableRow
        | Display::TableCell
        | Display::TableCaption
        | Display::TableColumn => Display::Block,
        other => other,
    }
}
