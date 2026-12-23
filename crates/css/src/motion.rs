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
//! Only the properties browsers actually animate cheaply are interpolated:
//! `opacity`, `transform`, colors (`color`, `background-color`, border
//! colors), the common box lengths, and `visibility`. Other declared
//! properties keep their underlying value until the animation settles (the
//! final keyframe still applies through `keyframes::settled_blocks`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::dom::{Document, NodeId};
use lumen_common::matrix::Mat4;
use lumen_common::style::{
    AnimationDirection, AnimationFillMode, AnimationRun, CalcLength, Color, LengthPercentage,
    LengthPercentageAuto, MotionTarget, TimingFunction, TransformOp, TransformOrigin,
    TransformReach, Visibility, transform_mat4,
};
use lumen_common::timeline::Drive;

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
    Color(Color),
    /// The four border colors, `top/right/bottom/left`.
    BorderColors([Color; 4]),
    Transform(Vec<MOp>),
    Length(LengthPercentage),
    LengthAuto(LengthPercentageAuto),
    Visibility(Visibility),
}

impl MotionValue {
    /// Whether there are values between the two (none next to `auto`).
    pub(crate) fn interpolates_to(&self, to: &MotionValue) -> bool {
        match (self, to) {
            (MotionValue::LengthAuto(a), MotionValue::LengthAuto(b)) => {
                lpa_to_lin(*a).is_some() && lpa_to_lin(*b).is_some()
            }
            _ => true,
        }
    }

    pub(crate) fn interpolate(&self, to: &MotionValue, t: f32) -> Option<MotionValue> {
        let t = t.clamp(0.0, 1.0);
        Some(match (self, to) {
            (MotionValue::Opacity(a), MotionValue::Opacity(b)) => {
                MotionValue::Opacity(lerp(*a, *b, t))
            }
            (MotionValue::Color(a), MotionValue::Color(b)) => {
                MotionValue::Color(lerp_color(*a, *b, t))
            }
            (MotionValue::BorderColors(a), MotionValue::BorderColors(b)) => {
                let mut out = [Color::TRANSPARENT; 4];
                for (i, c) in out.iter_mut().enumerate() {
                    *c = lerp_color(a[i], b[i], t);
                }
                MotionValue::BorderColors(out)
            }
            (MotionValue::Transform(a), MotionValue::Transform(b)) => {
                MotionValue::Transform(lerp_ops(a, b, t))
            }
            (MotionValue::Length(a), MotionValue::Length(b)) => {
                MotionValue::Length(lin_to_lp(lerp_lin(lp_to_lin(*a), lp_to_lin(*b), t)))
            }
            (MotionValue::LengthAuto(a), MotionValue::LengthAuto(b)) => {
                let (Some(a), Some(b)) = (lpa_to_lin(*a), lpa_to_lin(*b)) else {
                    let pick = if t < 0.5 { self } else { to };
                    return Some(pick.clone());
                };
                MotionValue::LengthAuto(lin_to_lpa(lerp_lin(a, b, t)))
            }
            (MotionValue::Visibility(a), MotionValue::Visibility(b)) => {
                // Visible all along when either end is (css-values, 3.4).
                let visible = |v: &Visibility| *v == Visibility::Visible;
                MotionValue::Visibility(match t {
                    0.0 => *a,
                    1.0 => *b,
                    _ if visible(a) || visible(b) => Visibility::Visible,
                    _ if t < 0.5 => *a,
                    _ => *b,
                })
            }
            _ => return None,
        })
    }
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
    /// All four border colors.
    BorderColor,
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
                | MotionProp::BorderColor
                | MotionProp::BorderTopColor
                | MotionProp::BorderRightColor
                | MotionProp::BorderBottomColor
                | MotionProp::BorderLeftColor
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
            "border-color" => MotionProp::BorderColor,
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
    pub direction: AnimationDirection,
    pub fill: AnimationFillMode,
    pub timing: TimingFunction,
    pub start: Instant,
    /// What its keyframes animate (`None`: not looked at yet).
    pub effect: Option<Effect>,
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
            direction: run.direction,
            fill: run.fill,
            timing: run.timing,
            start,
            effect: None,
            drive: run.drive.clone(),
            position: None,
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

    /// The eased keyframe offset (0..=1) to show now; `None` when the
    /// animation contributes nothing (outside its filled interval).
    pub(crate) fn progress(&self, now: Instant) -> Option<f32> {
        self.progress_at(now.saturating_duration_since(self.start).as_secs_f32())
    }

    /// [`Self::progress`] at `elapsed` seconds since the start.
    pub(crate) fn progress_at(&self, elapsed: f32) -> Option<f32> {
        if self.drive.is_some() {
            return self.driven_progress();
        }
        self.progress_at_clock(elapsed)
    }

    fn progress_at_clock(&self, elapsed: f32) -> Option<f32> {
        if self.duration <= 0.0
            || self.duration.is_nan()
            || self.iterations <= 0.0
            || self.iterations.is_nan()
        {
            return None;
        }
        let t = elapsed - self.delay;
        if t < 0.0 {
            return self.fill.backwards().then(|| self.directed(0.0, 0.0));
        }
        let total = self.duration * self.iterations;
        if total.is_finite() && t >= total {
            if !self.fill.forwards() {
                return None;
            }
            // The last iteration's end.
            let last = (self.iterations.ceil() - 1.0).max(0.0);
            let frac = (self.iterations - last).clamp(0.0, 1.0);
            return Some(self.directed(frac, last));
        }
        let local = t / self.duration;
        let last = if self.iterations.is_finite() {
            (self.iterations.ceil() - 1.0).max(0.0)
        } else {
            f32::INFINITY
        };
        let i = local.floor().min(last);
        let frac = (local - i).clamp(0.0, 1.0);
        Some(self.directed(frac, i))
    }

    /// Whether the active interval (and delay) is over.
    pub(crate) fn finished(&self, now: Instant) -> bool {
        if !self.iterations.is_finite() || self.drive.is_some() {
            return false;
        }
        let elapsed = now.saturating_duration_since(self.start).as_secs_f32();
        let end = self.delay.max(0.0) + self.duration * self.iterations;
        elapsed >= end
    }

    /// Apply the direction of iteration `iteration` to `frac`, then the
    /// timing function.
    fn directed(&self, frac: f32, iteration: f32) -> f32 {
        let even = (iteration as u64).is_multiple_of(2);
        let forward = match self.direction {
            AnimationDirection::Normal => true,
            AnimationDirection::Reverse => false,
            AnimationDirection::Alternate => even,
            AnimationDirection::AlternateReverse => !even,
        };
        let p = if forward { frac } else { 1.0 - frac };
        self.timing.eval(p)
    }
}

/// One running transition.
#[derive(Clone, Debug)]
pub(crate) struct Trans {
    pub prop: MotionProp,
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
        let elapsed = now.saturating_duration_since(self.start).as_secs_f32();
        let t = elapsed - self.delay;
        if t < 0.0 {
            return Some(0.0);
        }
        if self.duration <= 0.0 || self.duration.is_nan() || t >= self.duration {
            return None;
        }
        if self.unseen > 0 {
            return Some(0.0);
        }
        Some(self.timing.eval(t / self.duration))
    }
}

/// The document's running animations and transitions.
#[derive(Debug)]
pub(crate) struct Motion {
    pub anims: HashMap<NodeId, Vec<Anim>>,
    pub trans: HashMap<NodeId, Vec<Trans>>,
    /// Transitions that ended in the last tick: their property must not
    /// start another transition in the restyle that follows (the change
    /// from the last animated value to the target is not a style change).
    finished: Vec<(NodeId, MotionProp)>,
    /// The instant styles are being computed for.
    pub now: Instant,
}

impl Default for Motion {
    fn default() -> Motion {
        Motion {
            anims: HashMap::new(),
            trans: HashMap::new(),
            finished: Vec::new(),
            now: Instant::now(),
        }
    }
}

impl Motion {
    pub(crate) fn is_empty(&self) -> bool {
        self.anims.is_empty() && self.trans.is_empty()
    }

    /// The elements with something running, in document slot order.
    pub(crate) fn targets(&self) -> Vec<MotionTarget> {
        let mut out: Vec<MotionTarget> = Vec::new();
        let mut add = |node: NodeId,
                       effect: Option<Effect>,
                       span: (Instant, Option<Instant>),
                       fresh: bool| {
            // Not looked at yet: it may move anything.
            let effect = effect.unwrap_or(Effect {
                layout: true,
                transform: None,
            });
            match out.iter_mut().rev().find(|t| t.node == node) {
                Some(t) => {
                    let mut all = Effect {
                        layout: t.layout,
                        transform: t.transform,
                    };
                    all.add(effect);
                    (t.layout, t.transform) = (all.layout, all.transform);
                    t.from = t.from.min(span.0);
                    t.fresh |= fresh;
                    t.end = match (t.end, span.1) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
                None => out.push(MotionTarget {
                    node,
                    layout: effect.layout,
                    transform: effect.transform,
                    from: span.0,
                    end: span.1,
                    fresh,
                }),
            }
        };
        for (&node, runs) in &self.anims {
            // An element's runs are added back to back.
            for a in runs.iter().filter(|a| a.drive.is_none()) {
                add(node, a.effect, a.span(), false);
            }
            for t in self.trans.get(&node).into_iter().flatten() {
                add(node, Some(t.effect()), t.span(), t.unseen > 0);
            }
        }
        for (&node, list) in &self.trans {
            if !self.anims.contains_key(&node) {
                for t in list {
                    add(node, Some(t.effect()), t.span(), t.unseen > 0);
                }
            }
        }
        out.sort_unstable_by_key(|t| t.node);
        out
    }

    /// The keyframes may have changed: look at them again.
    pub(crate) fn forget_effects(&mut self) {
        for a in self.anims.values_mut().flatten() {
            a.effect = None;
        }
    }

    pub(crate) fn set_effect(&mut self, node: NodeId, name: &str, effect: Effect) {
        for a in self.anims.get_mut(&node).into_iter().flatten() {
            if &*a.name == name {
                a.effect = Some(effect);
            }
        }
    }

    /// The element has a running animation or transition (its computed
    /// style depends on the node, not only on its matched rules).
    pub(crate) fn has(&self, node: NodeId) -> bool {
        self.anims.contains_key(&node) || self.trans.contains_key(&node)
    }

    /// The node's `name` animation is interpolating (its settled final
    /// keyframe must not apply).
    pub(crate) fn running(&self, node: NodeId, name: &str) -> bool {
        self.anims
            .get(&node)
            .is_some_and(|runs| runs.iter().any(|a| &*a.name == name))
    }

    /// Record an animation that just started.
    pub(crate) fn start_anim(&mut self, node: NodeId, run: &AnimationRun) {
        if run.drive.is_none() && (run.duration <= 0.0 || run.duration.is_nan())
            || run.iterations <= 0.0
            || run.iterations.is_nan()
        {
            return;
        }
        let runs = self.anims.entry(node).or_default();
        if !runs.iter().any(|a| a.name == run.name) {
            runs.push(Anim::new(run, self.now));
        }
    }

    /// What drives a running animation changed.
    pub(crate) fn redrive(&mut self, node: NodeId, run: &AnimationRun) {
        let runs = self.anims.get_mut(&node).into_iter().flatten();
        for a in runs.filter(|a| a.name == run.name && a.drive != run.drive) {
            a.drive.clone_from(&run.drive);
        }
    }

    /// Drop the node's animations whose name is no longer in `keep`.
    pub(crate) fn retain_anims(&mut self, node: NodeId, keep: impl Fn(&str) -> bool) {
        if let Some(runs) = self.anims.get_mut(&node) {
            runs.retain(|a| keep(&a.name));
            if runs.is_empty() {
                self.anims.remove(&node);
            }
        }
    }

    /// Record a transition that just started (restarting one for the same
    /// property).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_trans(
        &mut self,
        node: NodeId,
        prop: MotionProp,
        duration: f32,
        delay: f32,
        timing: TimingFunction,
        from: MotionValue,
        to: MotionValue,
    ) {
        // (No duration but a delay: the change is held back, as in
        // `transition: visibility 0s .3s`.)
        if duration.max(0.0) + delay <= 0.0 || duration.is_nan() {
            return;
        }
        let list = self.trans.entry(node).or_default();
        list.retain(|t| t.prop != prop);
        list.push(Trans {
            prop,
            start: self.now,
            unseen: 2,
            delay,
            duration,
            timing,
            from,
            to,
        });
    }

    /// Restart the node's transition of `prop` from its current value
    /// towards a new target (the underlying value changed mid-flight).
    pub(crate) fn restart_trans(
        &mut self,
        node: NodeId,
        prop: MotionProp,
        from: MotionValue,
        to: MotionValue,
    ) {
        let Some(list) = self.trans.get_mut(&node) else {
            return;
        };
        let Some(t) = list.iter_mut().find(|t| t.prop == prop) else {
            return;
        };
        t.from = from;
        t.to = to;
        t.start = self.now;
        t.delay = 0.0;
    }

    /// A transition of `prop` is running on the element.
    pub(crate) fn has_trans(&self, node: NodeId, prop: MotionProp) -> bool {
        self.trans
            .get(&node)
            .is_some_and(|list| list.iter().any(|t| t.prop == prop))
    }

    /// A transition of `prop` ended in the last tick (its change to the
    /// target is not a new style change).
    pub(crate) fn take_finished(&mut self, node: NodeId, prop: MotionProp) -> bool {
        let before = self.finished.len();
        self.finished.retain(|&(n, p)| !(n == node && p == prop));
        self.finished.len() != before
    }

    /// The element's transition of `prop` is over: it `ended` in this
    /// restyle (whose change to the target starts no other), or the element
    /// no longer transitions the property.
    pub(crate) fn end_trans(&mut self, node: NodeId, prop: MotionProp, ended: bool) {
        if let Some(list) = self.trans.get_mut(&node) {
            list.retain(|t| t.prop != prop);
            if list.is_empty() {
                self.trans.remove(&node);
            }
        }
        if ended {
            self.finished.push((node, prop));
        }
    }

    /// After a restyle: what ended before it has had its last change.
    pub(crate) fn settled(mut self) -> Motion {
        self.finished.clear();
        self
    }

    /// Forget everything the element ran (removed, hidden).
    pub(crate) fn cancel(&mut self, node: NodeId) {
        self.anims.remove(&node);
        self.trans.remove(&node);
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
        let skip = |node: &NodeId| only.is_some_and(|o| o.binary_search(node).is_err());
        self.now = now;
        self.finished.clear();
        let visible = |node: NodeId| {
            doc.is_connected(node)
                && styles
                    .get(node)
                    .is_some_and(|s| s.display != lumen_common::style::Display::None)
        };
        let mut nodes = Vec::new();
        let anims = std::mem::take(&mut self.anims);
        for (node, mut runs) in anims {
            if skip(&node) {
                self.anims.insert(node, runs);
                continue;
            }
            if !visible(node) {
                continue;
            }
            let before = runs.len();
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
            if skip(&node) {
                self.trans.insert(node, list);
                continue;
            }
            if !visible(node) {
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
        nodes.sort_unstable_by_key(|n| n.index());
        nodes.dedup();
        nodes
    }
}

pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Interpolate colors in premultiplied sRGB (as browsers do for
/// transitions from/to transparency).
pub(crate) fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let (aa, ba) = (a.a as f32 / 255.0, b.a as f32 / 255.0);
    let alpha = lerp(aa, ba, t);
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let ch = |x: u8, y: u8, ax: f32, ay: f32| {
        ((x as f32 * ax) * (1.0 - t) + (y as f32 * ay) * t) / alpha
    };
    Color {
        r: ch(a.r, b.r, aa, ba).round().clamp(0.0, 255.0) as u8,
        g: ch(a.g, b.g, aa, ba).round().clamp(0.0, 255.0) as u8,
        b: ch(a.b, b.b, aa, ba).round().clamp(0.0, 255.0) as u8,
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
        | LengthPercentageAuto::FitContent => return None,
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
            direction: AnimationDirection::Normal,
            fill: AnimationFillMode::None,
            timing: TimingFunction::Linear,
            start: Instant::now(),
            effect: None,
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
            start: Instant::now(),
            unseen: 0,
            delay: 0.5,
            duration: 1.0,
            timing: TimingFunction::Linear,
            to: MotionValue::Opacity(1.0),
            from,
        };
        let now = t.start;
        assert_eq!(t.progress(now), Some(0.0));
        assert_eq!(t.progress(now + Duration::from_millis(500)), Some(0.0));
        assert_eq!(t.progress(now + Duration::from_millis(1000)), Some(0.5));
        assert_eq!(t.progress(now + Duration::from_millis(1600)), None);
    }
}
