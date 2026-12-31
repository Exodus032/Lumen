//! CSS animations and transitions, interpolated over time.
//!
//! The style engine records the animations and transitions that start in
//! [`Motion`] (part of the document's `DocCache`). While any of them runs
//! the page ticks the engine every animation frame ([`Motion::tick`] marks
//! the affected elements), and the cascade's builder applies the current
//! interpolated values as the animation origin on top of the computed
//! style. When the last one finishes the map is empty again, so idle pages
//! do no work.
//!
//! Script's animations (`Element.animate()`) run here as well, above those
//! of CSS.
//!
//! The properties of [`MotionProp`] interpolate between computed values.
//! The keyframes of any other property mix as specified and join the
//! cascade (`crate::mix`); what cannot mix changes half way.

use lumen_common::hash::KeyedMap as HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::dom::{Document, NodeId};
use lumen_common::matrix::Mat4;
use lumen_common::style::{
    AnimationDirection, AnimationFillMode, AnimationRun, BoxShadow, CalcLength, Color, ColorOrigin,
    ComputedStyle, Display, FilterOp, LengthPercentage, LengthPercentageAuto, LineHeight,
    MotionChange, MotionControl, MotionEvent, MotionTarget, PseudoElement, StyleMap,
    TimingFunction, TransformOp, TransformOrigin, TransformReach, TransitionItem, Visibility,
    transform_mat4,
};
use lumen_common::timeline::Drive;

use crate::keyframes::Keyframe;
use crate::values::Lin;

/// A transform function kept in a form that interpolates (rotations keep
/// their angle, translations their percentage).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MOp {
    Translate(Lin, Lin),
    Scale(f32, f32),
    /// Degrees.
    Rotate(f32),
    /// The linear part `(a, b, c, d)` of a skew or `matrix()`.
    Linear([f32; 4]),
    /// px.
    TranslateZ(f32),
    ScaleZ(f32),
    /// Degrees about an axis other than z.
    RotateAxis([f32; 3], f32),
    /// One over the distance (0 = `none`).
    Perspective(f32),
    Matrix3d([f32; 16]),
}

impl MOp {
    /// Moves nothing out of the plane.
    fn is_flat(&self) -> bool {
        matches!(
            self,
            MOp::Translate(..) | MOp::Scale(..) | MOp::Rotate(_) | MOp::Linear(_)
        )
    }

    /// A depth function that does nothing (`translate3d(x, y, 0)`).
    fn is_idle_depth(&self) -> bool {
        matches!(
            self,
            MOp::TranslateZ(0.0) | MOp::ScaleZ(1.0) | MOp::Perspective(0.0)
        )
    }

    /// The identity function of the same kind.
    fn identity(self) -> MOp {
        match self {
            MOp::Translate(..) => MOp::Translate(Lin::linear(0.0, 0.0), Lin::linear(0.0, 0.0)),
            MOp::Scale(..) => MOp::Scale(1.0, 1.0),
            MOp::Rotate(_) => MOp::Rotate(0.0),
            MOp::Linear(_) => MOp::Linear([1.0, 0.0, 0.0, 1.0]),
            MOp::TranslateZ(_) => MOp::TranslateZ(0.0),
            MOp::ScaleZ(_) => MOp::ScaleZ(1.0),
            MOp::RotateAxis(axis, _) => MOp::RotateAxis(axis, 0.0),
            MOp::Perspective(_) => MOp::Perspective(0.0),
            MOp::Matrix3d(_) => MOp::Matrix3d(Mat4::IDENTITY.0.map(|v| v as f32)),
        }
    }
}

/// A computed value a transition interpolates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MotionValue {
    Opacity(f32),
    /// With what it was in a space other than `rgb()`.
    Color(Color, Option<ColorOrigin>),
    Transform(Vec<MOp>),
    Length(LengthPercentage),
    LengthAuto(LengthPercentageAuto),
    Visibility(Visibility),
    Number(f32),
    /// Horizontal and vertical.
    Pair(LengthPercentage, LengthPercentage),
    Shadows(Arc<[BoxShadow]>),
    Filters(Arc<[FilterOp]>),
    Display(Display),
    LineHeight(LineHeight),
    /// The computed text of the property (`None`: its initial value).
    Text(&'static str, Option<Arc<str>>),
}

impl MotionValue {
    /// Whether there are values between the two (none next to `auto`).
    pub(crate) fn interpolates_to(&self, to: &MotionValue) -> bool {
        match (self, to) {
            (MotionValue::LengthAuto(a), MotionValue::LengthAuto(b)) => {
                lerp_lpa(*a, *b, 0.5).is_some()
            }
            (MotionValue::Shadows(_), _)
            | (MotionValue::Filters(_), _)
            | (MotionValue::LineHeight(_), _) => self.interpolate(to, 0.5).is_some(),
            (MotionValue::Text(name, a), MotionValue::Text(_, b)) => {
                mix_named(name, a.as_deref(), b.as_deref(), 0.5.into()).is_some()
            }
            (MotionValue::Display(_), _) => false,
            _ => true,
        }
    }

    /// This value with `v` added (`composite: add`); one that does not add
    /// replaces it.
    pub(crate) fn plus(self, v: MotionValue) -> Option<MotionValue> {
        Some(match (self, v) {
            (MotionValue::Transform(mut a), MotionValue::Transform(b)) => {
                a.extend(b);
                MotionValue::Transform(a)
            }
            (MotionValue::Opacity(a), MotionValue::Opacity(b)) => MotionValue::Opacity(a + b),
            (MotionValue::Length(a), MotionValue::Length(b)) => {
                MotionValue::Length(lin_to_lp(lp_to_lin(a).add(lp_to_lin(b))))
            }
            (MotionValue::LengthAuto(a), MotionValue::LengthAuto(b)) => {
                MotionValue::LengthAuto(lin_to_lpa(lpa_to_lin(a)?.add(lpa_to_lin(b)?)))
            }
            (MotionValue::Number(a), MotionValue::Number(b)) => MotionValue::Number(a + b),
            (MotionValue::Pair(ax, ay), MotionValue::Pair(bx, by)) => {
                let sum = |a, b| lin_to_lp(lp_to_lin(a).add(lp_to_lin(b)));
                MotionValue::Pair(sum(ax, bx), sum(ay, by))
            }
            (MotionValue::Color(a, oa), MotionValue::Color(b, ob)) => {
                let (color, origin) = mix_colors((a, oa), (b, ob), Share::SUM);
                MotionValue::Color(color, origin)
            }
            (MotionValue::Shadows(a), MotionValue::Shadows(b)) => {
                MotionValue::Shadows(a.iter().chain(&*b).copied().collect())
            }
            (MotionValue::Filters(a), MotionValue::Filters(b)) => {
                MotionValue::Filters(a.iter().chain(&*b).cloned().collect())
            }
            (
                MotionValue::LineHeight(LineHeight::Number(a)),
                MotionValue::LineHeight(LineHeight::Number(b)),
            ) => MotionValue::LineHeight(LineHeight::Number(a + b)),
            (
                MotionValue::LineHeight(LineHeight::Px(a)),
                MotionValue::LineHeight(LineHeight::Px(b)),
            ) => MotionValue::LineHeight(LineHeight::Px(a + b)),
            (MotionValue::Text(name, a), MotionValue::Text(_, b)) => {
                match mix_named(name, a.as_deref(), b.as_deref(), Share::SUM) {
                    Some(sum) => MotionValue::Text(name, Some(sum.into())),
                    None => MotionValue::Text(name, b),
                }
            }
            (_, v) => v,
        })
    }

    /// The value `t` of the way (easings may leave `0..=1`).
    pub(crate) fn interpolate(&self, to: &MotionValue, t: f32) -> Option<MotionValue> {
        Some(match (self, to) {
            (MotionValue::Number(a), MotionValue::Number(b)) => {
                MotionValue::Number(lerp(*a, *b, t))
            }
            (MotionValue::Pair(ax, ay), MotionValue::Pair(bx, by)) => {
                let mix = |a, b| lin_to_lp(lerp_lin(lp_to_lin(a), lp_to_lin(b), t));
                MotionValue::Pair(mix(*ax, *bx), mix(*ay, *by))
            }
            (MotionValue::Shadows(a), MotionValue::Shadows(b)) => {
                MotionValue::Shadows(lerp_shadows(a, b, t)?)
            }
            (MotionValue::Filters(a), MotionValue::Filters(b)) => {
                MotionValue::Filters(lerp_filters(a, b, t)?)
            }
            (MotionValue::Opacity(a), MotionValue::Opacity(b)) => {
                MotionValue::Opacity(lerp(*a, *b, t))
            }
            (MotionValue::Color(a, oa), MotionValue::Color(b, ob)) => {
                let (color, origin) = mix_colors((*a, *oa), (*b, *ob), t.into());
                MotionValue::Color(color, origin)
            }
            (MotionValue::Transform(a), MotionValue::Transform(b)) => {
                MotionValue::Transform(lerp_ops(a, b, t))
            }
            (MotionValue::Length(a), MotionValue::Length(b)) => {
                MotionValue::Length(lin_to_lp(lerp_lin(lp_to_lin(*a), lp_to_lin(*b), t)))
            }
            (MotionValue::LengthAuto(a), MotionValue::LengthAuto(b)) => {
                let Some(v) = lerp_lpa(*a, *b, t) else {
                    let pick = if t < 0.5 { self } else { to };
                    return Some(pick.clone());
                };
                MotionValue::LengthAuto(v)
            }
            (MotionValue::LineHeight(a), MotionValue::LineHeight(b)) => {
                MotionValue::LineHeight(match (a, b) {
                    (LineHeight::Number(a), LineHeight::Number(b)) => {
                        LineHeight::Number(lerp(*a, *b, t).max(0.0))
                    }
                    (LineHeight::Px(a), LineHeight::Px(b)) => {
                        LineHeight::Px(lerp(*a, *b, t).max(0.0))
                    }
                    _ => return None,
                })
            }
            (MotionValue::Display(a), MotionValue::Display(b)) => {
                // Shown all along when either end is (css-display, 2.9).
                MotionValue::Display(match (*a, *b) {
                    (a, _) if t <= 0.0 => a,
                    (_, b) if t >= 1.0 => b,
                    (Display::None, b) => b,
                    (a, Display::None) => a,
                    (a, b) => {
                        if t < 0.5 {
                            a
                        } else {
                            b
                        }
                    }
                })
            }
            (MotionValue::Text(name, a), MotionValue::Text(_, b)) => {
                if let Some(v) = mix_named(name, a.as_deref(), b.as_deref(), t.into()) {
                    return Some(MotionValue::Text(name, Some(v.into())));
                }
                let shown = match *name {
                    // In the top layer, or visible, all along.
                    "overlay" => a.as_ref().or(b.as_ref()),
                    "content-visibility"
                        if [a, b]
                            .iter()
                            .any(|v| v.as_deref().is_none_or(|v| v == "visible")) =>
                    {
                        None
                    }
                    _ if t < 0.5 => a.as_ref(),
                    _ => b.as_ref(),
                };
                MotionValue::Text(
                    name,
                    match t {
                        _ if t <= 0.0 => a.clone(),
                        _ if t >= 1.0 => b.clone(),
                        _ => shown.cloned(),
                    },
                )
            }
            (MotionValue::Visibility(a), MotionValue::Visibility(b)) => {
                // Visible all along when either end is (css-values, 3.4).
                let visible = |v: &Visibility| *v == Visibility::Visible;
                MotionValue::Visibility(match t {
                    _ if t <= 0.0 => *a,
                    _ if t >= 1.0 => *b,
                    _ if visible(a) || visible(b) => Visibility::Visible,
                    _ if t < 0.5 => *a,
                    _ => *b,
                })
            }
            _ => return None,
        })
    }

    /// [`Self::interpolate`]; what has nothing between it changes half way.
    pub(crate) fn between(&self, to: &MotionValue, t: f32) -> MotionValue {
        self.interpolate(to, t)
            .unwrap_or_else(|| if t < 0.5 { self } else { to }.clone())
    }
}

/// Two colors mixed: as browsers do since ever where both are `rgb()`, else
/// in oklab.
pub(crate) fn mix_colors(
    a: (Color, Option<ColorOrigin>),
    b: (Color, Option<ColorOrigin>),
    t: Share,
) -> (Color, Option<ColorOrigin>) {
    match (a.1, b.1) {
        (None, None) => (lerp_color(a.0, b.0, t), None),
        _ => crate::color_fns::mix_oklab(a, b, t.from, t.to),
    }
}

fn mix_named(name: &str, a: Option<&str>, b: Option<&str>, t: Share) -> Option<String> {
    if name.starts_with("--") {
        return crate::mix::mix_numbers(a?, b?, t);
    }
    crate::mix::mix_texts(name, a, b, t)
}

/// `a` to `b`; a size next to an intrinsic one becomes a function of that
/// one (`calc-size()`).
fn lerp_lpa(
    a: LengthPercentageAuto,
    b: LengthPercentageAuto,
    t: f32,
) -> Option<LengthPercentageAuto> {
    use LengthPercentageAuto as L;
    if let (Some(a), Some(b)) = (lpa_to_lin(a), lpa_to_lin(b)) {
        return Some(lin_to_lpa(lerp_lin(a, b, t)));
    }
    // (Keywords alone do not mix: `interpolate-size` turns them into sizes.)
    let part = |v: L| match v {
        L::Size(basis, c) => Some((Some(basis), Lin::from(c))),
        v => lpa_to_lin(v).filter(|l| l.pct == 0.0).map(|l| (None, l)),
    };
    let ((x, a), (y, b)) = (part(a)?, part(b)?);
    let basis = match (x, y) {
        (Some(x), Some(y)) if x != y => return None,
        (x, y) => x.or(y)?,
    };
    Some(L::Size(basis, lerp_lin(a, b, t).calc()))
}

/// Which property an animation/transition drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MotionProp {
    Opacity,
    Visibility,
    Transform,
    Translate,
    Rotate,
    Scale,
    Color,
    BackgroundColor,
    BorderTopColor,
    BorderRightColor,
    BorderBottomColor,
    BorderLeftColor,
    Width,
    Height,
    Top,
    Right,
    Bottom,
    Left,
    MarginTop,
    MarginRight,
    MarginBottom,
    MarginLeft,
    PaddingTop,
    PaddingRight,
    PaddingBottom,
    PaddingLeft,
    MaxWidth,
    MaxHeight,
    MinWidth,
    MinHeight,
    /// Of the edge (top, right, bottom, left).
    BorderWidth(u8),
    /// Of the corner (top left, top right, bottom right, bottom left).
    Radius(u8),
    BoxShadow,
    Filter,
    BackdropFilter,
    FontSize,
    LetterSpacing,
    FlexGrow,
    RowGap,
    ColumnGap,
    Fill,
    Stroke,
    StrokeWidth,
    Display,
    LineHeight,
    WordSpacing,
    TextIndent,
    TextShadow,
    TextDecorationColor,
    OutlineColor,
    OutlineWidth,
    OutlineOffset,
    ObjectPosition,
    FlexShrink,
    FlexBasis,
    ZIndex,
    Order,
    /// One the engine only keeps as text (`PropertyText`).
    Text(&'static str),
    /// A registered custom property.
    Custom(&'static str),
}

impl MotionProp {
    /// Layout depends on it (else it is only painted; `transform` moves
    /// painted boxes).
    pub(crate) fn affects_layout(self) -> bool {
        !matches!(
            self,
            MotionProp::Opacity
                | MotionProp::Transform
                | MotionProp::Translate
                | MotionProp::Rotate
                | MotionProp::Scale
                | MotionProp::Color
                | MotionProp::BackgroundColor
                | MotionProp::BorderTopColor
                | MotionProp::BorderRightColor
                | MotionProp::BorderBottomColor
                | MotionProp::BorderLeftColor
                | MotionProp::Radius(_)
                | MotionProp::BoxShadow
                | MotionProp::Filter
                | MotionProp::BackdropFilter
                | MotionProp::Fill
                | MotionProp::Stroke
                | MotionProp::TextShadow
                | MotionProp::TextDecorationColor
                | MotionProp::OutlineColor
                | MotionProp::OutlineWidth
                | MotionProp::OutlineOffset
                | MotionProp::ObjectPosition
                | MotionProp::ZIndex
        )
    }

    /// Its place in the composed transform (`translate`, `rotate`, `scale`,
    /// `transform`).
    pub(crate) fn transform_part(self) -> Option<usize> {
        Some(match self {
            MotionProp::Translate => 0,
            MotionProp::Rotate => 1,
            MotionProp::Scale => 2,
            MotionProp::Transform => 3,
            _ => return None,
        })
    }

    /// The animatable property a `transition-property` name selects, if
    /// interpolation supports it.
    pub(crate) fn from_name(name: &str) -> Option<MotionProp> {
        Some(match name {
            "opacity" => MotionProp::Opacity,
            "visibility" => MotionProp::Visibility,
            "transform" => MotionProp::Transform,
            "color" => MotionProp::Color,
            "background-color" => MotionProp::BackgroundColor,
            "border-top-color" => MotionProp::BorderTopColor,
            "border-right-color" => MotionProp::BorderRightColor,
            "border-bottom-color" => MotionProp::BorderBottomColor,
            "border-left-color" => MotionProp::BorderLeftColor,
            "width" => MotionProp::Width,
            "height" => MotionProp::Height,
            "top" => MotionProp::Top,
            "right" => MotionProp::Right,
            "bottom" => MotionProp::Bottom,
            "left" => MotionProp::Left,
            "margin-top" => MotionProp::MarginTop,
            "margin-right" => MotionProp::MarginRight,
            "margin-bottom" => MotionProp::MarginBottom,
            "margin-left" => MotionProp::MarginLeft,
            "padding-top" => MotionProp::PaddingTop,
            "padding-right" => MotionProp::PaddingRight,
            "padding-bottom" => MotionProp::PaddingBottom,
            "padding-left" => MotionProp::PaddingLeft,
            "max-width" => MotionProp::MaxWidth,
            "max-height" => MotionProp::MaxHeight,
            "min-width" => MotionProp::MinWidth,
            "min-height" => MotionProp::MinHeight,
            "border-top-width" => MotionProp::BorderWidth(0),
            "border-right-width" => MotionProp::BorderWidth(1),
            "border-bottom-width" => MotionProp::BorderWidth(2),
            "border-left-width" => MotionProp::BorderWidth(3),
            "border-top-left-radius" => MotionProp::Radius(0),
            "border-top-right-radius" => MotionProp::Radius(1),
            "border-bottom-right-radius" => MotionProp::Radius(2),
            "border-bottom-left-radius" => MotionProp::Radius(3),
            "box-shadow" => MotionProp::BoxShadow,
            "filter" => MotionProp::Filter,
            "backdrop-filter" => MotionProp::BackdropFilter,
            "font-size" => MotionProp::FontSize,
            "letter-spacing" => MotionProp::LetterSpacing,
            "flex-grow" => MotionProp::FlexGrow,
            "row-gap" => MotionProp::RowGap,
            "column-gap" => MotionProp::ColumnGap,
            "fill" => MotionProp::Fill,
            "stroke" => MotionProp::Stroke,
            "stroke-width" => MotionProp::StrokeWidth,
            "line-height" => MotionProp::LineHeight,
            "word-spacing" => MotionProp::WordSpacing,
            "text-indent" => MotionProp::TextIndent,
            "text-shadow" => MotionProp::TextShadow,
            "text-decoration-color" => MotionProp::TextDecorationColor,
            "outline-color" => MotionProp::OutlineColor,
            "outline-width" => MotionProp::OutlineWidth,
            "outline-offset" => MotionProp::OutlineOffset,
            "object-position" => MotionProp::ObjectPosition,
            "flex-shrink" => MotionProp::FlexShrink,
            "flex-basis" => MotionProp::FlexBasis,
            "z-index" => MotionProp::ZIndex,
            "order" => MotionProp::Order,
            _ => return None,
        })
    }
}

/// One running animation of an element.
#[derive(Clone, Debug)]
pub(crate) struct Anim {
    pub name: Arc<str>,
    pub duration: f32,
    pub delay: f32,
    pub iterations: f32,
    /// How many iterations count as done at the start.
    pub first: f32,
    pub direction: AnimationDirection,
    pub fill: AnimationFillMode,
    pub timing: TimingFunction,
    pub start: Instant,
    /// How far it had come (seconds) when it paused.
    pub paused: Option<f32>,
    /// Script paused or played it: `animation-play-state` no longer does.
    pub scripted: bool,
    /// What its keyframes animate (`None`: not looked at yet).
    pub effect: Option<Effect>,
    /// There are no keyframes of its name: nothing to show.
    pub empty: bool,
    /// Driven by scrolling: `position` replaces the clock.
    pub drive: Option<Arc<Drive>>,
    /// How far along the range of its timeline (0 to 1 inside it).
    pub position: Option<f32>,
}

/// What a run's values reach, so the page knows whether it can show.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Effect {
    /// A property that layout depends on.
    pub layout: bool,
    pub transform: Option<TransformReach>,
}

impl Effect {
    pub(crate) fn add(&mut self, other: Effect) {
        self.layout |= other.layout;
        self.transform = match (self.transform, other.transform) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
    }
}

/// Bounds of everything between the transform lists `lists` (interpolated
/// by a factor that leaves `0..=1` by up to `excess`).
pub(crate) fn transform_reach<'a>(
    lists: impl IntoIterator<Item = &'a [MOp]>,
    excess: f32,
) -> TransformReach {
    // Interpolation works function by function: per position, the largest
    // scale and translation of any list bound every value between them.
    let mut ops: Vec<TransformReach> = Vec::new();
    for list in lists {
        for (i, op) in list.iter().enumerate() {
            let own = match op {
                MOp::Translate(x, y) => TransformReach {
                    scale: 1.0,
                    px: x.px.abs() + y.px.abs(),
                    percent: x.pct.abs() + y.pct.abs(),
                },
                MOp::Scale(a, b) => TransformReach {
                    scale: a.abs().max(b.abs()).max(1.0),
                    ..TransformReach::IDENTITY
                },
                MOp::Rotate(_) => TransformReach::IDENTITY,
                MOp::Linear(m) => TransformReach {
                    scale: m.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0),
                    ..TransformReach::IDENTITY
                },
                MOp::RotateAxis(..) | MOp::ScaleZ(_) => TransformReach::IDENTITY,
                op if op.is_idle_depth() => TransformReach::IDENTITY,
                // Depth can bring anything to any size.
                MOp::TranslateZ(_) | MOp::Perspective(_) | MOp::Matrix3d(_) => TransformReach {
                    scale: 1e6,
                    ..TransformReach::IDENTITY
                },
            };
            match ops.get_mut(i) {
                Some(o) => *o = o.union(own),
                None => ops.push(own),
            }
        }
    }
    let k = 1.0 + 2.0 * excess;
    let mut out = TransformReach::IDENTITY;
    for op in ops {
        out.px += out.scale * op.px * k;
        out.percent += out.scale * op.percent * k;
        out.scale *= if op.scale > 1.0 { op.scale * k } else { 1.0 };
    }
    out
}

/// How far `timing` leaves `0..=1` (`cubic-bezier` and `linear()` may).
pub(crate) fn overshoot(timing: TimingFunction) -> f32 {
    (0..=32)
        .map(|i| timing.eval(i as f32 / 32.0))
        .fold(0.0, |e: f32, v| e.max(v - 1.0).max(-v))
}

impl Anim {
    pub(crate) fn new(run: &AnimationRun, start: Instant) -> Anim {
        Anim {
            name: run.name.clone(),
            duration: run.duration,
            delay: run.delay,
            iterations: run.iterations,
            first: 0.0,
            direction: run.direction,
            fill: run.fill,
            timing: run.timing,
            start,
            paused: run.paused.then_some(0.0),
            scripted: false,
            effect: None,
            empty: false,
            drive: run.drive.clone(),
            position: None,
        }
    }

    /// Seconds since the start, without pauses.
    fn elapsed(&self, now: Instant) -> f32 {
        self.paused
            .unwrap_or_else(|| now.saturating_duration_since(self.start).as_secs_f32())
    }

    /// Set [`Self::elapsed`].
    fn seek(&mut self, elapsed: f32, now: Instant) {
        if self.paused.is_some() {
            self.paused = Some(elapsed);
        } else {
            self.start = now.checked_sub(seconds(elapsed)).unwrap_or(now);
        }
    }

    fn pause(&mut self, pause: bool, now: Instant) {
        let elapsed = self.elapsed(now);
        self.paused = pause.then_some(elapsed);
        self.seek(elapsed, now);
    }

    /// Take over what its style says by now; whether its events move.
    fn retime(&mut self, run: &AnimationRun, now: Instant) -> bool {
        let before = (
            self.duration,
            self.delay,
            self.iterations,
            self.paused.is_some(),
        );
        if !self.scripted && self.paused.is_some() != run.paused {
            self.pause(run.paused, now);
        }
        self.duration = run.duration;
        self.delay = run.delay;
        self.iterations = run.iterations;
        self.direction = run.direction;
        self.fill = run.fill;
        self.timing = run.timing;
        let paused = self.paused.is_some();
        before != (run.duration, run.delay, run.iterations, paused)
    }

    fn event(&self, change: MotionChange, subject: Subject) -> MotionEvent {
        MotionEvent {
            change,
            node: subject.node,
            name: self.name.clone(),
            transition: false,
            delay: self.delay,
            duration: self.duration,
            iterations: self.iterations,
            paused: self.paused.is_some(),
            driven: self.drive.is_some(),
            origin: subject.origin(),
        }
    }

    /// [`Self::progress`] of a scroll-driven animation.
    fn driven_progress(&self) -> Option<f32> {
        let position = self.position?;
        // The range is the whole active interval.
        let count = if self.iterations.is_finite() {
            self.iterations
        } else {
            1.0
        };
        let run = Anim {
            duration: 1.0,
            delay: 0.0,
            iterations: count,
            drive: None,
            ..self.clone()
        };
        let inside = (0.0..=1.0).contains(&position);
        // (Both ends belong to it.)
        let last = count * (1.0 - f32::EPSILON);
        run.progress_at_clock(match position {
            p if inside => (p * count).min(last),
            p if p < 0.0 => -1.0,
            _ => count + 1.0,
        })
    }

    /// When its values start to change and when it finishes.
    fn span(&self) -> (Instant, Option<Instant>) {
        let from = self.start + seconds(self.delay);
        (
            from,
            self.iterations
                .is_finite()
                .then(|| from + seconds(self.duration * self.iterations)),
        )
    }

    /// The keyframe offset (0..=1) to show now; `None` when the animation
    /// contributes nothing (outside its filled interval).
    pub(crate) fn progress(&self, now: Instant) -> Option<f32> {
        self.progress_at(self.elapsed(now))
    }

    /// [`Self::progress`] at `elapsed` seconds since the start.
    pub(crate) fn progress_at(&self, elapsed: f32) -> Option<f32> {
        if self.drive.is_some() {
            return self.driven_progress();
        }
        self.progress_at_clock(elapsed)
    }

    fn progress_at_clock(&self, elapsed: f32) -> Option<f32> {
        if self.duration.is_nan() || self.iterations.is_nan() {
            return None;
        }
        let t = elapsed - self.delay;
        let overall = |done: f32| {
            let all = self.first + done;
            (all - all.floor(), all.floor())
        };
        if t < 0.0 {
            let (frac, i) = overall(0.0);
            return self.fill.backwards().then(|| self.directed(frac, i));
        }
        if t >= self.active() {
            if !self.fill.forwards() {
                return None;
            }
            let (frac, i) = overall(self.iterations);
            // A whole number of iterations ends with the last one's end.
            return Some(if frac == 0.0 && self.iterations > 0.0 {
                self.directed(1.0, i - 1.0)
            } else {
                self.directed(frac, i)
            });
        }
        let (frac, i) = overall(t / self.duration);
        Some(self.directed(frac, i))
    }

    /// How long its iterations take.
    fn active(&self) -> f32 {
        if self.duration <= 0.0 || self.iterations <= 0.0 {
            return 0.0;
        }
        self.duration * self.iterations
    }

    /// Whether the active interval (and delay) is over.
    pub(crate) fn finished(&self, now: Instant) -> bool {
        if !self.iterations.is_finite() || self.drive.is_some() || self.paused.is_some() {
            return false;
        }
        self.elapsed(now) >= self.delay + self.active()
    }

    /// Apply the direction of iteration `iteration` to `frac`.
    fn directed(&self, frac: f32, iteration: f32) -> f32 {
        let even = (iteration as u64).is_multiple_of(2);
        let forward = match self.direction {
            AnimationDirection::Normal => true,
            AnimationDirection::Reverse => false,
            AnimationDirection::Alternate => even,
            AnimationDirection::AlternateReverse => !even,
        };
        if forward { frac } else { 1.0 - frac }
    }
}

/// An animation of script's.
#[derive(Debug)]
pub(crate) struct Scripted {
    id: u32,
    pub frames: Arc<[Keyframe]>,
    /// (Its clock is the one below.)
    pub run: Anim,
    /// The current time (seconds) at `at`, and how fast it goes.
    time: f32,
    rate: f32,
    at: Instant,
    /// Nothing changes any more until script says so.
    settled: bool,
}

impl Scripted {
    fn time(&self, now: Instant) -> f32 {
        if self.run.paused.is_some() {
            return self.time;
        }
        self.time + now.saturating_duration_since(self.at).as_secs_f32() * self.rate
    }

    /// The eased place in the keyframes; `None`: no effect.
    pub(crate) fn progress(&self, now: Instant) -> Option<f32> {
        let p = self.run.progress_at_clock(self.time(now))?;
        Some(self.run.timing.eval(p))
    }

    /// When its values start to change and when they stop (`None`: they
    /// stand still).
    fn span(&self) -> Option<(Instant, Option<Instant>)> {
        if self.settled || self.run.paused.is_some() || self.rate == 0.0 {
            return None;
        }
        let (first, last) = (self.run.delay, self.run.delay + self.run.active());
        let (from, to) = if self.rate > 0.0 {
            (first, last)
        } else {
            (last, first)
        };
        let until = |time: f32| self.at + seconds((time - self.time) / self.rate);
        let from = if from.is_finite() {
            until(from)
        } else {
            self.at
        };
        Some((from, to.is_finite().then(|| until(to))))
    }
}

/// One running transition.
#[derive(Clone, Debug)]
pub(crate) struct Trans {
    pub prop: MotionProp,
    pub name: &'static str,
    pub start: Instant,
    /// Ticks until the first frame shows it: the one that follows its
    /// start, then the frame's. Script sees the old value until then.
    pub unseen: u8,
    pub delay: f32,
    pub duration: f32,
    pub timing: TimingFunction,
    pub from: MotionValue,
    /// The underlying value it moves to (a change restarts from the
    /// current interpolated value).
    pub to: MotionValue,
    /// Where it would return to by reversing, and the part of the whole way
    /// that is (css-transitions, 3.1: "reversing shortening factor").
    pub back: MotionValue,
    pub part: f32,
    /// How far it had come (seconds) when script paused it.
    pub paused: Option<f32>,
}

/// `s` seconds; none when negative or not a number.
fn seconds(s: f32) -> Duration {
    // A year is as good as forever and fits every clock.
    Duration::from_secs_f32(s.clamp(0.0, 3.2e7))
}

impl Trans {
    fn effect(&self) -> Effect {
        let transform = match (&self.from, &self.to) {
            (MotionValue::Transform(a), MotionValue::Transform(b)) => {
                Some(transform_reach([&a[..], &b[..]], overshoot(self.timing)))
            }
            _ => None,
        };
        Effect {
            layout: self.prop.affects_layout(),
            transform,
        }
    }

    fn span(&self) -> (Instant, Option<Instant>) {
        let from = self.start + seconds(self.delay);
        // A negative delay starts it partway through.
        let left = self.duration + self.delay.min(0.0);
        let end = from + seconds(left);
        // Not shown yet: the next frame counts, delay or not.
        (if self.unseen > 0 { self.start } else { from }, Some(end))
    }

    /// The eased progress `0..=1` (held at 0 during a positive delay);
    /// `None` once it finished.
    pub(crate) fn progress(&self, now: Instant) -> Option<f32> {
        // (Not shown yet: its clock stands at its start, which a negative
        // delay puts inside the transition.)
        let elapsed = if self.unseen > 0 && self.paused.is_none() {
            let over = self.elapsed(now) - self.delay >= self.duration;
            if over { f32::INFINITY } else { 0.0 }
        } else {
            self.elapsed(now)
        };
        let t = elapsed - self.delay;
        if t < 0.0 {
            return Some(0.0);
        }
        if self.duration <= 0.0 || self.duration.is_nan() || t >= self.duration {
            return None;
        }
        Some(self.timing.eval(t / self.duration))
    }

    fn elapsed(&self, now: Instant) -> f32 {
        self.paused
            .unwrap_or_else(|| now.saturating_duration_since(self.start).as_secs_f32())
    }

    fn event(&self, change: MotionChange, subject: Subject) -> MotionEvent {
        MotionEvent {
            change,
            node: subject.node,
            name: Arc::from(self.name),
            transition: true,
            delay: self.delay,
            duration: self.duration,
            iterations: 1.0,
            paused: false,
            driven: false,
            origin: subject.origin(),
        }
    }
}

/// How a transition came to its end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum End {
    /// Its time is up; the change to its target is not a new style change.
    Arrived,
    /// Its time is up, and the target is another one by now.
    Overtaken,
    /// The element no longer transitions the property.
    Canceled,
}

/// What animates: an element, or one of its pseudo-elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Subject {
    pub node: NodeId,
    pub pseudo: Option<PseudoElement>,
}

impl From<NodeId> for Subject {
    fn from(node: NodeId) -> Subject {
        Subject { node, pseudo: None }
    }
}

impl Subject {
    pub(crate) fn style(self, styles: &StyleMap) -> Option<&Arc<ComputedStyle>> {
        match self.pseudo {
            None => styles.get(self.node),
            Some(p) => styles.pseudo(self.node, p),
        }
    }

    /// [`MotionEvent::origin`].
    fn origin(self) -> Option<(NodeId, Box<str>)> {
        Some((self.node, self.pseudo?.selector()?.into()))
    }
}

/// The document's running animations and transitions.
#[derive(Debug)]
pub(crate) struct Motion {
    pub anims: HashMap<Subject, Vec<Anim>>,
    pub trans: HashMap<Subject, Vec<Trans>>,
    /// By ascending id.
    pub scripted: HashMap<Subject, Vec<Scripted>>,
    /// The CSS animations that ended and whose name the element still has.
    ended: HashMap<Subject, Vec<Arc<str>>>,
    /// The properties animations set in each element's last style: these
    /// changes are no style changes and start no transitions.
    animated: HashMap<Subject, Vec<&'static str>>,
    /// [`Self::animated`] of the element styled last, before and after.
    guard: Option<(Subject, Vec<&'static str>)>,
    /// What happened since the last [`Self::take_events`].
    events: Vec<MotionEvent>,
    /// Transitions that ended in the last tick: their property must not
    /// start another transition in the restyle that follows (the change
    /// from the last animated value to the target is not a style change).
    finished: Vec<(Subject, MotionProp)>,
    /// The instant styles are being computed for.
    pub now: Instant,
}

impl Default for Motion {
    fn default() -> Motion {
        Motion {
            anims: HashMap::default(),
            trans: HashMap::default(),
            scripted: HashMap::default(),
            ended: HashMap::default(),
            animated: HashMap::default(),
            guard: None,
            events: Vec::new(),
            finished: Vec::new(),
            now: Instant::now(),
        }
    }
}

impl Motion {
    pub(crate) fn is_empty(&self) -> bool {
        self.anims.is_empty()
            && self.trans.is_empty()
            && self.scripted.is_empty()
            && self.animated.is_empty()
    }

    pub(crate) fn take_events(&mut self) -> Vec<MotionEvent> {
        std::mem::take(&mut self.events)
    }

    /// The element's animations set `names` now.
    pub(crate) fn set_animated(&mut self, node: Subject, names: Vec<&'static str>) {
        let mut guard = if names.is_empty() {
            self.animated.remove(&node).unwrap_or_default()
        } else {
            self.animated
                .insert(node, names.clone())
                .unwrap_or_default()
        };
        guard.extend(names);
        self.guard = Some((node, guard));
    }

    /// Animations change property `name` of the element that was styled
    /// last.
    pub(crate) fn animates(&self, node: Subject, name: &str) -> bool {
        let guard = self.guard.as_ref();
        guard.is_some_and(|(n, names)| *n == node && names.contains(&name))
    }

    /// Start or change an animation of script's.
    pub(crate) fn set_scripted(
        &mut self,
        node: Subject,
        id: u32,
        frames: Option<Arc<[Keyframe]>>,
        run: &AnimationRun,
        first: f32,
        (time, rate): (f32, f32),
    ) {
        let list = self.scripted.entry(node).or_default();
        let at = self.now;
        let i = list.partition_point(|s| s.id < id);
        let mut anim = Anim::new(run, at);
        anim.first = first;
        match list.get_mut(i).filter(|s| s.id == id) {
            Some(s) => {
                if frames.is_none() {
                    anim.effect = s.run.effect;
                }
                *s = Scripted {
                    id,
                    frames: frames.unwrap_or_else(|| s.frames.clone()),
                    run: anim,
                    time,
                    rate,
                    at,
                    settled: false,
                };
            }
            None => list.insert(
                i,
                Scripted {
                    id,
                    frames: frames.unwrap_or_default(),
                    run: anim,
                    time,
                    rate,
                    at,
                    settled: false,
                },
            ),
        }
    }

    pub(crate) fn remove_scripted(&mut self, node: Subject, id: u32) {
        if let Some(list) = self.scripted.get_mut(&node) {
            list.retain(|s| s.id != id);
            if list.is_empty() {
                self.scripted.remove(&node);
            }
        }
    }

    /// Change a CSS animation or transition as script asks.
    pub(crate) fn control(
        &mut self,
        node: Subject,
        name: &str,
        transition: bool,
        control: MotionControl,
    ) {
        let now = self.now;
        if transition {
            let Some(t) = self
                .trans
                .get_mut(&node)
                .and_then(|l| l.iter_mut().find(|t| t.name == name))
            else {
                return;
            };
            let at = match control {
                MotionControl::Cancel => {
                    let prop = t.prop;
                    return self.end_trans(node, prop, End::Canceled);
                }
                MotionControl::Seek(at) => at,
                MotionControl::Pause(pause) => {
                    let at = t.elapsed(now);
                    t.paused = pause.then_some(at);
                    at
                }
            };
            t.unseen = 0;
            if t.paused.is_some() {
                t.paused = Some(at);
            } else {
                t.start = now.checked_sub(seconds(at)).unwrap_or(now);
            }
            return;
        }
        let Some(list) = self.anims.get_mut(&node) else {
            return;
        };
        let Some(i) = list.iter().position(|a| &*a.name == name) else {
            return;
        };
        match control {
            MotionControl::Cancel => {
                let a = list.remove(i);
                self.events.push(a.event(MotionChange::Cancel, node));
                self.ended.entry(node).or_default().push(a.name);
            }
            MotionControl::Seek(at) => list[i].seek(at, now),
            MotionControl::Pause(pause) => {
                list[i].scripted = true;
                list[i].pause(pause, now);
            }
        }
    }

    /// Drop what ran on elements that are gone or have no style.
    pub(crate) fn sweep(&mut self, doc: &Document, styles: &lumen_common::style::StyleMap) {
        let gone: Vec<Subject> = self
            .anims
            .keys()
            .chain(self.trans.keys())
            .chain(self.ended.keys())
            .chain(self.animated.keys())
            .filter(|n| !doc.is_connected(n.node) || n.style(styles).is_none())
            .copied()
            .collect();
        for node in gone {
            self.cancel(node);
        }
    }

    /// Cancel the animations that their element's style does not name.
    pub(crate) fn drop_undeclared(&mut self, styles: &lumen_common::style::StyleMap) {
        let nodes: Vec<Subject> = self.anims.keys().copied().collect();
        for node in nodes {
            if let Some(style) = node.style(styles) {
                let named = style.animations.as_deref().unwrap_or(&[]);
                self.retain_anims(node, |name| named.iter().any(|r| &*r.name == name));
            }
        }
    }

    /// `node` names another element from now on.
    pub(crate) fn forget(&mut self, node: NodeId) {
        if self.is_empty() && self.ended.is_empty() {
            return;
        }
        let own = [None].into_iter();
        for pseudo in own.chain(PseudoElement::ANIMATED.map(Some)) {
            let node = Subject { node, pseudo };
            self.anims.remove(&node);
            self.trans.remove(&node);
            self.scripted.remove(&node);
            self.ended.remove(&node);
            self.animated.remove(&node);
        }
    }

    /// The elements with something running, in document slot order.
    pub(crate) fn targets(&self) -> Vec<MotionTarget> {
        let mut out: Vec<MotionTarget> = Vec::new();
        let mut add = |node: Subject,
                       effect: Option<Effect>,
                       span: (Instant, Option<Instant>),
                       fresh: bool| {
            // Not looked at yet: it may move anything.
            let effect = effect.unwrap_or(Effect {
                layout: true,
                transform: None,
            });
            match out.iter_mut().rev().find(|t| t.node == node.node) {
                Some(t) => {
                    let mut all = Effect {
                        layout: t.layout,
                        transform: t.transform,
                    };
                    all.add(effect);
                    t.pseudo &= node.pseudo.is_some();
                    (t.layout, t.transform) = (all.layout, all.transform);
                    t.from = t.from.min(span.0);
                    t.fresh |= fresh;
                    t.end = match (t.end, span.1) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
                None => out.push(MotionTarget {
                    node: node.node,
                    pseudo: node.pseudo.is_some(),
                    layout: effect.layout,
                    transform: effect.transform,
                    from: span.0,
                    end: span.1,
                    fresh,
                }),
            }
        };
        // An element's runs are added back to back.
        let mut nodes: Vec<Subject> = (self.anims.keys())
            .chain(self.trans.keys())
            .chain(self.scripted.keys())
            .copied()
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            let runs = self.anims.get(&node).into_iter().flatten();
            for a in runs.filter(|a| a.drive.is_none() && a.paused.is_none() && !a.empty) {
                add(node, a.effect, a.span(), false);
            }
            let list = self.trans.get(&node).into_iter().flatten();
            for t in list.filter(|t| t.paused.is_none()) {
                add(node, Some(t.effect()), t.span(), t.unseen > 0);
            }
            for s in self.scripted.get(&node).into_iter().flatten() {
                if let Some(span) = s.span() {
                    add(node, s.run.effect, span, false);
                }
            }
        }
        out
    }

    /// The keyframes may have changed: look at them again.
    pub(crate) fn forget_effects(&mut self) {
        for a in self.anims.values_mut().flatten() {
            a.effect = None;
            a.empty = false;
        }
    }

    /// Whether the node has an animation not looked at yet that `is` one
    /// without keyframes, by name.
    pub(crate) fn has_empty(&self, node: Subject, is: &impl Fn(&str) -> bool) -> bool {
        let runs = self.anims.get(&node).into_iter().flatten();
        runs.into_iter()
            .any(|a| a.effect.is_none() && !a.empty && is(&a.name))
    }

    /// Remember which.
    pub(crate) fn set_empty(&mut self, node: Subject, is: &impl Fn(&str) -> bool) {
        for a in self.anims.get_mut(&node).into_iter().flatten() {
            a.empty = is(&a.name);
        }
    }

    pub(crate) fn set_effect(&mut self, node: Subject, name: &str, effect: Effect) {
        for a in self.anims.get_mut(&node).into_iter().flatten() {
            if &*a.name == name {
                a.effect = Some(effect);
            }
        }
    }

    /// The effects of the element's scripted animations, in order.
    pub(crate) fn set_scripted_effects(&mut self, node: Subject, effects: Vec<Effect>) {
        let list = self.scripted.get_mut(&node).into_iter().flatten();
        for (s, effect) in list.zip(effects) {
            s.run.effect = Some(effect);
        }
    }

    /// A pseudo-element of `node` has one, or has values one gave it.
    pub(crate) fn has_pseudo(&self, node: NodeId) -> bool {
        let of = |s: &Subject| s.node == node && s.pseudo.is_some();
        self.anims.keys().any(of)
            || self.trans.keys().any(of)
            || self.scripted.keys().any(of)
            || self.animated.keys().any(of)
    }

    /// The element has a running animation or transition (its computed
    /// style depends on the node, not only on its matched rules).
    pub(crate) fn has(&self, node: Subject) -> bool {
        self.anims.contains_key(&node)
            || self.trans.contains_key(&node)
            || self.scripted.contains_key(&node)
            || self.animated.contains_key(&node)
    }

    /// The node's `name` animation is interpolating (its settled final
    /// keyframe must not apply).
    pub(crate) fn running(&self, node: Subject, name: &str) -> bool {
        self.anims
            .get(&node)
            .is_some_and(|runs| runs.iter().any(|a| &*a.name == name))
    }

    /// The element's style names animation `run`, whose `known` it did
    /// before.
    pub(crate) fn declare_anim(&mut self, node: Subject, run: &AnimationRun, known: bool) {
        let mut runs = self.anims.get_mut(&node).into_iter().flatten();
        if let Some(a) = runs.find(|a| a.name == run.name) {
            let driven = a.drive != run.drive;
            if driven {
                a.drive.clone_from(&run.drive);
            }
            if a.retime(run, self.now) || driven {
                self.events.push(a.event(MotionChange::Retime, node));
            }
            return;
        }
        let ended = |l: &Vec<Arc<str>>| l.contains(&run.name);
        if known || self.ended.get(&node).is_some_and(ended) {
            return;
        }
        let anim = Anim::new(run, self.now);
        self.events.push(anim.event(MotionChange::Start, node));
        if run.drive.is_none() && anim.active() <= 0.0 {
            return;
        }
        if run.iterations > 0.0 {
            self.anims.entry(node).or_default().push(anim);
        }
    }

    /// Drop the node's animations whose name is no longer in `keep`.
    pub(crate) fn retain_anims(&mut self, node: Subject, keep: impl Fn(&str) -> bool) {
        if let Some(runs) = self.anims.get_mut(&node) {
            for a in runs.iter().filter(|a| !keep(&a.name)) {
                self.events.push(a.event(MotionChange::Cancel, node));
            }
            runs.retain(|a| keep(&a.name));
            if runs.is_empty() {
                self.anims.remove(&node);
            }
        }
        if let Some(names) = self.ended.get_mut(&node) {
            names.retain(|n| keep(n));
            if names.is_empty() {
                self.ended.remove(&node);
            }
        }
    }

    /// A transition starts (in place of one of the same property).
    pub(crate) fn start_trans(
        &mut self,
        node: Subject,
        (name, prop): (&'static str, MotionProp),
        item: &TransitionItem,
        from: MotionValue,
        to: MotionValue,
    ) {
        self.push_trans(
            node,
            Trans {
                prop,
                name,
                start: self.now,
                unseen: 2,
                delay: item.delay,
                duration: item.duration,
                timing: item.timing,
                back: from.clone(),
                from,
                to,
                part: 1.0,
                paused: None,
            },
        );
    }

    fn push_trans(&mut self, node: Subject, t: Trans) {
        // (No duration but a delay: the change is held back, as in
        // `transition: visibility 0s .3s`.)
        if t.duration.max(0.0) + t.delay <= 0.0 || t.duration.is_nan() {
            return;
        }
        self.events.push(t.event(MotionChange::Start, node));
        let list = self.trans.entry(node).or_default();
        list.retain(|o| o.prop != t.prop);
        list.push(t);
    }

    /// The underlying value of a running transition became `to`: it is
    /// canceled, and unless the element is there already another one starts
    /// from the current value `from` (css-transitions, 3.1).
    pub(crate) fn retarget_trans(
        &mut self,
        node: Subject,
        prop: MotionProp,
        item: &TransitionItem,
        from: MotionValue,
        to: MotionValue,
    ) {
        let list = self.trans.get(&node);
        let Some(old) = list.and_then(|l| l.iter().find(|t| t.prop == prop)) else {
            return;
        };
        let old = old.clone();
        self.end_trans(node, prop, End::Canceled);
        if from == to || !(item.discrete || from.interpolates_to(&to)) {
            return;
        }
        let mut new = Trans {
            start: self.now,
            unseen: 0,
            delay: item.delay,
            duration: item.duration,
            timing: item.timing,
            back: from.clone(),
            from,
            to,
            part: 1.0,
            paused: None,
            ..old
        };
        if new.to == old.back {
            // Back the way it came: only as long as it went.
            let gone = old.progress(self.now).unwrap_or(1.0) * old.part + (1.0 - old.part);
            new.part = gone.abs().clamp(0.0, 1.0);
            new.back = old.to;
            new.duration *= new.part;
            if new.delay < 0.0 {
                new.delay *= new.part;
            }
        }
        self.push_trans(node, new);
    }

    /// A transition of `prop` is running on the element.
    pub(crate) fn has_trans(&self, node: Subject, prop: MotionProp) -> bool {
        self.trans
            .get(&node)
            .is_some_and(|list| list.iter().any(|t| t.prop == prop))
    }

    /// A transition of `prop` ended in the last tick (its change to the
    /// target is not a new style change).
    pub(crate) fn take_finished(&mut self, node: Subject, prop: MotionProp) -> bool {
        let before = self.finished.len();
        self.finished.retain(|&(n, p)| !(n == node && p == prop));
        self.finished.len() != before
    }

    /// The element's transition of `prop` is over.
    pub(crate) fn end_trans(&mut self, node: Subject, prop: MotionProp, end: End) {
        if let Some(list) = self.trans.get_mut(&node) {
            if end == End::Canceled {
                let t = list.iter().find(|t| t.prop == prop);
                self.events
                    .extend(t.map(|t| t.event(MotionChange::Cancel, node)));
            }
            list.retain(|t| t.prop != prop);
            if list.is_empty() {
                self.trans.remove(&node);
            }
        }
        if end == End::Arrived {
            self.finished.push((node, prop));
        }
    }

    /// After a restyle: what ended before it has had its last change.
    pub(crate) fn settled(mut self) -> Motion {
        self.finished.clear();
        self
    }

    /// The element's style is gone (removed, hidden): with it everything
    /// CSS ran on it.
    pub(crate) fn cancel(&mut self, node: Subject) {
        for t in self.trans.remove(&node).into_iter().flatten() {
            self.events.push(t.event(MotionChange::Cancel, node));
        }
        for a in self.anims.remove(&node).into_iter().flatten() {
            self.events.push(a.event(MotionChange::Cancel, node));
        }
        self.ended.remove(&node);
        self.animated.remove(&node);
    }

    /// Advance the runs of `only` (ascending; `None`: all) to `now`: drop
    /// finished, detached and `display: none` ones. Returns the elements whose computed style must be refreshed (an
    /// animating value changed, or an override went away).
    pub(crate) fn tick(
        &mut self,
        now: Instant,
        doc: &Document,
        styles: &lumen_common::style::StyleMap,
        only: Option<&[NodeId]>,
    ) -> Vec<NodeId> {
        let skip = |s: &Subject| only.is_some_and(|o| o.binary_search(&s.node).is_err());
        self.now = now;
        self.finished.clear();
        let visible = |node: Subject| {
            doc.is_connected(node.node)
                && node
                    .style(styles)
                    .is_some_and(|s| s.display != lumen_common::style::Display::None)
        };
        let mut nodes: Vec<Subject> = Vec::new();
        let anims = std::mem::take(&mut self.anims);
        for (node, mut runs) in anims {
            if skip(&node) || !visible(node) {
                let shown = skip(&node);
                self.anims.insert(node, runs);
                if !shown {
                    self.cancel(node);
                }
                continue;
            }
            let before = runs.len();
            for a in runs.iter().filter(|a| a.finished(now)) {
                self.ended.entry(node).or_default().push(a.name.clone());
            }
            runs.retain(|a| !a.finished(now));
            if runs.is_empty() || runs.len() != before {
                nodes.push(node);
            }
            if !runs.is_empty() {
                self.anims.insert(node, runs);
                if !nodes.last().is_some_and(|&n| n == node) {
                    nodes.push(node);
                }
            }
        }
        let trans = std::mem::take(&mut self.trans);
        for (node, mut list) in trans {
            if skip(&node) || !visible(node) {
                let shown = skip(&node);
                self.trans.insert(node, list);
                if !shown {
                    self.cancel(node);
                }
                continue;
            }
            let before = list.len();
            for t in &mut list {
                t.unseen = t.unseen.saturating_sub(1);
                if t.progress(now).is_none() {
                    self.finished.push((node, t.prop));
                }
            }
            list.retain(|t| t.progress(now).is_some());
            if !list.is_empty() {
                if !nodes.last().is_some_and(|&n| n == node) {
                    nodes.push(node);
                }
                self.trans.insert(node, list);
            } else if list.len() != before {
                nodes.push(node);
            }
        }
        for (&node, list) in &mut self.scripted {
            if skip(&node) {
                continue;
            }
            if list.iter().any(|s| !s.settled) || only.is_some() {
                nodes.push(node);
            }
            for s in list {
                s.settled |= s.span().and_then(|s| s.1).is_some_and(|end| end <= now);
            }
        }
        // The elements whose last animation is gone.
        let gone = self
            .animated
            .keys()
            .filter(|n| !skip(n) && !self.scripted.contains_key(n) && !self.anims.contains_key(n));
        nodes.extend(gone);
        let mut nodes: Vec<NodeId> = nodes.into_iter().map(|s| s.node).collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }
}

/// How much of two values makes the mixed one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Share {
    pub from: f32,
    pub to: f32,
}

impl Share {
    /// The one on top of the other (`composite: add`).
    pub const SUM: Share = Share { from: 1.0, to: 1.0 };
}

impl From<f32> for Share {
    /// `t` of the way (easings may leave `0..=1`).
    fn from(t: f32) -> Share {
        Share {
            from: 1.0 - t,
            to: t,
        }
    }
}

pub(crate) fn lerp(a: f32, b: f32, t: impl Into<Share>) -> f32 {
    let share = t.into();
    if a == b && share.from + share.to == 1.0 {
        return a;
    }
    a * share.from + b * share.to
}

/// Shadow lists mix layer by layer; missing layers are transparent.
fn lerp_shadows(a: &[BoxShadow], b: &[BoxShadow], t: f32) -> Option<Arc<[BoxShadow]>> {
    let none = |like: &BoxShadow| BoxShadow {
        offset_x: 0.0,
        offset_y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: Color::TRANSPARENT,
        inset: like.inset,
    };
    (0..a.len().max(b.len()))
        .map(|i| {
            let x = a.get(i).copied().or_else(|| b.get(i).map(none))?;
            let y = b.get(i).copied().or_else(|| a.get(i).map(none))?;
            (x.inset == y.inset).then(|| BoxShadow {
                offset_x: lerp(x.offset_x, y.offset_x, t),
                offset_y: lerp(x.offset_y, y.offset_y, t),
                blur: lerp(x.blur, y.blur, t).max(0.0),
                spread: lerp(x.spread, y.spread, t),
                color: lerp_color(x.color, y.color, t),
                inset: x.inset,
            })
        })
        .collect()
}

/// The filter function of the kind of `op` that changes nothing.
pub(crate) fn idle_filter(op: &FilterOp) -> Option<FilterOp> {
    use FilterOp as F;
    Some(match op {
        F::Grayscale(_) => F::Grayscale(0.0),
        F::Sepia(_) => F::Sepia(0.0),
        F::Saturate(_) => F::Saturate(1.0),
        F::HueRotate(_) => F::HueRotate(0.0),
        F::Invert(_) => F::Invert(0.0),
        F::Opacity(_) => F::Opacity(1.0),
        F::Brightness(_) => F::Brightness(1.0),
        F::Contrast(_) => F::Contrast(1.0),
        F::Blur(_) => F::Blur(0.0),
        F::DropShadow { .. } => F::DropShadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            color: Color::TRANSPARENT,
        },
        _ => return None,
    })
}

/// One filter function between two of the same kind.
pub(crate) fn lerp_filter(a: &FilterOp, b: &FilterOp, t: Share) -> Option<FilterOp> {
    use FilterOp as F;
    let mix = |a: &f32, b: &f32| lerp(*a, *b, t).max(0.0);
    let part = |a: &f32, b: &f32| lerp(*a, *b, t).clamp(0.0, 1.0);
    Some(match (a, b) {
        (F::Grayscale(a), F::Grayscale(b)) => F::Grayscale(part(a, b)),
        (F::Sepia(a), F::Sepia(b)) => F::Sepia(part(a, b)),
        (F::Saturate(a), F::Saturate(b)) => F::Saturate(mix(a, b)),
        (F::HueRotate(a), F::HueRotate(b)) => F::HueRotate(lerp(*a, *b, t)),
        (F::Invert(a), F::Invert(b)) => F::Invert(part(a, b)),
        (F::Opacity(a), F::Opacity(b)) => F::Opacity(part(a, b)),
        (F::Brightness(a), F::Brightness(b)) => F::Brightness(mix(a, b)),
        (F::Contrast(a), F::Contrast(b)) => F::Contrast(mix(a, b)),
        (F::Blur(a), F::Blur(b)) => F::Blur(mix(a, b)),
        (
            F::DropShadow { x, y, blur, color },
            F::DropShadow {
                x: x1,
                y: y1,
                blur: blur1,
                color: color1,
            },
        ) => F::DropShadow {
            x: lerp(*x, *x1, t),
            y: lerp(*y, *y1, t),
            blur: mix(blur, blur1),
            color: lerp_color(*color, *color1, t),
        },
        _ => return None,
    })
}

/// Filter lists of the same functions mix one by one; what a shorter list
/// lacks changes nothing.
fn lerp_filters(a: &[FilterOp], b: &[FilterOp], t: f32) -> Option<Arc<[FilterOp]>> {
    (0..a.len().max(b.len()))
        .map(|i| {
            let idle = |l: &[FilterOp]| l.get(i).and_then(idle_filter);
            let x = a.get(i).cloned().or_else(|| idle(b))?;
            let y = b.get(i).cloned().or_else(|| idle(a))?;
            lerp_filter(&x, &y, t.into())
        })
        .collect()
}

/// Interpolate colors in premultiplied sRGB (as browsers do for
/// transitions from/to transparency).
pub(crate) fn lerp_color(a: Color, b: Color, t: impl Into<Share>) -> Color {
    let t = t.into();
    let (aa, ba) = (a.a as f32 / 255.0, b.a as f32 / 255.0);
    let alpha = lerp(aa, ba, t).min(1.0);
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let ch = |x: u8, y: u8, ax: f32, ay: f32| {
        let v = (x as f32 * ax * t.from + y as f32 * ay * t.to) / alpha;
        // (178.49999 is a half that lost its last bit.)
        (v + 1e-3).round().clamp(0.0, 255.0) as u8
    };
    Color {
        r: ch(a.r, b.r, aa, ba),
        g: ch(a.g, b.g, aa, ba),
        b: ch(a.b, b.b, aa, ba),
        a: (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
    }
}

pub(crate) fn lerp_lin(a: Lin, b: Lin, t: f32) -> Lin {
    Lin::linear(lerp(a.px, b.px, t), lerp(a.pct, b.pct, t))
}

pub(crate) fn lp_to_lin(l: LengthPercentage) -> Lin {
    match l {
        LengthPercentage::Px(v) => Lin::linear(v, 0.0),
        LengthPercentage::Percent(p) => Lin::linear(0.0, p),
        LengthPercentage::Calc(c) => Lin::linear(c.px, c.percent),
    }
}

pub(crate) fn lin_to_lp(l: Lin) -> LengthPercentage {
    if l.pct == 0.0 {
        LengthPercentage::Px(l.px)
    } else if l.px == 0.0 {
        LengthPercentage::Percent(l.pct)
    } else {
        LengthPercentage::Calc(CalcLength::linear(l.px, l.pct))
    }
}

pub(crate) fn lpa_to_lin(l: LengthPercentageAuto) -> Option<Lin> {
    Some(match l {
        LengthPercentageAuto::Auto
        | LengthPercentageAuto::MinContent
        | LengthPercentageAuto::MaxContent
        | LengthPercentageAuto::FitContent
        | LengthPercentageAuto::Size(..) => return None,
        LengthPercentageAuto::Px(v) => Lin::linear(v, 0.0),
        LengthPercentageAuto::Percent(p) => Lin::linear(0.0, p),
        LengthPercentageAuto::Calc(c) => Lin::linear(c.px, c.percent),
    })
}

pub(crate) fn lin_to_lpa(l: Lin) -> LengthPercentageAuto {
    match lin_to_lp(l) {
        LengthPercentage::Px(v) => LengthPercentageAuto::Px(v),
        LengthPercentage::Percent(p) => LengthPercentageAuto::Percent(p),
        LengthPercentage::Calc(c) => LengthPercentageAuto::Calc(c),
    }
}

/// Interpolate two transform lists. Lists of the same shape interpolate
/// function by function (rotations by angle); otherwise both are composed
/// and their matrices interpolated.
pub(crate) fn lerp_ops(a: &[MOp], b: &[MOp], t: f32) -> Vec<MOp> {
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    let mut compatible = true;
    for i in 0..n {
        let x = a.get(i).copied().or_else(|| b.get(i).map(|o| o.identity()));
        let y = b.get(i).copied().or_else(|| a.get(i).map(|o| o.identity()));
        let (Some(x), Some(y)) = (x, y) else {
            compatible = false;
            break;
        };
        match (x, y) {
            (MOp::Translate(ax, ay), MOp::Translate(bx, by)) => {
                out.push(MOp::Translate(lerp_lin(ax, bx, t), lerp_lin(ay, by, t)));
            }
            (MOp::Scale(ax, ay), MOp::Scale(bx, by)) => {
                out.push(MOp::Scale(lerp(ax, bx, t), lerp(ay, by, t)));
            }
            (MOp::Rotate(ad), MOp::Rotate(bd)) => out.push(MOp::Rotate(lerp(ad, bd, t))),
            (MOp::TranslateZ(a), MOp::TranslateZ(b)) => out.push(MOp::TranslateZ(lerp(a, b, t))),
            (MOp::ScaleZ(a), MOp::ScaleZ(b)) => out.push(MOp::ScaleZ(lerp(a, b, t))),
            (MOp::RotateAxis(axis, a), MOp::RotateAxis(other, b))
                if axis == other || a == 0.0 || b == 0.0 =>
            {
                let axis = if a == 0.0 { other } else { axis };
                out.push(MOp::RotateAxis(axis, lerp(a, b, t)));
            }
            (MOp::Perspective(a), MOp::Perspective(b)) => {
                out.push(MOp::Perspective(lerp(a, b, t)));
            }
            (MOp::Matrix3d(m), MOp::Matrix3d(k)) => {
                out.push(MOp::Matrix3d(std::array::from_fn(|i| lerp(m[i], k[i], t))));
            }
            (MOp::Linear(m), MOp::Linear(k)) => out.push(MOp::Linear([
                lerp(m[0], k[0], t),
                lerp(m[1], k[1], t),
                lerp(m[2], k[2], t),
                lerp(m[3], k[3], t),
            ])),
            _ => {
                compatible = false;
                break;
            }
        }
    }
    if compatible {
        return out;
    }
    let idle = |l: &[MOp]| l.iter().any(MOp::is_idle_depth);
    if idle(a) || idle(b) {
        let keep =
            |l: &[MOp]| -> Vec<MOp> { l.iter().filter(|o| !o.is_idle_depth()).copied().collect() };
        return lerp_ops(&keep(a), &keep(b), t);
    }
    if !a.iter().chain(b).all(MOp::is_flat) {
        // Lists of different shapes that leave the plane: their matrices
        // (percentages count as zero).
        let (a, b) = (matrix_of(a), matrix_of(b));
        return vec![MOp::Matrix3d(std::array::from_fn(|i| lerp(a[i], b[i], t)))];
    }
    // Fallback: interpolate the composed affine maps.
    let (la, ta) = compose(a);
    let (lb, tb) = compose(b);
    let l = [
        lerp(la[0], lb[0], t),
        lerp(la[1], lb[1], t),
        lerp(la[2], lb[2], t),
        lerp(la[3], lb[3], t),
    ];
    vec![
        MOp::Translate(lerp_lin(ta.0, tb.0, t), lerp_lin(ta.1, tb.1, t)),
        MOp::Linear(l),
    ]
}

type Dot = (f32, f32);

/// The point `distance` along the subpaths `lines` (with whether each is
/// closed) and the direction there in degrees. Percentages are of the whole
/// length; a closed path goes round, an open one ends.
pub(crate) fn along(lines: &[(Vec<(f32, f32)>, bool)], distance: Lin) -> Option<(f32, f32, f32)> {
    let mut segments: Vec<(Dot, Dot, f32)> = Vec::new();
    for (points, closed) in lines {
        let last = closed
            .then(|| [*points.last()?, *points.first()?].into())
            .flatten();
        let pairs = points.windows(2).map(|w| [w[0], w[1]]).chain(last);
        for [a, b] in pairs {
            let len = (b.0 - a.0).hypot(b.1 - a.1);
            if len > 0.0 {
                segments.push((a, b, len));
            }
        }
    }
    let total: f32 = segments.iter().map(|s| s.2).sum();
    let Some(&(a, ..)) = segments.first() else {
        let &(x, y) = lines.first()?.0.first()?;
        return Some((x, y, 0.0));
    };
    let mut at = distance.resolve(total);
    at = if matches!(lines, [(_, true)]) {
        at.rem_euclid(total)
    } else {
        at.clamp(0.0, total)
    };
    let mut place = (a.0, a.1, 0.0);
    for ((x0, y0), (x1, y1), len) in segments {
        let t = (at / len).clamp(0.0, 1.0);
        let angle = (y1 - y0).atan2(x1 - x0).to_degrees();
        place = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, angle);
        if at < len {
            break;
        }
        at -= len;
    }
    Some(place)
}

/// The computed form of `ops`.
pub(crate) fn computed_ops(ops: &[MOp]) -> Vec<TransformOp> {
    ops.iter()
        .filter(|op| !op.is_idle_depth())
        .map(|op| match *op {
            MOp::Translate(x, y) => TransformOp::Translate(lin_to_lp(x), lin_to_lp(y)),
            MOp::Scale(a, b) => TransformOp::Scale(a, b),
            MOp::Rotate(deg) => TransformOp::Linear(crate::cascade::rotation_matrix(deg)),
            MOp::Linear(m) => TransformOp::Linear(m),
            MOp::TranslateZ(z) => TransformOp::TranslateZ(z),
            MOp::ScaleZ(s) => TransformOp::ScaleZ(s),
            MOp::RotateAxis(axis, deg) => TransformOp::RotateAxis(axis, deg),
            MOp::Perspective(k) => TransformOp::Perspective(k),
            MOp::Matrix3d(m) => TransformOp::Matrix3d(Box::new(m)),
        })
        .collect()
}

fn matrix_of(ops: &[MOp]) -> [f32; 16] {
    let origin = TransformOrigin {
        x: LengthPercentage::ZERO,
        y: LengthPercentage::ZERO,
        z: 0.0,
    };
    let empty = lumen_common::geom::Rect::default();
    transform_mat4(&computed_ops(ops), origin, &empty)
        .0
        .map(|v| v as f32)
}

/// Compose a flat transform list to `p ↦ L·p + T`.
fn compose(ops: &[MOp]) -> ([f32; 4], (Lin, Lin)) {
    let mut l = [1.0, 0.0, 0.0, 1.0];
    let mut t = (Lin::linear(0.0, 0.0), Lin::linear(0.0, 0.0));
    for op in ops {
        match op {
            MOp::Translate(x, y) => {
                // C∘f = L·p + (T + L·t).
                let tx = t.0.add(x.scale(l[0])).add(y.scale(l[2]));
                let ty = t.1.add(x.scale(l[1])).add(y.scale(l[3]));
                t = (tx, ty);
            }
            MOp::Scale(sx, sy) => {
                l = [l[0] * sx, l[1] * sy, l[2] * sx, l[3] * sy];
            }
            MOp::Rotate(deg) => {
                let (s, c) = deg.to_radians().sin_cos();
                l = mul(l, [c, s, -s, c]);
            }
            MOp::Linear(m) => l = mul(l, *m),
            // `lerp_ops` composes flat lists only.
            _ => {}
        }
    }
    (l, t)
}

/// The product of two 2×2 linear maps (`a` after `b`).
fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn anim(duration: f32, delay: f32, iterations: f32) -> Anim {
        Anim {
            name: Arc::from("k"),
            duration,
            delay,
            iterations,
            first: 0.0,
            direction: AnimationDirection::Normal,
            fill: AnimationFillMode::None,
            timing: TimingFunction::Linear,
            start: Instant::now(),
            paused: None,
            scripted: false,
            effect: None,
            empty: false,
            drive: None,
            position: None,
        }
    }

    #[test]
    fn timing_functions_cover_the_range() {
        assert_eq!(TimingFunction::Linear.eval(0.25), 0.25);
        assert_eq!(TimingFunction::Ease.eval(0.0), 0.0);
        assert!((TimingFunction::Ease.eval(1.0) - 1.0).abs() < 1e-4);
        let mid = TimingFunction::Ease.eval(0.5);
        assert!(mid > 0.5 && mid < 1.0, "ease is faster at the start: {mid}");
        assert!(TimingFunction::EaseIn.eval(0.5) < 0.5);
        assert!(TimingFunction::EaseOut.eval(0.5) > 0.5);
        // steps(2, end): 0 for the first half, 0.5 after.
        let s = TimingFunction::Steps(2, lumen_common::style::StepPosition::JumpEnd);
        assert_eq!(s.eval(0.0), 0.0);
        assert_eq!(s.eval(0.49), 0.0);
        assert_eq!(s.eval(0.5), 0.5);
        assert_eq!(s.eval(1.0), 1.0);
        assert_eq!(TimingFunction::StepEnd.eval(0.9), 0.0);
        assert_eq!(TimingFunction::StepStart.eval(0.1), 1.0);
        assert_eq!(
            TimingFunction::from_css("cubic-bezier(0.1,0.2,0.3,1)"),
            Some(TimingFunction::CubicBezier(0.1, 0.2, 0.3, 1.0))
        );
    }

    #[test]
    fn iteration_direction_and_fill() {
        let mut a = anim(1.0, 0.5, 2.0);
        // Delay: no fill → nothing; backwards fill → the first frame.
        assert_eq!(a.progress_at(0.25), None);
        a.fill = AnimationFillMode::Both;
        assert_eq!(a.progress_at(0.25), Some(0.0));
        // First iteration, half way, past the delay.
        assert_eq!(a.progress_at(1.0), Some(0.5));
        // Second iteration, quarter way in.
        assert_eq!(a.progress_at(2.25), Some(0.75));
        // Finished: forwards fill holds the last frame.
        assert_eq!(a.progress_at(2.6), Some(1.0));
        // Alternate reverses the odd iteration.
        a.direction = AnimationDirection::Alternate;
        assert_eq!(a.progress_at(2.25), Some(0.25));
        // Reverse plays every iteration backwards.
        a.direction = AnimationDirection::Reverse;
        assert!((a.progress_at(1.0).unwrap() - 0.5).abs() < 1e-4);
        assert!((a.progress_at(1.4).unwrap() - 0.1).abs() < 1e-3);
        // Infinite never ends, no fill applies before it starts.
        let mut inf = anim(2.0, 0.0, f32::INFINITY);
        inf.direction = AnimationDirection::Normal;
        assert_eq!(inf.progress_at(0.0), Some(0.0));
        assert_eq!(inf.progress_at(5.0), Some(0.5));
        assert!(!inf.finished(Instant::now() + Duration::from_secs(100_000)));
        // Fill-mode `none` drops out after the end.
        let end = a.progress_at(2.6);
        a.fill = AnimationFillMode::None;
        assert_eq!(a.progress_at(2.6), None, "underlying value, was {end:?}");
    }

    #[test]
    fn rotation_interpolates_by_angle() {
        let a = [MOp::Rotate(0.0)];
        let b = [MOp::Rotate(360.0)];
        assert_eq!(lerp_ops(&a, &b, 0.25), [MOp::Rotate(90.0)]);
        // An empty (none) endpoint pads with identity functions.
        assert_eq!(lerp_ops(&[], &b, 0.5), [MOp::Rotate(180.0)]);
        // Translations keep percentages.
        let c = [MOp::Translate(Lin::linear(0.0, 0.0), Lin::linear(0.0, 0.0))];
        let d = [MOp::Translate(
            Lin::linear(10.0, 0.0),
            Lin::linear(0.0, 0.5),
        )];
        let v = lerp_ops(&c, &d, 0.5);
        assert_eq!(
            v,
            [MOp::Translate(
                Lin::linear(5.0, 0.0),
                Lin::linear(0.0, 0.25)
            )]
        );
    }

    #[test]
    fn colors_interpolate_premultiplied() {
        let a = Color::rgba(255, 0, 0, 255);
        let b = Color::rgba(0, 0, 255, 255);
        assert_eq!(lerp_color(a, b, 0.5), Color::rgba(128, 0, 128, 255));
        // From transparent red: premultiplied keeps the hue.
        let t = Color::rgba(255, 0, 0, 0);
        let mid = lerp_color(t, b, 0.5);
        assert_eq!(mid.a, 128);
        assert_eq!((mid.r, mid.g), (0, 0));
    }

    #[test]
    fn transitions_hold_their_start_value_during_delay() {
        let from = MotionValue::Opacity(0.0);
        let t = Trans {
            prop: MotionProp::Opacity,
            name: "opacity",
            start: Instant::now(),
            unseen: 0,
            delay: 0.5,
            duration: 1.0,
            timing: TimingFunction::Linear,
            to: MotionValue::Opacity(1.0),
            back: from.clone(),
            from,
            part: 1.0,
            paused: None,
        };
        let now = t.start;
        assert_eq!(t.progress(now), Some(0.0));
        assert_eq!(t.progress(now + Duration::from_millis(500)), Some(0.0));
        assert_eq!(t.progress(now + Duration::from_millis(1000)), Some(0.5));
        assert_eq!(t.progress(now + Duration::from_millis(1600)), None);
    }
}
