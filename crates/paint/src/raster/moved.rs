//! Layers that a `filter` changes and in which nothing but one picture moves
//! (a pattern gliding along behind a title): the filtered pixels are kept
//! with some of what is around them, and a new frame draws them where they
//! are now, as a compositor would.

use super::*;

/// The picture has been in so many places before its pixels are kept.
const TRIES: u32 = 3;
/// So many device pixels around what shows are kept along the way it moves.
const AHEAD: f32 = 256.0;
/// All of them together.
const MAX_BYTES: usize = 24 << 20;
/// Pixels are drawn where they were made if they moved less than this.
const NEAR: f32 = 1.0 / 64.0;

/// One picture in a filtered layer, and what is kept of it.
pub(super) struct Moved {
    look: Look,
    /// Where the tile was last, and in how many places it has been.
    last: (f32, f32),
    places: u32,
    /// Whether it moved across, and down.
    ways: (bool, bool),
    kept: Option<Pixels>,
    /// Frames since it was drawn.
    age: u32,
}

/// All but where it is.
struct Look {
    image: ImageRef,
    ops: Arc<[FilterOp]>,
    /// The size of the tile, the area from the corner of the tile on, the
    /// layer from there on, the opacity and the scale: in device pixels.
    numbers: [f32; 12],
    repeats: (bool, bool),
}

struct Pixels {
    /// Where the tile was.
    tile: (f32, f32),
    area: IRect,
    data: Vec<u8>,
}

impl Look {
    fn is(&self, other: &Look) -> bool {
        let near = |(a, b): (&f32, &f32)| (a - b).abs() < 0.02;
        Arc::ptr_eq(&self.image, &other.image)
            && self.repeats == other.repeats
            && self.numbers.iter().zip(&other.numbers).all(near)
            && self.ops == other.ops
    }
}

/// A frame starts.
pub(super) fn start(all: &mut Vec<Moved>, moving: bool) {
    for m in all.iter_mut() {
        m.age += 1;
    }
    all.retain(|m| moving && m.age <= 2);
}

/// How far the filter `ops` carries a color, in px; `None`: it is not one that
/// makes of moved pixels the same ones moved, or it is hardly any work.
fn reach(ops: &[FilterOp]) -> Option<f32> {
    let mut reach = 0.0;
    let mut work = false;
    for op in ops {
        match *op {
            FilterOp::Blend(_) | FilterOp::Map(_) | FilterOp::Svg(_) => return None,
            FilterOp::Opacity(_) => {}
            FilterOp::Blur(sigma) => {
                reach += 3.0 * sigma;
                work = true;
            }
            FilterOp::DropShadow { x, y, blur, .. } => {
                reach += x.abs().max(y.abs()) + 1.5 * blur;
                work = true;
            }
            _ => work = true,
        }
    }
    work.then_some(reach)
}

impl Ctx<'_> {
    /// Draw the layer that `items` begins with from what is kept of it, if it
    /// is one of those. (The layer is not open yet.)
    pub(super) fn moved_layer(&mut self, items: &[DisplayItem]) -> bool {
        let [
            DisplayItem::PushFilter { ops, bounds },
            picture @ DisplayItem::TiledImage {
                image,
                tiling,
                opacity,
            },
            DisplayItem::PopClip,
            ..,
        ] = items
        else {
            return false;
        };
        if !self.vectors.moving || image.animation.is_some() || image.vector.is_some() {
            return false;
        }
        let Some(reach) = reach(ops) else {
            return false;
        };
        let clip = self.clip();
        let layer = self.map(bounds);
        let region = clip.rect.intersect(layer.bounds());
        if region.is_empty() {
            return true;
        }
        let (tile, area) = (self.map(&tiling.tile), self.map(&tiling.area));
        let at = (tile.x0, tile.y0);
        let look = Look {
            image: Arc::clone(image),
            ops: Arc::clone(ops),
            numbers: [
                tile.width(),
                tile.height(),
                area.x0 - at.0,
                area.y0 - at.1,
                area.x1 - at.0,
                area.y1 - at.1,
                layer.x0 - at.0,
                layer.y0 - at.1,
                layer.x1 - at.0,
                layer.y1 - at.1,
                *opacity,
                self.scale,
            ],
            repeats: (tiling.repeat_x, tiling.repeat_y),
        };
        let all = &mut self.vectors.moved;
        let Some(n) = all.iter().position(|m| m.look.is(&look)) else {
            all.push(Moved {
                look,
                last: at,
                places: 1,
                ways: (false, false),
                kept: None,
                age: 0,
            });
            return false;
        };
        let known = &mut all[n];
        known.age = 0;
        if known.last != at {
            known.places += 1;
            known.ways.0 |= known.last.0 != at.0;
            known.ways.1 |= known.last.1 != at.1;
            known.last = at;
        }
        // What shows, once shifted back, and what its colors come from: all
        // but what lies outside the layer.
        let margin = (reach * self.scale).ceil() + 1.0;
        let covers = |p: &Pixels| {
            let (dx, dy) = (at.0 - p.tile.0, at.1 - p.tile.1);
            let side = |shown: i32, edge: f32, kept: i32, out: f32| {
                let need = (shown as f32 + out * margin) * out;
                need.min(edge * out) <= kept as f32 * out + 1.0
            };
            side(region.x0, layer.x0, p.area.x0 + dx.floor() as i32, -1.0)
                && side(region.y0, layer.y0, p.area.y0 + dy.floor() as i32, -1.0)
                && side(region.x1, layer.x1, p.area.x1 + dx.ceil() as i32, 1.0)
                && side(region.y1, layer.y1, p.area.y1 + dy.ceil() as i32, 1.0)
        };
        if !known.kept.as_ref().is_some_and(covers) {
            if known.places < TRIES {
                return false;
            }
            // (Another part of the window in the same frame.)
            let region = match known.kept.take() {
                Some(p) if p.tile == at => p.area.union(region),
                _ => region,
            };
            let ahead = |moves: bool| margin + if moves { AHEAD } else { 0.0 };
            let (x, y) = (ahead(known.ways.0), ahead(known.ways.1));
            let grown = FRect {
                x0: (region.x0 as f32 - x).max(layer.x0),
                y0: (region.y0 as f32 - y).max(layer.y0),
                x1: (region.x1 as f32 + x).min(layer.x1),
                y1: (region.y1 as f32 + y).min(layer.y1),
            }
            .bounds();
            let held = all.iter().filter_map(|m| m.kept.as_ref());
            let held: usize = held.map(|p| p.data.len()).sum();
            if held + grown.pixels() * 4 > MAX_BYTES {
                return false;
            }
            let Some(data) = self.filtered(picture, ops, grown) else {
                return false;
            };
            self.vectors.moved[n].kept = Some(Pixels {
                tile: at,
                area: grown,
                data,
            });
        }
        let Some(kept) = self.vectors.moved[n].kept.take() else {
            return false;
        };
        let shift = |now: f32, then: f32| {
            let by = now - then;
            let whole = by.round();
            if (by - whole).abs() < NEAR { whole } else { by }
        };
        let (dx, dy) = (shift(at.0, kept.tile.0), shift(at.1, kept.tile.1));
        let placed = crate::scale::Placed {
            x0: kept.area.x0 as f32 + dx,
            y0: kept.area.y0 as f32 + dy,
            sx: 1.0,
            sy: 1.0,
            nearest: dx.fract() == 0.0 && dy.fract() == 0.0,
            repeat: false,
        };
        let size = (
            (kept.area.x1 - kept.area.x0) as usize,
            (kept.area.y1 - kept.area.y0) as usize,
        );
        let straight = self.uncut_rows(clip, region).intersect(region);
        self.upright(clip, region, straight, &kept.data, size, placed, 1.0);
        self.vectors.moved[n].kept = Some(kept);
        true
    }

    /// The pixels of the window's `area` as `picture` alone, changed by
    /// `ops`, paints them.
    fn filtered(
        &mut self,
        picture: &DisplayItem,
        ops: &[FilterOp],
        area: IRect,
    ) -> Option<Vec<u8>> {
        let (w, h) = ((area.x1 - area.x0) as u32, (area.y1 - area.y0) as u32);
        let mut data = vec![0u8; area.pixels() * 4];
        let full = IRect {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
        };
        let origin = (self.ox - area.x0 as f32, self.oy - area.y0 as f32);
        let mut scratch = Scratch::default();
        let pixmap = PixmapMut::from_bytes(&mut data, w, h)?;
        let mut inner = scratch.context(pixmap, full, full, self.scale, origin, origin, self.text);
        inner.draw_items(std::slice::from_ref(picture));
        drop(inner);
        let at = self.page_at(area.x0, area.y0);
        apply_filters(&mut data, w as usize, h as usize, ops, self.scale, at);
        Some(data)
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::display::Moving;

    use super::*;

    /// Drawn from what is kept a gliding pattern looks as drawn anew, and
    /// its pixels are made once for many frames.
    #[test]
    fn a_gliding_picture_is_filtered_once() {
        let (w, h) = (200u32, 120u32);
        // (Smooth, so that where between two pixels it lies hardly shows.)
        let wave = |v: u32, n: u32| {
            let turn = v as f32 / n as f32 * std::f32::consts::TAU;
            (128.0 + 100.0 * turn.sin()) as u8
        };
        let pixels: Vec<u8> = (0..80 * 60)
            .flat_map(|i| [wave(i % 80, 80), wave(i / 80, 60), 90, 255])
            .collect();
        let image: ImageRef = lumen_common::image::DecodedImage::raster(80, 60, pixels).into();
        let layer = |x: f32| {
            let area = Rect::new(x, 20.0, 2000.0, 80.0);
            vec![
                DisplayItem::PushClip {
                    rect: Rect::new(10.0, 10.0, 180.0, 100.0),
                    radii: CornerRadii::ZERO,
                },
                DisplayItem::PushFilter {
                    ops: [FilterOp::Grayscale(1.0), FilterOp::Blur(2.0)].into(),
                    bounds: area,
                },
                DisplayItem::TiledImage {
                    image: image.clone(),
                    tiling: ImageTiling {
                        area,
                        tile: Rect::new(x, 20.0, 80.0, 60.0),
                        repeat_x: true,
                        repeat_y: true,
                    },
                    opacity: 1.0,
                },
                DisplayItem::PopClip,
                DisplayItem::PopClip,
            ]
        };
        let page = RasterParams {
            dest: Rect::new(0.0, 0.0, w as f32, h as f32),
            scroll: Point::ZERO,
            scale: 1.0,
            fixed_offset: Point::ZERO,
        };
        let text = lumen_common::fakes::FixedWidthText;
        let mut scratch = Scratch::default();
        let mut made = Vec::new();
        for frame in 0..60 {
            let mut list =
                DisplayList::new(lumen_common::geom::Size::new(200.0, 120.0), Color::WHITE);
            list.items = layer(-300.0 - frame as f32 * 1.25);
            let mut draw = |moving: bool| {
                let mut window = vec![0u32; (w * h) as usize];
                let mut target = FrameBufferMut {
                    width: w,
                    height: h,
                    pixels: &mut window,
                };
                if moving {
                    let now = Moving {
                        page: 1,
                        items: &[1, 2],
                        now: &[1, 2],
                        areas: &[],
                    };
                    let all = [page.dest];
                    kept::rasterize_moving(
                        &mut scratch,
                        &list,
                        &text,
                        &mut target,
                        &page,
                        &all,
                        &now,
                    );
                } else {
                    rasterize(&mut Scratch::default(), &list, &text, &mut target, &page);
                }
                window
            };
            let (moved, plain) = (draw(true), draw(false));
            for (i, (a, b)) in moved.iter().zip(&plain).enumerate() {
                let far = |shift: u32| (a >> shift & 255).abs_diff(b >> shift & 255);
                let far = far(0).max(far(8)).max(far(16));
                let (x, y) = (i as u32 % w, i as u32 / w);
                // (Drawn anew the filter knows nothing beyond the clip.)
                let edge = (4..16).contains(&x) || (184..196).contains(&x);
                assert!(edge || far <= 9, "frame {frame}: {far} at {x},{y}");
            }
            let kept = scratch.vectors.moved.first().and_then(|m| m.kept.as_ref());
            made.extend(kept.map(|p| p.tile.0));
        }
        assert!(made.len() > 50, "{made:?}");
        made.dedup();
        assert_eq!(made.len(), 1);
        scratch.rest();
        assert!(scratch.vectors.moved.is_empty());
    }
}
