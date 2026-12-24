//! AV1 decoding in software for AVIF images (lumen-paint) and for video where
//! Windows has no decoder (lumen-media): a safe wrapper around rav1d, the
//! Rust port of dav1d. All `unsafe` code of both users is in here.
//!
//! A [`Decoder`] works on the calling thread only: rav1d waits forever for a
//! worker thread that panicked, and one thread needs the least memory. The
//! pictures' size is checked before anything of their size is allocated.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;

use lumen_common::{Error, Result};
use rav1d::Dav1dResult;
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dLogger, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush,
    dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

/// `-EAGAIN`: more data is needed, or pictures have to be fetched first.
const AGAIN: Dav1dResult = Dav1dResult(-11);

/// Chroma subsampling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// No chroma planes.
    Gray,
    Yuv420,
    Yuv422,
    Yuv444,
}

impl Layout {
    /// How far the width and the height of the chroma planes are shifted.
    pub fn shifts(self) -> (u32, u32) {
        match self {
            Layout::Yuv420 => (1, 1),
            Layout::Yuv422 => (1, 0),
            Layout::Gray | Layout::Yuv444 => (0, 0),
        }
    }
}

/// The colour description of a stream (code points of ISO/IEC 23091-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

pub struct Settings {
    /// Largest picture, in pixels.
    pub max_pixels: u32,
    /// Which of the image's alternatives to decode (AVIF `a1op`).
    pub operating_point: u8,
    /// Every spatial layer comes out, not only the largest (AVIF `lsel`).
    pub all_layers: bool,
}

pub struct Decoder {
    /// `None` after a panic: what rav1d left behind is not used again.
    context: Option<Dav1dContext>,
    /// Data that waits for pictures to be fetched.
    pending: Option<Data>,
}

/// Owned input of the decoder.
struct Data(Dav1dData);

impl Data {
    fn new(bytes: &[u8], time: i64, duration: i64) -> Result<Data> {
        let mut data = Dav1dData::default();
        // SAFETY: `data` is valid; the call allocates `bytes.len()` bytes.
        let to = unsafe { dav1d_data_create(Some(NonNull::from(&mut data)), bytes.len()) };
        if to.is_null() {
            return Err(Error::Decode("AV1: no memory for the data".to_owned()));
        }
        // SAFETY: `to` has room for as many bytes and belongs to `data`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        data.m.timestamp = time;
        data.m.duration = duration;
        Ok(Data(data))
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: made by `dav1d_data_create`, or empty after it was taken.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut self.0))) };
    }
}

impl Decoder {
    pub fn new(settings: &Settings) -> Result<Decoder> {
        let mut raw = std::mem::MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: the call initializes all of `raw`.
        let mut raw = unsafe {
            dav1d_default_settings(NonNull::new_unchecked(raw.as_mut_ptr()));
            raw.assume_init()
        };
        raw.n_threads = 1;
        raw.max_frame_delay = 1;
        raw.frame_size_limit = settings.max_pixels;
        raw.operating_point = i32::from(settings.operating_point & 31);
        raw.all_layers = i32::from(settings.all_layers);
        // SAFETY: there is no callback to call.
        raw.logger = unsafe { Dav1dLogger::new(None, None) };
        let mut context = None;
        // SAFETY: both pointers are valid; `raw` is read, not kept.
        let result = unsafe {
            dav1d_open(
                Some(NonNull::from(&mut context)),
                Some(NonNull::from(&mut raw)),
            )
        };
        if context.is_none() {
            return Err(failed("open", result));
        }
        Ok(Decoder {
            context,
            pending: None,
        })
    }

    /// Decode one temporal unit (the data of an image, a container's sample).
    /// Fetch its pictures with [`Self::pull`] before the next one.
    pub fn push(&mut self, bytes: &[u8], time: i64, duration: i64) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::Decode("AV1: pictures were not fetched".to_owned()));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        self.send(Data::new(bytes, time, duration)?)
    }

    fn send(&mut self, mut data: Data) -> Result<()> {
        let context = self.context.ok_or_else(broken)?;
        // SAFETY: the context is open, and `data` is valid.
        let result = catch_unwind(AssertUnwindSafe(|| unsafe {
            dav1d_send_data(Some(context), Some(NonNull::from(&mut data.0)))
        }));
        match result {
            Ok(Dav1dResult(0)) => Ok(()),
            Ok(AGAIN) => {
                self.pending = Some(data);
                Ok(())
            }
            Ok(error) => Err(failed("decode", error)),
            Err(_) => {
                // rav1d took the data without telling.
                std::mem::forget(data);
                Err(self.panicked())
            }
        }
    }

    /// The next picture, if there is one.
    pub fn pull(&mut self) -> Result<Option<Picture>> {
        loop {
            let context = self.context.ok_or_else(broken)?;
            let mut picture = Dav1dPicture::default();
            // SAFETY: the context is open, and `picture` is valid.
            let result = catch_unwind(AssertUnwindSafe(|| unsafe {
                dav1d_get_picture(Some(context), Some(NonNull::from(&mut picture)))
            }));
            match result {
                Ok(Dav1dResult(0)) => return Picture::new(picture).map(Some),
                Ok(AGAIN) => match self.pending.take() {
                    Some(data) => {
                        self.send(data)?;
                        if self.pending.is_some() {
                            return Err(Error::Decode("AV1: the decoder is stuck".to_owned()));
                        }
                    }
                    None => return Ok(None),
                },
                Ok(error) => return Err(failed("decode", error)),
                Err(_) => return Err(self.panicked()),
            }
        }
    }

    /// Forget everything before a new position.
    pub fn flush(&mut self) {
        self.pending = None;
        let Some(context) = self.context else {
            return;
        };
        // SAFETY: the context is open.
        if catch_unwind(AssertUnwindSafe(|| unsafe { dav1d_flush(context) })).is_err() {
            self.panicked();
        }
    }

    /// The context is lost, and its memory with it.
    fn panicked(&mut self) -> Error {
        self.context = None;
        broken()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the context is open and used by nobody else; `None` is
        // left alone.
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            dav1d_close(Some(NonNull::from(&mut self.context)));
        }));
    }
}

fn failed(what: &str, Dav1dResult(code): Dav1dResult) -> Error {
    Error::Decode(format!("AV1: cannot {what} (error {code})"))
}

fn broken() -> Error {
    Error::Decode("AV1: the decoder gave up".to_owned())
}

/// A decoded picture. Its memory goes back to the decoder when dropped.
pub struct Picture {
    raw: Dav1dPicture,
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    /// Bits per sample: 8 (one byte each), 10 or 12 (two, little endian).
    pub depth: u8,
    pub colour: Colour,
    /// The spatial layer.
    pub layer: u8,
    pub time: i64,
    pub duration: i64,
}

/// Rows of samples.
#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub data: &'a [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
}

impl<'a> Plane<'a> {
    /// The bytes of a row, and of the padding behind it.
    pub fn row(&self, y: u32) -> &'a [u8] {
        let row = &self.data[y as usize * self.stride..];
        &row[..row.len().min(self.stride)]
    }
}

impl Picture {
    fn new(raw: Dav1dPicture) -> Result<Picture> {
        // SAFETY: a picture that rav1d returned has its sequence header.
        let colour = raw.seq_hdr.map(|header| unsafe { header.as_ref() });
        let colour = colour.map(|header| Colour {
            primaries: header.pri as u16,
            transfer: header.trc as u16,
            matrix: header.mtrx as u16,
            full_range: header.color_range != 0,
        });
        let picture = Picture {
            width: raw.p.w as u32,
            height: raw.p.h as u32,
            layout: match raw.p.layout {
                DAV1D_PIXEL_LAYOUT_I400 => Layout::Gray,
                DAV1D_PIXEL_LAYOUT_I420 => Layout::Yuv420,
                DAV1D_PIXEL_LAYOUT_I422 => Layout::Yuv422,
                _ => Layout::Yuv444,
            },
            depth: raw.p.bpc as u8,
            colour: colour.unwrap_or(Colour {
                primaries: 2,
                transfer: 2,
                matrix: 2,
                full_range: false,
            }),
            // SAFETY: as with the sequence header.
            layer: raw
                .frame_hdr
                .map_or(0, |header| unsafe { header.as_ref() }.spatial_id),
            time: raw.m.timestamp,
            duration: raw.m.duration,
            raw,
        };
        if picture.raw.data[0].is_none() || picture.raw.stride[0] <= 0 {
            return Err(Error::Decode("AV1: a picture without pixels".to_owned()));
        }
        Ok(picture)
    }

    /// Plane 0 is luma, 1 and 2 are blue and red chroma ([`Layout::Gray`] has
    /// none).
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let (mut width, mut height) = (self.width as usize, self.height as usize);
        if index > 0 {
            if self.layout == Layout::Gray {
                return None;
            }
            let (x, y) = self.layout.shifts();
            width = width.div_ceil(1 << x);
            height = height.div_ceil(1 << y);
        }
        let data = (*self.raw.data.get(index)?)?;
        let stride = usize::try_from(self.raw.stride[index.min(1)]).ok()?;
        let row = width * if self.depth > 8 { 2 } else { 1 };
        let len = stride * (height - 1) + row;
        // SAFETY: rav1d allocated `height` rows of `stride` initialized bytes
        // for this plane; nobody writes to a picture once it is out, and it
        // lives as long as `self`.
        let data = unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), len) };
        Some(Plane { data, stride })
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: the picture came from `dav1d_get_picture`.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.raw))) };
    }
}
