//! Lumen patch: the color of a gradient, which took up to six stages that
//! hand each other numbers in halves. Here compilers see all of it; the
//! colors are the same.

use super::lowp::{Pipeline, STAGE_WIDTH};
use super::{Context, Stage};

const N: usize = STAGE_WIDTH;
/// Gradients with more parts keep their stages.
const MOST: usize = 8;

/// A gradient without repetitions.
#[derive(Clone, Copy, Default, Debug)]
pub struct WholeGradient {
    /// Where a pixel lies along it: `x`, `y` and 1 times these...
    across: [f32; 3],
    down: [f32; 3],
    /// ...the first, or how far both are from 0.
    radial: bool,
    clamped: bool,
    premultiply: bool,
    /// Its parts: where each begins, and what the red, green, blue and alpha
    /// there are, as a factor and what is added.
    len: usize,
    from: [f32; MOST],
    lines: [[[f32; 2]; 4]; MOST],
}

impl WholeGradient {
    /// What the first of `stages` say, and how many they are.
    pub fn new(stages: &[Stage], ctx: &Context) -> Option<(WholeGradient, usize)> {
        let mut rest = stages;
        let mut next = |stage: fn(&Stage) -> bool| match rest {
            [first, others @ ..] if stage(first) => {
                rest = others;
                true
            }
            _ => false,
        };
        if !next(|s| matches!(s, Stage::SeedShader)) {
            return None;
        }
        // (Without the stage it changes nothing.)
        next(|s| matches!(s, Stage::Transform));
        let ts = ctx.transform;
        let mut whole = WholeGradient {
            across: [ts.sx, ts.kx, ts.tx],
            down: [ts.ky, ts.sy, ts.ty],
            radial: next(|s| matches!(s, Stage::XYToRadius)),
            clamped: next(|s| matches!(s, Stage::PadX1)),
            ..WholeGradient::default()
        };
        if next(|s| matches!(s, Stage::EvenlySpaced2StopGradient)) {
            let of = &ctx.evenly_spaced_2_stop_gradient;
            whole.len = 1;
            whole.lines[0] = line(&of.factor, &of.bias);
        } else if next(|s| matches!(s, Stage::Gradient)) && ctx.gradient.len <= MOST {
            let of = &ctx.gradient;
            whole.len = of.len;
            for i in 0..of.len {
                whole.from[i] = of.t_values[i].get();
                whole.lines[i] = line(&of.factors[i], &of.biases[i]);
            }
        } else {
            return None;
        }
        whole.premultiply = next(|s| matches!(s, Stage::Premultiply));
        let used = stages.len() - rest.len();
        Some((whole, used))
    }
}

fn line(factor: &super::GradientColor, bias: &super::GradientColor) -> [[f32; 2]; 4] {
    [
        [factor.r, bias.r],
        [factor.g, bias.g],
        [factor.b, bias.b],
        [factor.a, bias.a],
    ]
}

/// Instead of the stages.
pub fn stage(p: &mut Pipeline) {
    let at = (p.dx as f32, p.dy as f32 + 0.5);
    let out = [&mut p.r.0, &mut p.g.0, &mut p.b.0, &mut p.a.0];
    colors(&p.ctx.whole_gradient, at, out);
    p.next_stage();
}

lumen_wide::wide! {
    /// The colors of the pixels from `at` on.
    fn colors = colors_plain(
        g: &WholeGradient,
        at: (f32, f32),
        out: [&mut [u16; N]; 4],
    ) {
        let mut t = [0f32; N];
        for i in 0..N {
            t[i] = at.0 + (i as f32 + 0.5);
        }
        let [xx, xy, x1] = g.across;
        if g.radial {
            let [yx, yy, y1] = g.down;
            for i in 0..N {
                let x = t[i] * xx + (at.1 * xy + x1);
                let y = t[i] * yx + (at.1 * yy + y1);
                t[i] = (x * x + y * y).sqrt();
            }
        } else {
            for i in 0..N {
                t[i] = t[i] * xx + (at.1 * xy + x1);
            }
        }
        if g.clamped {
            for i in 0..N {
                t[i] = t[i].max(0.0).min(1.0);
            }
        }
        let mut lines = [[[0f32; N]; 2]; 4];
        for (lines, first) in lines.iter_mut().zip(&g.lines[0]) {
            *lines = [[first[0]; N], [first[1]; N]];
        }
        for part in 1..g.len {
            let from = g.from[part];
            let mut here = [0u32; N];
            for i in 0..N {
                here[i] = if t[i] >= from { !0 } else { 0 };
            }
            for (lines, next) in lines.iter_mut().zip(&g.lines[part]) {
                for (line, next) in lines.iter_mut().zip(next) {
                    let next = next.to_bits();
                    for i in 0..N {
                        let v = (line[i].to_bits() & !here[i]) | (next & here[i]);
                        line[i] = f32::from_bits(v);
                    }
                }
            }
        }
        let mut colors = [[0u16; N]; 4];
        for (color, [factor, bias]) in colors.iter_mut().zip(&lines) {
            let mut whole = [0i32; N];
            for i in 0..N {
                let v = (t[i] * factor[i] + bias[i]).max(0.0).min(1.0) * 255.0 + 0.5;
                // SAFETY: a number from 0.5 to 255.5. (`max` and `min` leave
                // no NaN.)
                whole[i] = unsafe { v.to_int_unchecked::<i32>() };
            }
            for i in 0..N {
                color[i] = whole[i] as u16;
            }
        }
        let [red, green, blue, alpha] = colors;
        if g.premultiply {
            for i in 0..N {
                colors[0][i] = (red[i] * alpha[i] + 255) >> 8;
                colors[1][i] = (green[i] * alpha[i] + 255) >> 8;
                colors[2][i] = (blue[i] * alpha[i] + 255) >> 8;
            }
        }
        for (out, color) in out.into_iter().zip(colors) {
            *out = color;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::pipeline::lowp;
    use crate::*;
    use alloc::vec;

    /// The colors are those of the stages.
    #[test]
    fn gradients_look_as_through_their_stages() {
        let c = Color::from_rgba8;
        let many = vec![
            GradientStop::new(0.1, c(200, 30, 0, 255)),
            GradientStop::new(0.3, c(0, 250, 90, 120)),
            GradientStop::new(0.3, c(9, 9, 250, 255)),
            GradientStop::new(0.8, c(250, 250, 250, 0)),
        ];
        let two = vec![
            GradientStop::new(0.0, c(1, 255, 77, 255)),
            GradientStop::new(1.0, c(255, 0, 3, 255)),
        ];
        let (a, b) = (Point::from_xy(7.0, 3.0), Point::from_xy(70.0, 41.0));
        let turned = Transform::from_row(0.9, 0.3, -0.2, 1.1, 4.0, 2.0);
        for stops in [many, two] {
            for ts in [Transform::identity(), turned] {
                let linear = LinearGradient::new(a, b, stops.clone(), SpreadMode::Pad, ts);
                let radial =
                    RadialGradient::new(b, 0.0, b, 44.0, stops.clone(), SpreadMode::Pad, ts);
                for shader in [linear, radial] {
                    let paint = Paint {
                        shader: shader.unwrap(),
                        anti_alias: false,
                        ..Paint::default()
                    };
                    let draw = || {
                        let mut to = Pixmap::new(83, 37).unwrap();
                        to.fill(c(20, 90, 200, 255));
                        let rect = Rect::from_xywh(0.0, 0.0, 83.0, 37.0).unwrap();
                        to.fill_rect(rect, &paint, Transform::identity(), None);
                        to
                    };
                    let whole = draw();
                    lowp::SINGLE_STAGES.with(|s| s.set(true));
                    let stages = draw();
                    lowp::SINGLE_STAGES.with(|s| s.set(false));
                    let pairs = whole.data().iter().zip(stages.data());
                    let off = pairs.map(|(a, b)| a.abs_diff(*b)).max();
                    assert!(off <= Some(1), "{off:?}");
                }
            }
        }
    }
}
