// Copyright 2016 Google Inc.
// Copyright 2020 Yevhenii Reizner
//
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::{BlendMode, Color, ColorSpace, LengthU32, Paint, PixmapRef, PremultipliedColorU8, Shader};
use crate::{ALPHA_U8_OPAQUE, ALPHA_U8_TRANSPARENT};

use crate::alpha_runs::AlphaRun;
use crate::blitter::{Blitter, Mask};
use crate::color::AlphaU8;
use crate::geom::ScreenIntRect;
use crate::mask::SubMaskRef;
use crate::math::LENGTH_U32_ONE;
use crate::pipeline::{self, RasterPipeline, RasterPipelineBuilder};
use crate::pixmap::SubPixmapMut;

pub struct RasterPipelineBlitter<'a, 'b: 'a> {
    mask: Option<SubMaskRef<'a>>,
    pixmap_src: PixmapRef<'a>,
    pixmap: &'a mut SubPixmapMut<'b>,
    memset2d_color: Option<PremultipliedColorU8>,
    blit_anti_h_rp: RasterPipeline,
    blit_rect_rp: RasterPipeline,
    blit_mask_rp: RasterPipeline,
    is_mask: bool,
    /// Lumen patch: the pixels of `pixmap_src` from here on go over those of
    /// `pixmap` with this opacity, one over one.
    direct: Option<((i32, i32), f32)>,
}

impl<'a, 'b: 'a> RasterPipelineBlitter<'a, 'b> {
    pub fn new(
        paint: &Paint<'a>,
        mask: Option<SubMaskRef<'a>>,
        pixmap: &'a mut SubPixmapMut<'b>,
    ) -> Option<Self> {
        // Make sure that `mask` has the same size as `pixmap`.
        if let Some(mask) = mask {
            if mask.size.width() != pixmap.size.width()
                || mask.size.height() != pixmap.size.height()
            {
                log::warn!("Pixmap and Mask are expected to have the same size");
                return None;
            }
        }

        // Fast-reject.
        // This is basically SkInterpretXfermode().
        match paint.blend_mode {
            // `Destination` keep the pixmap unchanged. Nothing to do here.
            BlendMode::Destination => return None,
            BlendMode::DestinationIn if paint.shader.is_opaque() && paint.is_solid_color() => {
                return None
            }
            _ => {}
        }

        // We can strength-reduce SourceOver into Source when opaque.
        let mut blend_mode = paint.blend_mode;
        if paint.shader.is_opaque() && blend_mode == BlendMode::SourceOver && mask.is_none() {
            blend_mode = BlendMode::Source;
        }

        // When we're drawing a constant color in Source mode, we can sometimes just memset.
        let mut memset2d_color = None;
        if paint.is_solid_color() && blend_mode == BlendMode::Source && mask.is_none() {
            // Unlike Skia, our shader cannot be constant.
            // Therefore there is no need to run a raster pipeline to get shader's color.
            if let Shader::SolidColor(ref color) = paint.shader {
                memset2d_color = Some(color.premultiply().to_color_u8());
            }
        };

        // Clear is just a transparent color memset.
        if blend_mode == BlendMode::Clear && !paint.anti_alias && mask.is_none() {
            blend_mode = BlendMode::Source;
            memset2d_color = Some(PremultipliedColorU8::TRANSPARENT);
        }

        let blit_anti_h_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.set_force_hq_pipeline(paint.force_hq_pipeline);
            if !paint.shader.push_stages(paint.colorspace, &mut p) {
                return None;
            }

            if mask.is_some() {
                p.push(pipeline::Stage::MaskU8);
            }

            if blend_mode.should_pre_scale_coverage() {
                p.push(pipeline::Stage::Scale1Float);
                p.push(pipeline::Stage::LoadDestination);
                if let Some(stage) = paint.colorspace.expand_dest_stage() {
                    p.push(stage);
                }
                if let Some(blend_stage) = blend_mode.to_stage() {
                    p.push(blend_stage);
                }
            } else {
                p.push(pipeline::Stage::LoadDestination);
                if let Some(stage) = paint.colorspace.expand_dest_stage() {
                    p.push(stage);
                }
                if let Some(blend_stage) = blend_mode.to_stage() {
                    p.push(blend_stage);
                }

                p.push(pipeline::Stage::Lerp1Float);
            }

            if let Some(stage) = paint.colorspace.compress_stage() {
                p.push(stage);
            }
            p.push(pipeline::Stage::Store);

            p.compile()
        };

        let blit_rect_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.set_force_hq_pipeline(paint.force_hq_pipeline);
            if !paint.shader.push_stages(paint.colorspace, &mut p) {
                return None;
            }

            if mask.is_some() {
                p.push(pipeline::Stage::MaskU8);
            }

            if blend_mode == BlendMode::SourceOver && mask.is_none() {
                if let Some(stage) = paint.colorspace.compress_stage() {
                    p.push(stage);
                }
                // TODO: ignore when dither_rate is non-zero
                p.push(pipeline::Stage::SourceOverRgba);
            } else {
                if blend_mode != BlendMode::Source {
                    p.push(pipeline::Stage::LoadDestination);
                    if let Some(blend_stage) = blend_mode.to_stage() {
                        if let Some(stage) = paint.colorspace.expand_dest_stage() {
                            p.push(stage);
                        }
                        p.push(blend_stage);
                    }
                }

                if let Some(stage) = paint.colorspace.compress_stage() {
                    p.push(stage);
                }
                p.push(pipeline::Stage::Store);
            }

            p.compile()
        };

        let blit_mask_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.set_force_hq_pipeline(paint.force_hq_pipeline);
            if !paint.shader.push_stages(paint.colorspace, &mut p) {
                return None;
            }

            if mask.is_some() {
                p.push(pipeline::Stage::MaskU8);
            }

            if blend_mode.should_pre_scale_coverage() {
                p.push(pipeline::Stage::ScaleU8);
                p.push(pipeline::Stage::LoadDestination);
                if let Some(stage) = paint.colorspace.expand_dest_stage() {
                    p.push(stage);
                }
                if let Some(blend_stage) = blend_mode.to_stage() {
                    p.push(blend_stage);
                }
            } else {
                p.push(pipeline::Stage::LoadDestination);
                if let Some(stage) = paint.colorspace.expand_dest_stage() {
                    p.push(stage);
                }
                if let Some(blend_stage) = blend_mode.to_stage() {
                    p.push(blend_stage);
                }

                p.push(pipeline::Stage::LerpU8);
            }

            if let Some(stage) = paint.colorspace.compress_stage() {
                p.push(stage);
            }
            p.push(pipeline::Stage::Store);

            p.compile()
        };

        let pixmap_src = match paint.shader {
            Shader::Pattern(ref patt) => patt.pixmap,
            // Just a dummy one.
            _ => PixmapRef::from_bytes(&[0, 0, 0, 0], 1, 1).unwrap(),
        };

        let direct = match paint.shader {
            Shader::Pattern(ref patt)
                if blend_mode == BlendMode::SourceOver
                    && mask.is_none()
                    && paint.colorspace == ColorSpace::Linear
                    && !paint.force_hq_pipeline =>
            {
                patt.shift().map(|at| (at, patt.opacity.get()))
            }
            _ => None,
        };

        Some(RasterPipelineBlitter {
            mask,
            pixmap_src,
            pixmap,
            memset2d_color,
            blit_anti_h_rp,
            blit_rect_rp,
            blit_mask_rp,
            is_mask: false,
            direct,
        })
    }

    pub fn new_mask(pixmap: &'a mut SubPixmapMut<'b>) -> Option<Self> {
        let color = Color::WHITE.premultiply();

        let memset2d_color = Some(color.to_color_u8());

        let blit_anti_h_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.push_uniform_color(color);
            p.push(pipeline::Stage::LoadDestinationU8);
            p.push(pipeline::Stage::Lerp1Float);
            p.push(pipeline::Stage::StoreU8);
            p.compile()
        };

        let blit_rect_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.push_uniform_color(color);
            p.push(pipeline::Stage::StoreU8);
            p.compile()
        };

        let blit_mask_rp = {
            let mut p = RasterPipelineBuilder::new();
            p.push_uniform_color(color);
            p.push(pipeline::Stage::LoadDestinationU8);
            p.push(pipeline::Stage::LerpU8);
            p.push(pipeline::Stage::StoreU8);
            p.compile()
        };

        Some(RasterPipelineBlitter {
            mask: None,
            pixmap_src: PixmapRef::from_bytes(&[0, 0, 0, 0], 1, 1).unwrap(),
            pixmap,
            memset2d_color,
            blit_anti_h_rp,
            blit_rect_rp,
            blit_mask_rp,
            is_mask: true,
            direct: None,
        })
    }
}

/// Lumen patch: layers put over others without being moved by parts of pixels
/// took most of the time of vector images, each pixel in floats.
impl RasterPipelineBlitter<'_, '_> {
    /// Draw `rect` row by row, if it lies within the source.
    fn draw_direct(&mut self, rect: &ScreenIntRect) -> bool {
        let Some(((dx, dy), opacity)) = self.direct else {
            return false;
        };
        let place = |at: u32, by: i32, len: u32, all: u32| {
            let from = i64::from(at) - i64::from(by);
            (from >= 0 && from + i64::from(len) <= i64::from(all)).then_some(from as usize)
        };
        let size = self.pixmap_src.size();
        let (Some(x), Some(y)) = (
            place(rect.x(), dx, rect.width(), size.width()),
            place(rect.y(), dy, rect.height(), size.height()),
        ) else {
            return false;
        };
        let (width, stride) = (rect.width() as usize, size.width() as usize);
        for row in 0..rect.height() as usize {
            let to = self.pixmap.offset(rect.x() as usize, rect.y() as usize + row) * 4;
            let from = ((y + row) * stride + x) * 4;
            let from = &self.pixmap_src.data()[from..from + width * 4];
            over(&mut self.pixmap.data[to..to + width * 4], from, opacity);
        }
        true
    }
}

/// The premultiplied pixels `from`, times `opacity`, over `to`. (Eight at a
/// time, which compilers make vectors of.)
fn over(to: &mut [u8], from: &[u8], opacity: f32) {
    let (to, to_few) = to.as_chunks_mut::<32>();
    let (from, from_few) = from.as_chunks::<32>();
    for (to, from) in to.iter_mut().zip(from) {
        // (Most of a layer is nothing.)
        if *from == [0; 32] {
            continue;
        }
        if opacity == 1.0 {
            over_some(to, from);
        } else {
            over_faded(to, from, opacity);
        }
    }
    let few = to_few.as_chunks_mut::<4>().0.iter_mut();
    for (to, from) in few.zip(from_few.as_chunks::<4>().0) {
        if opacity == 1.0 {
            over_some(to, from);
        } else {
            over_faded(to, from, opacity);
        }
    }
}

#[inline(always)]
fn over_some<const N: usize>(to: &mut [u8; N], from: &[u8; N]) {
    let mut rest = [0u16; N];
    for (i, rest) in rest.iter_mut().enumerate() {
        *rest = 255 - u16::from(from[i | 3]);
    }
    for i in 0..N {
        let v = u16::from(to[i]) * rest[i] + 128;
        to[i] = from[i].saturating_add(((v + (v >> 8)) >> 8) as u8);
    }
}

#[inline(always)]
fn over_faded<const N: usize>(to: &mut [u8; N], from: &[u8; N], opacity: f32) {
    let mut faded = [0f32; N];
    for i in 0..N {
        faded[i] = f32::from(from[i]) * opacity;
    }
    let mut rest = [0f32; N];
    for (i, rest) in rest.iter_mut().enumerate() {
        *rest = 1.0 - faded[i | 3] * (1.0 / 255.0);
    }
    for i in 0..N {
        // Rounded: the lowest bits of a number with room for no others.
        let v = (faded[i] + f32::from(to[i]) * rest[i]).min(255.0) + 8_388_608.0;
        to[i] = v.to_bits() as u8;
    }
}

impl Blitter for RasterPipelineBlitter<'_, '_> {
    fn blit_h(&mut self, x: u32, y: u32, width: LengthU32) {
        let r = ScreenIntRect::from_xywh_safe(x, y, width, LENGTH_U32_ONE);
        self.blit_rect(&r);
    }

    fn blit_anti_h(&mut self, mut x: u32, y: u32, aa: &mut [AlphaU8], runs: &mut [AlphaRun]) {
        let mask_ctx = self.mask.map(|c| c.mask_ctx()).unwrap_or_default();

        let mut aa_offset = 0;
        let mut run_offset = 0;
        let mut run_opt = runs[0];
        while let Some(run) = run_opt {
            let width = LengthU32::from(run);

            match aa[aa_offset] {
                ALPHA_U8_TRANSPARENT => {}
                ALPHA_U8_OPAQUE => {
                    self.blit_h(x, y, width);
                }
                alpha => {
                    self.blit_anti_h_rp.ctx.current_coverage = alpha as f32 * (1.0 / 255.0);

                    let rect = ScreenIntRect::from_xywh_safe(x, y, width, LENGTH_U32_ONE);
                    self.blit_anti_h_rp.run(
                        &rect,
                        pipeline::AAMaskCtx::default(),
                        mask_ctx,
                        self.pixmap_src,
                        self.pixmap,
                    );
                }
            }

            x += width.get();
            run_offset += usize::from(run.get());
            aa_offset += usize::from(run.get());
            run_opt = runs[run_offset];
        }
    }

    fn blit_v(&mut self, x: u32, y: u32, height: LengthU32, alpha: AlphaU8) {
        let bounds = ScreenIntRect::from_xywh_safe(x, y, LENGTH_U32_ONE, height);

        let mask = Mask {
            image: [alpha, alpha],
            bounds,
            row_bytes: 0, // so we reuse the 1 "row" for all of height
        };

        self.blit_mask(&mask, &bounds);
    }

    fn blit_anti_h2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        let bounds = ScreenIntRect::from_xywh(x, y, 2, 1).unwrap();

        let mask = Mask {
            image: [alpha0, alpha1],
            bounds,
            row_bytes: 2,
        };

        self.blit_mask(&mask, &bounds);
    }

    fn blit_anti_v2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        let bounds = ScreenIntRect::from_xywh(x, y, 1, 2).unwrap();

        let mask = Mask {
            image: [alpha0, alpha1],
            bounds,
            row_bytes: 1,
        };

        self.blit_mask(&mask, &bounds);
    }

    fn blit_rect(&mut self, rect: &ScreenIntRect) {
        if let Some(c) = self.memset2d_color {
            if self.is_mask {
                for y in 0..rect.height() {
                    let start = self
                        .pixmap
                        .offset(rect.x() as usize, (rect.y() + y) as usize);
                    let end = start + rect.width() as usize;
                    self.pixmap.data[start..end]
                        .iter_mut()
                        .for_each(|p| *p = c.alpha());
                }
            } else {
                for y in 0..rect.height() {
                    let start = self
                        .pixmap
                        .offset(rect.x() as usize, (rect.y() + y) as usize);
                    let end = start + rect.width() as usize;
                    self.pixmap.pixels_mut()[start..end]
                        .iter_mut()
                        .for_each(|p| *p = c);
                }
            }

            return;
        }
        if self.draw_direct(rect) {
            return;
        }

        let mask_ctx = self.mask.map(|c| c.mask_ctx()).unwrap_or_default();

        self.blit_rect_rp.run(
            rect,
            pipeline::AAMaskCtx::default(),
            mask_ctx,
            self.pixmap_src,
            self.pixmap,
        );
    }

    fn blit_mask(&mut self, mask: &Mask, clip: &ScreenIntRect) {
        let aa_mask_ctx = pipeline::AAMaskCtx {
            pixels: mask.image,
            stride: mask.row_bytes,
            shift: (mask.bounds.left() + mask.bounds.top() * mask.row_bytes) as usize,
        };

        let mask_ctx = self.mask.map(|c| c.mask_ctx()).unwrap_or_default();

        self.blit_mask_rp
            .run(clip, aa_mask_ctx, mask_ctx, self.pixmap_src, self.pixmap);
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    /// Lumen patch: a layer drawn one pixel over one looks as through the
    /// pipeline.
    #[test]
    fn layers_are_drawn_alike_either_way() {
        let (w, h) = (53u32, 17u32);
        let noise = |mut seed: u32| {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            for p in pixmap.pixels_mut() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let [a, r, g, b] = seed.to_be_bytes();
                let a = if seed % 7 == 0 { 255 } else { a };
                *p = ColorU8::from_rgba(r, g, b, a).premultiply();
            }
            pixmap
        };
        let (layer, under) = (noise(3), noise(9));
        for opacity in [1.0, 0.4] {
            for (x, y) in [(0.0, 0.0), (5.0, -3.0), (-20.0, 9.0)] {
                let draw = |force_hq_pipeline| {
                    let mut to = under.clone();
                    let paint = Paint {
                        shader: Pattern::new(
                            layer.as_ref(),
                            SpreadMode::Pad,
                            FilterQuality::Bilinear,
                            opacity,
                            Transform::from_translate(x, y),
                        ),
                        force_hq_pipeline,
                        ..Paint::default()
                    };
                    let rect = Rect::from_xywh(x, y, w as f32, h as f32).unwrap();
                    let path = PathBuilder::from_rect(rect);
                    let (rule, ts) = (FillRule::Winding, Transform::identity());
                    to.fill_path(&path, &paint, rule, ts, None);
                    to
                };
                let (direct, pipeline) = (draw(false), draw(true));
                assert!(direct.data() != under.data());
                let pairs = direct.data().iter().zip(pipeline.data());
                let off = pairs.map(|(a, b)| a.abs_diff(*b)).max();
                assert!(off <= Some(1), "{opacity} at {x}, {y}: {off:?}");
            }
        }
    }
}
