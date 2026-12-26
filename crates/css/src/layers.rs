//! Image-layer values shared by `background-*` and `mask-*`: position,
//! size, repeat, `mask-image`, and the per-layer parsers of the
//! `background` and `mask` shorthands. Lumen keeps only the first layer of
//! a comma-separated list.

use std::sync::Arc;

use cssparser::{Parser, Token};
use lumen_common::Url;
use lumen_common::style::{CalcLength, LengthPercentage, MaskImage};

use crate::properties::ValueCtx;
use crate::values::{LP, LP_NONNEG, Len, LenSpec, PResult, fail, ident_lower, parse_length};

/// One specified axis of `*-position`: an offset from the start edge
/// (left/top) or, for `right 4px` / `bottom 2px`, from the end edge.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PosSpec {
    pub from_end: bool,
    pub len: LenSpec,
}

impl PosSpec {
    pub const START: PosSpec = PosSpec {
        from_end: false,
        len: LenSpec::Len(Len::pct(0.0)),
    };
    pub const CENTER: PosSpec = PosSpec {
        from_end: false,
        len: LenSpec::Len(Len::pct(0.5)),
    };
    const END: PosSpec = PosSpec {
        from_end: true,
        len: LenSpec::ZERO,
    };
}

/// Computed position from the (already computed) offset `v`.
pub(crate) fn computed_position(from_end: bool, v: LengthPercentage) -> LengthPercentage {
    if !from_end {
        return v;
    }
    match v {
        LengthPercentage::Px(0.0) => LengthPercentage::Percent(1.0),
        LengthPercentage::Px(px) => LengthPercentage::Calc(CalcLength::linear(-px, 1.0)),
        LengthPercentage::Percent(p) => LengthPercentage::Percent(1.0 - p),
        LengthPercentage::Calc(c) => {
            LengthPercentage::Calc(CalcLength::linear(0.0, 1.0).plus(c.scale(-1.0, -1.0)))
        }
    }
}

/// Specified `background-size` / `mask-size`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SizeSpec {
    Cover,
    Contain,
    /// Width and height; [`LenSpec::Auto`] = `auto`.
    Explicit(LenSpec, LenSpec),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

enum Item {
    Edge(Edge),
    Len(LenSpec),
}

fn edge(input: &mut Parser<'_>) -> PResult<Edge> {
    Ok(match ident_lower(input)?.as_str() {
        "left" => Edge::Left,
        "right" => Edge::Right,
        "top" => Edge::Top,
        "bottom" => Edge::Bottom,
        "center" => Edge::Center,
        _ => return fail(),
    })
}

fn item(input: &mut Parser<'_>) -> PResult<Item> {
    if let Ok(e) = input.try_parse(edge) {
        return Ok(Item::Edge(e));
    }
    parse_length(input, LP).map(Item::Len)
}

fn x_of(item: &Item) -> Option<PosSpec> {
    Some(match item {
        Item::Edge(Edge::Left) => PosSpec::START,
        Item::Edge(Edge::Right) => PosSpec::END,
        Item::Edge(Edge::Center) => PosSpec::CENTER,
        Item::Len(l) => PosSpec {
            from_end: false,
            len: l.clone(),
        },
        Item::Edge(_) => return None,
    })
}

fn y_of(item: &Item) -> Option<PosSpec> {
    Some(match item {
        Item::Edge(Edge::Top) => PosSpec::START,
        Item::Edge(Edge::Bottom) => PosSpec::END,
        Item::Edge(Edge::Center) => PosSpec::CENTER,
        Item::Len(l) => PosSpec {
            from_end: false,
            len: l.clone(),
        },
        Item::Edge(_) => return None,
    })
}

/// `<position>` (1–4 values) → (x, y).
pub(crate) fn position(input: &mut Parser<'_>) -> PResult<(PosSpec, PosSpec)> {
    position_of(input, false)
}

/// `<bg-position>`: a `<position>`, or one with three values (`right 4px
/// top`).
pub(crate) fn bg_position(input: &mut Parser<'_>) -> PResult<(PosSpec, PosSpec)> {
    position_of(input, true)
}

fn position_of(input: &mut Parser<'_>, three: bool) -> PResult<(PosSpec, PosSpec)> {
    let mut items: Vec<Item> = Vec::with_capacity(4);
    while items.len() < 4 {
        match input.try_parse(item) {
            Ok(it) => items.push(it),
            Err(_) => break,
        }
    }
    if items.len() == 3 && !three {
        return fail();
    }
    interpret(&items).map_or_else(fail, Ok)
}

fn interpret(items: &[Item]) -> Option<(PosSpec, PosSpec)> {
    match items {
        [Item::Edge(Edge::Top | Edge::Bottom)] => Some((PosSpec::CENTER, y_of(&items[0])?)),
        [a] => Some((x_of(a)?, PosSpec::CENTER)),
        [a, b] => match (x_of(a), y_of(b)) {
            (Some(x), Some(y)) => Some((x, y)),
            _ if matches!((a, b), (Item::Edge(_), Item::Edge(_))) => Some((x_of(b)?, y_of(a)?)),
            _ => None,
        },
        _ => edge_offsets(items),
    }
}

/// The 3- and 4-value forms: `<edge> <offset>?` pairs (`right 4px top`).
fn edge_offsets(items: &[Item]) -> Option<(PosSpec, PosSpec)> {
    let mut groups: Vec<(Edge, Option<&LenSpec>)> = Vec::with_capacity(2);
    let mut rest = items;
    while let [Item::Edge(e), tail @ ..] = rest {
        match tail {
            [Item::Len(l), more @ ..] if *e != Edge::Center => {
                groups.push((*e, Some(l)));
                rest = more;
            }
            _ => {
                groups.push((*e, None));
                rest = tail;
            }
        }
    }
    let [a, b] = groups.as_slice() else {
        return None;
    };
    if !rest.is_empty() {
        return None;
    }
    let spec = |(e, off): (Edge, Option<&LenSpec>)| match e {
        Edge::Center => PosSpec::CENTER,
        _ => PosSpec {
            from_end: matches!(e, Edge::Right | Edge::Bottom),
            len: off.cloned().unwrap_or(LenSpec::Len(Len::pct(0.0))),
        },
    };
    let horizontal = |e: Edge| matches!(e, Edge::Left | Edge::Right);
    let vertical = |e: Edge| matches!(e, Edge::Top | Edge::Bottom);
    let (x, y) = if horizontal(a.0) || vertical(b.0) {
        (*a, *b)
    } else {
        (*b, *a)
    };
    if vertical(x.0) || horizontal(y.0) {
        return None;
    }
    Some((spec(x), spec(y)))
}

/// `background-position-x` / `-y` (`horizontal` picks the axis keywords):
/// `center | [<start>|<end>] <length-percentage>? | <length-percentage>`.
pub(crate) fn position_axis(input: &mut Parser<'_>, horizontal: bool) -> PResult<PosSpec> {
    if let Ok(len) = input.try_parse(|i| parse_length(i, LP)) {
        return Ok(PosSpec {
            from_end: false,
            len,
        });
    }
    let from_end = match (edge(input)?, horizontal) {
        (Edge::Center, _) => return Ok(PosSpec::CENTER),
        (Edge::Left, true) | (Edge::Top, false) => false,
        (Edge::Right, true) | (Edge::Bottom, false) => true,
        _ => return fail(),
    };
    let len = input
        .try_parse(|i| parse_length(i, LP))
        .unwrap_or(LenSpec::Len(Len::pct(0.0)));
    Ok(PosSpec { from_end, len })
}

fn size_component(input: &mut Parser<'_>) -> PResult<LenSpec> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(LenSpec::Auto);
    }
    parse_length(input, LP_NONNEG)
}

/// `<bg-size>`: `cover | contain | [<length-percentage> | auto]{1,2}`.
pub(crate) fn size(input: &mut Parser<'_>) -> PResult<SizeSpec> {
    if let Ok(k) = input.try_parse(|i| match ident_lower(i)?.as_str() {
        "cover" => Ok(SizeSpec::Cover),
        "contain" => Ok(SizeSpec::Contain),
        _ => fail(),
    }) {
        return Ok(k);
    }
    let w = size_component(input)?;
    let h = input.try_parse(size_component).unwrap_or(LenSpec::Auto);
    Ok(SizeSpec::Explicit(w, h))
}

/// `<repeat-style>` → (repeat x, repeat y); `space`/`round` count as `repeat`.
pub(crate) fn repeat(input: &mut Parser<'_>) -> PResult<(bool, bool)> {
    fn axis(word: &str) -> Option<bool> {
        match word {
            "repeat" | "space" | "round" => Some(true),
            "no-repeat" => Some(false),
            _ => None,
        }
    }
    let first = ident_lower(input)?;
    match first.as_str() {
        "repeat-x" => return Ok((true, false)),
        "repeat-y" => return Ok((false, true)),
        _ => {}
    }
    let Some(x) = axis(&first) else {
        return fail();
    };
    let y = input
        .try_parse(|i| axis(&ident_lower(i)?).map_or_else(fail, Ok))
        .unwrap_or(x);
    Ok((x, y))
}

/// `<position> [ / <bg-size> ]?` inside a shorthand layer.
fn position_and_size(input: &mut Parser<'_>) -> PResult<(PosSpec, PosSpec, Option<SizeSpec>)> {
    let (x, y) = bg_position(input)?;
    let size = input
        .try_parse(|i| -> PResult<SizeSpec> {
            i.expect_delim('/')?;
            size(i)
        })
        .ok();
    Ok((x, y, size))
}

/// The candidates of `image-set()` (strings or `url()`s) whose `type()`, if
/// they have one, can be decoded.
fn image_set(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Option<ImageUrl>> {
    let candidates = input.parse_nested_block(|i| {
        i.parse_comma_separated(|i| {
            let url = i
                .try_parse(|i| i.expect_url_or_string().map(|u| u.as_ref().to_owned()))
                .ok();
            let mut decodes = true;
            let mut density = 1.0;
            while let Ok(token) = i.next().cloned() {
                match token {
                    Token::Function(name) if name.eq_ignore_ascii_case("type") => {
                        decodes = i.parse_nested_block(|i| {
                            Ok(lumen_common::image::type_supported(i.expect_string()?))
                        })?;
                    }
                    Token::Dimension { value, unit, .. } => {
                        let per_px = match &*unit.to_ascii_lowercase() {
                            "x" | "dppx" => 1.0,
                            "dpi" => 1.0 / 96.0,
                            "dpcm" => 2.54 / 96.0,
                            _ => continue,
                        };
                        if value > 0.0 {
                            density = value * per_px;
                        }
                    }
                    _ => {}
                }
            }
            Ok(url.filter(|_| decodes).map(|u| (u, density)))
        })
    })?;
    let mut known = candidates
        .into_iter()
        .flatten()
        .filter_map(|(u, density)| Some((ctx.resolve(&u)?, density)));
    let Some(first) = known.next() else {
        return Ok(None);
    };
    let others: Vec<_> = known.collect();
    Ok(Some(ImageUrl {
        first,
        others: (!others.is_empty()).then(|| others.into()),
    }))
}

/// Whether `name` is a CSS image function Lumen parses but does not render
/// (gradients, `element()`, `cross-fade()`, `paint()`).
fn unrendered_image_fn(name: &str) -> bool {
    name.contains("gradient")
        || name == "image"
        || name.ends_with("element")
        || name.ends_with("cross-fade")
        || name == "paint"
}

/// An image and its resolution.
type Candidate = (Arc<Url>, f32);

/// A `url()`, or the candidates of an `image-set()` by their resolution
/// (px of the image per CSS px), the first one first.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImageUrl {
    first: Candidate,
    others: Option<Arc<[Candidate]>>,
}

impl ImageUrl {
    pub fn one(url: Arc<Url>) -> ImageUrl {
        ImageUrl {
            first: (url, 1.0),
            others: None,
        }
    }

    /// The image for a screen of `ratio` device px per CSS px, and its
    /// resolution: the coarsest that is fine enough, else the finest.
    pub fn pick(&self, ratio: f32) -> (&Arc<Url>, f32) {
        let mut best = &self.first;
        for other in self.others.iter().flat_map(|o| o.iter()) {
            let better = if best.1 >= ratio {
                other.1 >= ratio && other.1 < best.1
            } else {
                other.1 > best.1
            };
            if better {
                best = other;
            }
        }
        (&best.0, best.1)
    }
}

/// One `background-image` layer Lumen renders.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImageSpec {
    Url(ImageUrl),
    Gradient(Box<crate::gradient::GradientSpec>),
}

/// `<image> | none` for `background-image`: `None` for `none` and URLs that
/// don't resolve. Image functions Lumen cannot render (`element()`,
/// `cross-fade()`, `paint()`) fail, so the declaration is
/// dropped and an earlier fallback still applies.
pub(crate) fn background_image(
    input: &mut Parser<'_>,
    ctx: &ValueCtx<'_>,
) -> PResult<Option<ImageSpec>> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(None);
    }
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        return Ok(ctx.resolve(&url).map(|u| ImageSpec::Url(ImageUrl::one(u))));
    }
    let name = input.expect_function()?.to_ascii_lowercase();
    if name == "image-set" || name == "-webkit-image-set" {
        return Ok(image_set(input, ctx)?.map(ImageSpec::Url));
    }
    if crate::gradient::is_gradient_fn(&name) {
        let g = input.parse_nested_block(|i| crate::gradient::parse_gradient(&name, i))?;
        return Ok(Some(ImageSpec::Gradient(Box::new(g))));
    }
    fail()
}

/// Specified position/size/repeat of one image layer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayerGeomSpec {
    pub x: PosSpec,
    pub y: PosSpec,
    pub size: SizeSpec,
    pub repeat: (bool, bool),
}

/// The gradient layer of a specified `background-image`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GradientLayerSpec {
    pub gradient: crate::gradient::GradientSpec,
    /// Position in the layer list (picks its entry of the geometry
    /// longhands' lists).
    pub index: usize,
    /// URL layers listed before it (it paints below them).
    pub urls_above: usize,
    /// Its own geometry (a `background` shorthand layer other than the one
    /// whose geometry went to the longhands); `None`: the longhands'.
    pub geometry: Option<LayerGeomSpec>,
}

/// A `url()` layer after the first one of a `background-image` list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtraLayerSpec {
    pub url: ImageUrl,
    /// Position in the layer list (picks its entry of the geometry
    /// longhands' lists).
    pub index: usize,
    /// Its own geometry (from the `background` shorthand); `None`: the
    /// longhands'.
    pub geometry: Option<LayerGeomSpec>,
}

/// What a `background-image` list has beyond its first URL and gradient.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImageExtras {
    /// Position of the first URL layer in the list.
    pub url_index: usize,
    /// Further URL layers, in list order (the first listed paints on top).
    pub layers: Vec<ExtraLayerSpec>,
}

/// [`split_images`]: the first URL, the gradients, the further URLs.
pub(crate) type SplitImages = (
    Option<ImageUrl>,
    Option<Arc<[GradientLayerSpec]>>,
    Option<Arc<ImageExtras>>,
);

/// The layers Lumen paints from a `background-image` list (each with its
/// shorthand geometry, if any): the first URL, the first gradient and the
/// further URLs (`None` when there are none and the URL is the first
/// layer).
pub(crate) fn split_images(
    layers: impl IntoIterator<Item = (Option<ImageSpec>, Option<LayerGeomSpec>)>,
) -> SplitImages {
    let mut url = None;
    let mut gradients = Vec::new();
    let mut extras = ImageExtras {
        url_index: 0,
        layers: Vec::new(),
    };
    for (index, (image, geometry)) in layers.into_iter().enumerate() {
        match image {
            Some(ImageSpec::Url(u)) if url.is_none() => {
                url = Some(u);
                extras.url_index = index;
            }
            Some(ImageSpec::Url(u)) => extras.layers.push(ExtraLayerSpec {
                url: u,
                index,
                geometry,
            }),
            Some(ImageSpec::Gradient(g)) => gradients.push(GradientLayerSpec {
                gradient: *g,
                index,
                urls_above: usize::from(url.is_some()) + extras.layers.len(),
                geometry,
            }),
            None => {}
        }
    }
    let extras = (extras.url_index != 0 || !extras.layers.is_empty()).then(|| Arc::new(extras));
    let gradients = (!gradients.is_empty()).then(|| Arc::from(gradients));
    (url, gradients, extras)
}

/// A specified `mask-image` layer: a gradient still needs its stops
/// computed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MaskSpec {
    Image(MaskImage),
    Gradient(Box<crate::gradient::GradientSpec>),
}

impl Default for MaskSpec {
    fn default() -> Self {
        MaskSpec::Image(MaskImage::None)
    }
}

/// `<mask-reference>`: `none | <image>`. Images Lumen cannot render and
/// references to SVG `<mask>` elements (`url(#id)`) are `Unsupported`.
pub(crate) fn mask_image(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<MaskSpec> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(MaskSpec::Image(MaskImage::None));
    }
    let from =
        |u: Option<Arc<Url>>| MaskSpec::Image(u.map_or(MaskImage::Unsupported, MaskImage::Url));
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        if url.trim_start().starts_with('#') {
            return Ok(MaskSpec::Image(MaskImage::Unsupported));
        }
        return Ok(from(ctx.resolve(&url)));
    }
    let name = input.expect_function()?.to_ascii_lowercase();
    if name == "image-set" || name == "-webkit-image-set" {
        return Ok(from(image_set(input, ctx)?.map(|u| u.pick(1.0).0.clone())));
    }
    if crate::gradient::is_gradient_fn(&name) {
        let g = input.parse_nested_block(|i| crate::gradient::parse_gradient(&name, i))?;
        return Ok(MaskSpec::Gradient(Box::new(g)));
    }
    if unrendered_image_fn(&name) {
        input.parse_nested_block(|i| {
            while i.next().is_ok() {}
            Ok(())
        })?;
        return Ok(MaskSpec::Image(MaskImage::Unsupported));
    }
    fail()
}

/// One parsed layer of the `background` / `mask` shorthands (missing parts
/// take their initial values).
pub(crate) struct Layer<I, C> {
    pub image: Option<I>,
    pub color: Option<C>,
    pub x: PosSpec,
    pub y: PosSpec,
    pub size: SizeSpec,
    pub repeat: (bool, bool),
}

/// Parse one shorthand layer: `image` parses the image component, `color`
/// a color (`background` only; pass a parser that always fails for
/// `mask`), and `ignored` accepts keywords that Lumen does not represent
/// (attachment, origin/clip boxes, mask mode/composite).
pub(crate) fn layer<I, C>(
    input: &mut Parser<'_>,
    image: impl Fn(&mut Parser<'_>) -> PResult<I>,
    color: impl Fn(&mut Parser<'_>) -> PResult<C>,
    ignored: fn(&str) -> bool,
) -> PResult<Layer<I, C>> {
    let mut l = Layer {
        image: None,
        color: None,
        x: PosSpec::START,
        y: PosSpec::START,
        size: SizeSpec::Explicit(LenSpec::Auto, LenSpec::Auto),
        repeat: (true, true),
    };
    let (mut have_pos, mut have_repeat, mut any) = (false, false, false);
    while !input.is_exhausted() {
        any = true;
        if l.image.is_none()
            && let Ok(i) = input.try_parse(&image)
        {
            l.image = Some(i);
            continue;
        }
        if !have_pos && let Ok((x, y, size)) = input.try_parse(position_and_size) {
            (l.x, l.y) = (x, y);
            if let Some(s) = size {
                l.size = s;
            }
            have_pos = true;
            continue;
        }
        if !have_repeat && let Ok(r) = input.try_parse(repeat) {
            l.repeat = r;
            have_repeat = true;
            continue;
        }
        if l.color.is_none()
            && let Ok(c) = input.try_parse(&color)
        {
            l.color = Some(c);
            continue;
        }
        let state = input.state();
        match input.next()? {
            Token::Ident(id) if ignored(&id.to_ascii_lowercase()) => {}
            _ => {
                input.reset(&state);
                return fail();
            }
        }
    }
    if any { Ok(l) } else { fail() }
}

/// `background` keywords Lumen accepts but ignores.
pub(crate) fn ignored_background_kw(word: &str) -> bool {
    matches!(
        word,
        "scroll" | "fixed" | "local" | "border-box" | "padding-box" | "content-box" | "text"
    )
}

/// `mask` keywords Lumen accepts but ignores.
pub(crate) fn ignored_mask_kw(word: &str) -> bool {
    matches!(
        word,
        "border-box"
            | "padding-box"
            | "content-box"
            | "margin-box"
            | "fill-box"
            | "stroke-box"
            | "view-box"
            | "no-clip"
            | "add"
            | "subtract"
            | "intersect"
            | "exclude"
            | "alpha"
            | "luminance"
            | "match-source"
    )
}
