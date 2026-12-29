//! Gradients straight down or straight across, as most are: every row, or
//! every column, has one color, so one column or row of the gradient is
//! computed and the rest is copied.

use tiny_skia::{Paint, Pixmap, PixmapMut, Rect, Shader, Transform};

use crate::scale::Area;

/// The colors of a gradient change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Along {
    /// From one row to the next.
    Down,
    /// From one column to the next.
    Across,
}

impl Along {
    /// Of a linear gradient from `(x0, y0)` to `(x1, y1)`, if it is one.
    pub fn of(from: (f32, f32), to: (f32, f32)) -> Option<Along> {
        let (dx, dy) = ((to.0 - from.0).abs(), (to.1 - from.1).abs());
        // (What `sin(180°)` leaves.)
        let nothing = |a: f32, b: f32| a <= b * 1e-6;
        if nothing(dx, dy) {
            Some(Along::Down)
        } else if nothing(dy, dx) {
            Some(Along::Across)
        } else {
            None
        }
    }
}

/// Paint `area` of `to` with `shader`, whose colors only change `along`. The
/// other coordinate is `at`, whatever part of a gradient is painted.
pub(crate) fn fill(to: &mut PixmapMut<'_>, area: &Area, shader: Shader<'_>, along: Along, at: i32) {
    let (w, h) = (area.x.len(), area.y.len());
    if w == 0 || h == 0 {
        return;
    }
    let (x, y, size) = match along {
        Along::Down => (at as f32, area.y.start as f32, (1, h as u32)),
        Along::Across => (area.x.start as f32, at as f32, (w as u32, 1)),
    };
    let (Some(mut line), Some(all)) = (
        Pixmap::new(size.0, size.1),
        Rect::from_xywh(0.0, 0.0, size.0 as f32, size.1 as f32),
    ) else {
        return;
    };
    let mut paint = Paint {
        shader,
        anti_alias: false,
        ..Paint::default()
    };
    paint.shader.transform(Transform::from_translate(-x, -y));
    line.fill_rect(all, &paint, Transform::identity(), None);
    let (line, _) = line.data().as_chunks::<4>();
    let (data, _) = to.data_mut().as_chunks_mut::<4>();
    for (i, y) in area.y.clone().enumerate() {
        let row = &mut data[(y - area.top) * area.width..][area.x.clone()];
        match along {
            Along::Down if line[i][3] == 255 => row.fill(line[i]),
            Along::Down => {
                let color = line[i];
                if color != [0; 4] {
                    row.iter_mut().for_each(|to| *to = over(*to, color));
                }
            }
            Along::Across => {
                for (to, color) in row.iter_mut().zip(line) {
                    *to = over(*to, *color);
                }
            }
        }
    }
}

/// `color` over `to`, rounded as tiny-skia does: a gradient that is painted
/// in parts looks the same everywhere.
#[inline(always)]
fn over(to: [u8; 4], color: [u8; 4]) -> [u8; 4] {
    let rest = 255 - u16::from(color[3]);
    std::array::from_fn(|k| color[k].saturating_add(((u16::from(to[k]) * rest + 255) >> 8) as u8))
}

#[cfg(test)]
mod tests {
    use tiny_skia::{Color, GradientStop, LinearGradient, Point, SpreadMode};

    use super::*;

    #[test]
    fn bands_are_what_the_shader_paints() {
        let color = |r, g, b, a| Color::from_rgba8(r, g, b, a);
        let stops = |a: u8| {
            vec![
                GradientStop::new(0.0, color(255, 0, 40, a)),
                GradientStop::new(0.4, color(0, 200, 0, 90)),
                GradientStop::new(1.0, color(9, 30, 255, 255)),
            ]
        };
        for (from, to, along) in [
            ((0.0, 3.0), (0.0, 47.0), Along::Down),
            ((5.0, 60.0), (5.0, 11.0), Along::Down),
            ((-4.0, 0.0), (61.5, 0.0), Along::Across),
        ] {
            assert_eq!(Along::of(from, to), Some(along));
            for (alpha, spread) in [(255, SpreadMode::Pad), (0, SpreadMode::Repeat)] {
                let shader = LinearGradient::new(
                    Point::from_xy(from.0, from.1),
                    Point::from_xy(to.0, to.1),
                    stops(alpha),
                    spread,
                    Transform::identity(),
                )
                .unwrap();
                let mut whole = Pixmap::new(70, 60).unwrap();
                whole.fill(color(120, 90, 60, 255));
                let mut banded = whole.clone();
                let paint = Paint {
                    shader: shader.clone(),
                    anti_alias: false,
                    ..Paint::default()
                };
                let rect = Rect::from_xywh(7.0, 5.0, 51.0, 44.0).unwrap();
                whole.fill_rect(rect, &paint, Transform::identity(), None);
                let area = Area {
                    x: 7..58,
                    y: 5..49,
                    width: 70,
                    top: 0,
                };
                fill(&mut banded.as_mut(), &area, shader, along, 7);
                let off = whole.data().iter().zip(banded.data());
                let off = off.map(|(a, b)| a.abs_diff(*b)).max();
                assert!(off <= Some(1), "{along:?} {alpha}: {off:?}");
            }
        }
        assert_eq!(Along::of((0.0, 0.0), (5.0, 9.0)), None);
    }
}
