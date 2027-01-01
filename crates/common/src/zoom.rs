//! CSS `zoom` (CSS Viewport §4, as Chromium has it since version 128).
//!
//! A [`ComputedStyle`] that layout and paint read holds *used* lengths:
//! each is the computed one times the zoom of the element and all its
//! ancestors. What the element inherits to its children, what animations
//! mix and what scripts are told are the lengths before that, in
//! [`Zoomed::plain`]. An element that is not zoomed has neither.

use std::sync::Arc;

use crate::geom::Edges;
use crate::style::{
    AnchorLength, AnchorStyle, AppliedDecoration, BorderImage, BorderImageLength,
    BorderImageSource, BoxShadow, CalcLength, ClipPath, ComputedStyle, CornerRadius,
    DecorationThickness, FilterOp, GapRule, Gradient, GradientKind, GradientLayer, ImageLayer,
    LayerGeometry, LayerSize, LengthPercentage, LengthPercentageAuto, LineHeight, MaskImage,
    MaskLayer, PropertyText, RadialSize, ShapeRadius, Space, TrackSize, TransformOp, VerticalAlign,
};

/// See the module.
#[derive(Clone, Debug, PartialEq)]
pub struct Zoomed {
    /// The element's `zoom` times those of its ancestors.
    pub factor: f32,
    /// The style before zooming.
    pub plain: Arc<ComputedStyle>,
}

/// The unmodelled properties ([`PropertyText`]) with lengths that layout,
/// paint or scrolling read.
fn holds_lengths(name: &str) -> bool {
    matches!(
        name,
        "-webkit-text-stroke-width"
            | "overflow-clip-margin"
            | "tab-size"
            | "text-decoration-inset"
            | "view-timeline-inset"
    ) || name.starts_with("scroll-margin-")
        || name.starts_with("scroll-padding-")
}

/// `text` with its `px` lengths times `k`.
fn px_times(text: &str, k: f32) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for (i, part) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let head = part.len() - part.trim_start_matches('(').len();
        let tail = part.trim_end_matches([')', ',']).len().max(head);
        let (open, rest) = part.split_at(head);
        let (length, close) = rest.split_at(tail - head);
        match length.strip_suffix("px").map(str::parse::<f32>) {
            Some(Ok(v)) => out.push_str(&format!("{open}{}px{close}", v * k)),
            _ => out.push_str(part),
        }
    }
    out
}

/// Lengths times a factor; percentages stay.
#[derive(Clone, Copy)]
struct By(f32);

impl By {
    fn px(self, v: f32) -> f32 {
        v * self.0
    }

    fn calc(self, c: CalcLength) -> CalcLength {
        c.scale(self.0, 1.0)
    }

    fn lp(self, v: LengthPercentage) -> LengthPercentage {
        match v {
            LengthPercentage::Px(v) => LengthPercentage::Px(self.px(v)),
            LengthPercentage::Percent(_) => v,
            LengthPercentage::Calc(c) => LengthPercentage::Calc(self.calc(c)),
        }
    }

    fn lpa(self, v: LengthPercentageAuto) -> LengthPercentageAuto {
        use LengthPercentageAuto as L;
        match v {
            L::Px(v) => L::Px(self.px(v)),
            L::Calc(c) => L::Calc(self.calc(c)),
            L::Size(basis, c) => L::Size(basis, self.calc(c)),
            L::Auto | L::Percent(_) | L::MinContent | L::MaxContent | L::FitContent => v,
        }
    }

    fn pair(
        self,
        (x, y): (LengthPercentage, LengthPercentage),
    ) -> (LengthPercentage, LengthPercentage) {
        (self.lp(x), self.lp(y))
    }

    fn track(self, t: &TrackSize) -> TrackSize {
        match t {
            TrackSize::Px(v) => TrackSize::Px(self.px(*v)),
            TrackSize::MinMax(a, b) => {
                TrackSize::MinMax(Box::new(self.track(a)), Box::new(self.track(b)))
            }
            TrackSize::FitContent(l) => TrackSize::FitContent(self.lp(*l)),
            TrackSize::AutoRepeat { fit, tracks } => TrackSize::AutoRepeat {
                fit: *fit,
                tracks: tracks.iter().map(|t| self.track(t)).collect(),
            },
            TrackSize::Calc(c) => TrackSize::Calc(self.calc(*c)),
            TrackSize::Auto
            | TrackSize::Percent(_)
            | TrackSize::Fr(_)
            | TrackSize::MinContent
            | TrackSize::MaxContent => t.clone(),
        }
    }

    fn tracks(self, list: &mut [TrackSize]) {
        for t in list {
            *t = self.track(t);
        }
    }

    fn shadows(self, list: &mut Arc<[BoxShadow]>) {
        if !list.is_empty() {
            *list = (list.iter())
                .map(|s| BoxShadow {
                    offset_x: self.px(s.offset_x),
                    offset_y: self.px(s.offset_y),
                    blur: self.px(s.blur),
                    spread: self.px(s.spread),
                    ..*s
                })
                .collect();
        }
    }

    fn filters(self, list: &mut Arc<[FilterOp]>) {
        let long = |f: &FilterOp| matches!(f, FilterOp::Blur(_) | FilterOp::DropShadow { .. });
        if list.iter().any(long) {
            *list = (list.iter())
                .map(|f| match f {
                    FilterOp::Blur(v) => FilterOp::Blur(self.px(*v)),
                    FilterOp::DropShadow { x, y, blur, color } => FilterOp::DropShadow {
                        x: self.px(*x),
                        y: self.px(*y),
                        blur: self.px(*blur),
                        color: *color,
                    },
                    f => f.clone(),
                })
                .collect();
        }
    }

    /// (A natural size grows as the pixels per length get fewer.)
    fn layer(self, g: &LayerGeometry) -> LayerGeometry {
        LayerGeometry {
            size: match g.size {
                LayerSize::Explicit(w, h) => LayerSize::Explicit(self.lpa(w), self.lpa(h)),
                s => s,
            },
            position_x: self.lp(g.position_x),
            position_y: self.lp(g.position_y),
            density: g.density / self.0,
            ..*g
        }
    }

    fn gradient(self, g: &mut Gradient) {
        let conic = matches!(g.kind, GradientKind::Conic { .. });
        match &mut g.kind {
            GradientKind::Linear(_) => {}
            GradientKind::Radial {
                size,
                position_x,
                position_y,
                ..
            } => {
                if let RadialSize::Explicit(x, y) = size {
                    (*x, *y) = self.pair((*x, *y));
                }
                (*position_x, *position_y) = self.pair((*position_x, *position_y));
            }
            GradientKind::Conic {
                position_x,
                position_y,
                ..
            } => (*position_x, *position_y) = self.pair((*position_x, *position_y)),
        }
        // (Those of a conic gradient are angles.)
        if !conic {
            for stop in &mut g.stops {
                stop.position = stop.position.map(|p| self.lp(p));
            }
            for (_, at) in &mut g.hints {
                *at = self.lp(*at);
            }
        }
    }

    fn mask(self, m: &mut MaskImage) {
        if let MaskImage::Gradient(g) = m {
            self.gradient(Arc::make_mut(g));
        }
    }

    fn border_image(self, b: &mut BorderImage) {
        if let Some(BorderImageSource::Gradient(g)) = &mut b.source {
            self.gradient(g);
        }
        for l in b.width.iter_mut().chain(&mut b.outset) {
            if let BorderImageLength::Length(v) = l {
                *v = self.lp(*v);
            }
        }
    }

    fn clip_path(self, c: &ClipPath) -> ClipPath {
        let radius = |r: ShapeRadius| match r {
            ShapeRadius::Length(l) => ShapeRadius::Length(self.lp(l)),
            r => r,
        };
        match c {
            ClipPath::Inset { insets, radii } => ClipPath::Inset {
                insets: insets.map(|l| self.lp(l)),
                radii: radii.map(|l| self.lp(l)),
            },
            ClipPath::Circle { r, x, y } => ClipPath::Circle {
                r: radius(*r),
                x: self.lp(*x),
                y: self.lp(*y),
            },
            ClipPath::Ellipse { rx, ry, x, y } => ClipPath::Ellipse {
                rx: radius(*rx),
                ry: radius(*ry),
                x: self.lp(*x),
                y: self.lp(*y),
            },
            ClipPath::Polygon(points) => {
                ClipPath::Polygon(points.iter().map(|p| self.pair(*p)).collect())
            }
            ClipPath::Path { d, points } => ClipPath::Path {
                d: d.clone(),
                points: (points.iter())
                    .map(|&(x, y)| (self.px(x), self.px(y)))
                    .collect(),
            },
            ClipPath::Shape {
                even,
                from,
                commands,
            } => ClipPath::Shape {
                even: *even,
                from: self.pair(*from),
                commands: commands.iter().map(|c| c.map(&|l| self.lp(*l))).collect(),
            },
        }
    }

    fn transform_op(self, op: &TransformOp) -> TransformOp {
        match op {
            TransformOp::Translate(x, y) => TransformOp::Translate(self.lp(*x), self.lp(*y)),
            TransformOp::TranslateZ(z) => TransformOp::TranslateZ(self.px(*z)),
            // (One over a length.)
            TransformOp::Perspective(k) => TransformOp::Perspective(k / self.0),
            TransformOp::Matrix3d(m) => {
                let mut m = m.clone();
                for i in [12, 13, 14] {
                    m[i] *= self.0;
                }
                for i in [3, 7, 11] {
                    m[i] /= self.0;
                }
                TransformOp::Matrix3d(m)
            }
            TransformOp::Scale(..)
            | TransformOp::Linear(_)
            | TransformOp::ScaleZ(_)
            | TransformOp::RotateAxis(..) => op.clone(),
        }
    }

    fn anchor_length(self, a: &AnchorLength) -> AnchorLength {
        let boxed = |a: &AnchorLength| Box::new(self.anchor_length(a));
        let list = |l: &[AnchorLength]| l.iter().map(|a| self.anchor_length(a)).collect();
        match a {
            AnchorLength::Value(c) => AnchorLength::Value(self.calc(*c)),
            AnchorLength::Ref {
                name,
                func,
                fallback,
            } => AnchorLength::Ref {
                name: name.clone(),
                func: *func,
                fallback: fallback.as_deref().map(boxed),
            },
            AnchorLength::Sum(a, b) => AnchorLength::Sum(boxed(a), boxed(b)),
            AnchorLength::Scale(a, k) => AnchorLength::Scale(boxed(a), *k),
            AnchorLength::Min(l) => AnchorLength::Min(list(l)),
            AnchorLength::Max(l) => AnchorLength::Max(list(l)),
        }
    }

    fn anchor(self, a: &mut AnchorStyle) {
        let lengths = a.inset.iter_mut().chain(&mut a.size).chain(&mut a.margin);
        for l in lengths.flatten() {
            *l = self.anchor_length(l);
        }
        if !a.rules.is_empty() {
            a.rules = (a.rules.iter())
                .map(|(name, s)| (name.clone(), Arc::new((**s).clone().zoomed_by(self.0))))
                .collect();
        }
    }

    fn decoration(self, d: &AppliedDecoration) -> AppliedDecoration {
        AppliedDecoration {
            thickness: self.thickness(d.thickness),
            underline_offset: d.underline_offset.map(|o| self.lp(o)),
            font_size: self.px(d.font_size),
            ..*d
        }
    }

    fn thickness(self, t: DecorationThickness) -> DecorationThickness {
        match t {
            DecorationThickness::Length(l) => DecorationThickness::Length(self.lp(l)),
            t => t,
        }
    }

    /// Everything in `s` but the widths of borders and outlines.
    fn style(self, s: &mut ComputedStyle) {
        let edges = |e: &Edges<LengthPercentageAuto>| e.map(|v| self.lpa(v));
        s.inset = edges(&s.inset);
        s.margin = edges(&s.margin);
        s.padding = s.padding.map(|v| self.lp(v));
        for v in [
            &mut s.width,
            &mut s.height,
            &mut s.min_width,
            &mut s.min_height,
            &mut s.max_width,
            &mut s.max_height,
            &mut s.flex_basis,
            &mut s.column_width,
        ] {
            *v = self.lpa(*v);
        }
        for v in [&mut s.text_indent, &mut s.row_gap, &mut s.column_gap] {
            *v = self.lp(*v);
        }
        for v in [
            &mut s.font_size,
            &mut s.letter_spacing,
            &mut s.word_spacing,
            &mut s.outline_offset,
            &mut s.column_rule_width,
            &mut s.border_spacing.width,
            &mut s.border_spacing.height,
            &mut s.containment.intrinsic.0,
            &mut s.containment.intrinsic.1,
        ] {
            *v = self.px(*v);
        }
        if let Some(edges) = &mut s.clip {
            *edges = edges.map(|v| v.map(|v| self.px(v)));
        }
        s.border_radius = s.border_radius.map(|c| CornerRadius {
            x: self.lp(c.x),
            y: self.lp(c.y),
        });
        s.object_position = self.pair(s.object_position);
        s.stroke_width = s.stroke_width.map(|v| self.px(v));
        if let LineHeight::Px(v) = s.line_height {
            s.line_height = LineHeight::Px(self.px(v));
        }
        if let VerticalAlign::Px(v) = s.vertical_align {
            s.vertical_align = VerticalAlign::Px(self.px(v));
        }
        s.text_decoration_thickness = self.thickness(s.text_decoration_thickness);
        s.text_underline_offset = s.text_underline_offset.map(|v| self.lp(v));
        if let Some(d) = &mut s.decorations {
            *d = d.iter().map(|d| self.decoration(d)).collect();
        }

        if let Some(t) = &mut s.transform {
            (t.translate_x, t.translate_y) = self.pair((t.translate_x, t.translate_y));
        }
        let o = &mut s.transform_origin;
        ((o.x, o.y), o.z) = (self.pair((o.x, o.y)), self.px(o.z));
        if let Some(ops) = &mut s.transform_matrix {
            *ops = ops.iter().map(|op| self.transform_op(op)).collect();
        }
        if let Some(space) = &mut s.space {
            let (origin_x, origin_y) = self.pair((space.origin_x, space.origin_y));
            *space = Arc::new(Space {
                perspective: space.perspective.map(|v| self.px(v)),
                origin_x,
                origin_y,
                preserve: space.preserve,
            });
        }

        self.shadows(&mut s.box_shadow);
        self.shadows(&mut s.text_shadow);
        self.filters(&mut s.filter);
        self.filters(&mut s.backdrop_filter);
        if let Some(c) = &mut s.clip_path {
            *c = Arc::new(self.clip_path(c));
        }
        if let Some(b) = &mut s.border_image {
            self.border_image(Arc::make_mut(b));
        }
        if let Some(BorderImageSource::Gradient(g)) = s.list_style_image.as_mut().map(Arc::make_mut)
        {
            self.gradient(g);
        } else if let Some(BorderImageSource::Url(_, density)) =
            s.list_style_image.as_mut().map(Arc::make_mut)
        {
            *density /= self.0;
        }
        if s.background_image.is_some() || s.background_geometry.is_some() {
            s.background_geometry = Some(Arc::new(self.layer(s.background_geometry())));
        }
        if !s.background_layers.is_empty() {
            s.background_layers = (s.background_layers.iter())
                .map(|l| ImageLayer {
                    url: l.url.clone(),
                    geometry: self.layer(&l.geometry),
                })
                .collect();
        }
        if !s.background_gradients.is_empty() {
            s.background_gradients = (s.background_gradients.iter())
                .map(|l| {
                    let mut gradient = l.gradient.clone();
                    self.gradient(&mut gradient);
                    Arc::new(GradientLayer {
                        gradient,
                        geometry: self.layer(&l.geometry),
                        urls_above: l.urls_above,
                    })
                })
                .collect();
        }
        self.mask(&mut s.mask_image);
        if !s.mask_image.is_none() || s.mask_geometry.is_some() {
            s.mask_geometry = Some(Arc::new(self.layer(s.mask_geometry())));
        }
        if let Some(layers) = &mut s.mask_layers {
            for l in Arc::make_mut(layers) {
                let MaskLayer {
                    image, geometry, ..
                } = l;
                self.mask(image);
                *geometry = self.layer(geometry);
            }
        }

        self.tracks(&mut s.grid_template_columns);
        self.tracks(&mut s.grid_template_rows);
        self.tracks(&mut s.grid_auto_columns);
        self.tracks(&mut s.grid_auto_rows);
        if let Some(rule) = &mut s.row_rule {
            *rule = Arc::new(GapRule {
                width: self.px(rule.width),
                ..**rule
            });
        }
        if let Some(a) = &mut s.anchor {
            self.anchor(Arc::make_mut(a));
        }
        if let Some(texts) = &mut s.texts
            && texts.iter().any(|t| holds_lengths(t.name))
        {
            *texts = (texts.iter())
                .map(|t| PropertyText {
                    text: if holds_lengths(t.name) {
                        px_times(&t.text, self.0).into()
                    } else {
                        t.text.clone()
                    },
                    ..t.clone()
                })
                .collect();
        }
    }
}

impl ComputedStyle {
    /// The element's `zoom` times those of its ancestors.
    pub fn zoom(&self) -> f32 {
        self.zoomed.as_deref().map_or(1.0, |z| z.factor)
    }

    /// The style before zooming: what children inherit and scripts read.
    pub fn plain(&self) -> &ComputedStyle {
        self.zoomed.as_deref().map_or(self, |z| &z.plain)
    }

    /// [`Self::plain`] of a shared style.
    pub fn plain_arc(self: &Arc<Self>) -> Arc<ComputedStyle> {
        (self.zoomed.as_deref()).map_or_else(|| self.clone(), |z| z.plain.clone())
    }

    /// This style, not zoomed yet, `factor` times as large. The widths of
    /// its borders and outline are the ones after zooming already: whole
    /// device pixels of these count.
    pub fn zoomed_by(mut self, factor: f32) -> ComputedStyle {
        if factor == 1.0 {
            return self;
        }
        let unvisited =
            (self.unvisited.take()).map(|s| Arc::new(Arc::unwrap_or_clone(s).zoomed_by(factor)));
        let mut plain = self.clone();
        plain.border_width = plain.border_width.map(|w| w / factor);
        plain.outline_width /= factor;
        By(factor).style(&mut self);
        self.unvisited = unvisited;
        self.zoomed = Some(Arc::new(Zoomed {
            factor,
            plain: Arc::new(plain),
        }));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_in_texts() {
        assert_eq!(px_times("content-box 3px", 2.0), "content-box 6px");
        assert_eq!(px_times("calc(50% - 1.5px)", 2.0), "calc(50% - 3px)");
        assert_eq!(px_times("4", 2.0), "4");
    }

    #[test]
    fn percentages_stay_and_lengths_grow() {
        let plain = ComputedStyle {
            width: LengthPercentageAuto::Calc(CalcLength::linear(10.0, 0.5)),
            line_height: LineHeight::Number(1.5),
            outline_width: 0.0,
            ..ComputedStyle::default()
        };
        let s = plain.clone().zoomed_by(3.0);
        assert_eq!(s.width.resolve(100.0), Some(80.0));
        assert_eq!((s.font_size, s.line_height_px()), (48.0, 72.0));
        assert_eq!((s.zoom(), s.plain()), (3.0, &plain));
        assert_eq!(plain.clone().zoomed_by(1.0), plain);
    }
}
