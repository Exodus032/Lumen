//! Pictures from the network: the file is kept, its pixels only while they
//! are of use.
//!
//! As in Chromium, a picture is decoded when it is about to be drawn, at the
//! mip level nearest above the size it is drawn at (a 2920 px wide photo
//! shown 700 px wide needs a sixteenth of its pixels). The page engine
//! prepares what comes near the viewport and lets go of the rest; whoever
//! needs pixels that are not there gets them at once ([`StoredImage::pixels`]
//! decodes), so nothing is ever drawn without them.

use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::image::ImageDecoder;

/// Pictures up to this many bytes of pixels stay decoded: a page's icons
/// and thumbnails are not worth their files.
const SMALL: usize = 64 << 10;

/// Whether keeping the file instead of the pixels saves enough.
fn pays(pixels: usize, file: usize) -> bool {
    pixels > SMALL && file < pixels / 4 * 3
}

/// A still raster image: its file and the pixels decoded from it.
pub struct StoredImage {
    width: u32,
    height: u32,
    /// `None`: the pixels are kept instead.
    source: Option<Source>,
    held: Mutex<Held>,
    decoded: Condvar,
    opaque: OnceLock<bool>,
}

enum Source {
    File {
        file: Box<[u8]>,
        decoder: Arc<dyn ImageDecoder>,
    },
    /// Another image, its pixels changed.
    Image {
        of: Arc<StoredImage>,
        change: Change,
    },
}

/// Changes premultiplied RGBA8 pixels, so many per row, in place.
type Change = Box<dyn Fn(&mut [u8], usize) + Send + Sync>;

impl Source {
    fn file(&self) -> &[u8] {
        match self {
            Source::File { file, .. } => file,
            Source::Image { .. } => &[],
        }
    }
}

#[derive(Default)]
struct Held {
    levels: Vec<Level>,
    /// Someone is decoding.
    busy: bool,
    /// The file cannot be decoded.
    broken: bool,
}

struct Level {
    level: u8,
    pixels: Arc<Vec<u8>>,
    used: Instant,
}

/// The pixels of one mip level: premultiplied RGBA8.
#[derive(Clone, Debug)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
}

impl StoredImage {
    /// The still raster image in `file`, not decoded yet if that is worth
    /// its while; `None` when it has to be decoded as a whole (an animation,
    /// an SVG, an icon file, something damaged).
    pub fn open(file: Vec<u8>, decoder: &Arc<dyn ImageDecoder>) -> Result<StoredImage, Vec<u8>> {
        let Some((width, height)) = decoder.still_size(&file) else {
            return Err(file);
        };
        let bytes = width as usize * height as usize * 4;
        if pays(bytes, file.len()) {
            return Ok(StoredImage {
                width,
                height,
                source: Some(Source::File {
                    file: file.into_boxed_slice(),
                    decoder: Arc::clone(decoder),
                }),
                held: Mutex::default(),
                decoded: Condvar::new(),
                opaque: OnceLock::new(),
            });
        }
        match decoder.decode(&file, None) {
            Ok(image) if (image.width, image.height) == (width, height) => Ok(
                StoredImage::decoded(file, (width, height), image.pixels, decoder),
            ),
            _ => Err(file),
        }
    }

    /// An image whose file `file` had to be decoded, into `pixels`.
    pub fn decoded(
        file: Vec<u8>,
        (width, height): (u32, u32),
        pixels: Vec<u8>,
        decoder: &Arc<dyn ImageDecoder>,
    ) -> StoredImage {
        let source = pays(pixels.len(), file.len()).then(|| Source::File {
            file: file.into_boxed_slice(),
            decoder: Arc::clone(decoder),
        });
        StoredImage {
            width,
            height,
            source,
            held: Mutex::new(Held {
                levels: vec![Level {
                    level: 0,
                    pixels: Arc::new(pixels),
                    used: Instant::now(),
                }],
                ..Held::default()
            }),
            decoded: Condvar::new(),
            opaque: OnceLock::new(),
        }
    }

    /// `of` with its pixels changed by `change` whenever they are decoded.
    pub fn derived(
        of: &Arc<StoredImage>,
        change: impl Fn(&mut [u8], usize) + Send + Sync + 'static,
    ) -> StoredImage {
        StoredImage {
            width: of.width,
            height: of.height,
            source: Some(Source::Image {
                of: Arc::clone(of),
                change: Box::new(change),
            }),
            held: Mutex::default(),
            decoded: Condvar::new(),
            opaque: OnceLock::new(),
        }
    }

    /// Whether it covers all of its box, as far as its file says so without
    /// being decoded: a file that only may have clear parts counts as clear.
    pub fn opaque(&self) -> bool {
        *self.opaque.get_or_init(|| match &self.source {
            Some(source) => opaque_file(source.file()),
            None => {
                let held = self.held();
                let level = held.levels.iter().min_by_key(|l| l.level);
                level.is_some_and(|l| l.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255))
            }
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The mip level to draw the image with over `width × height` device
    /// pixels: the smallest one that need not be enlarged.
    pub fn level_for(&self, width: f32, height: f32) -> u8 {
        // (Half a pixel of a drawn size is rounding.)
        let enough = |full: u32, level: u8, drawn: f32| (full >> level) as f32 + 0.5 >= drawn;
        let mut level = 0;
        while level < 16
            && (self.width >> (level + 1)).max(self.height >> (level + 1)) > 0
            && enough(self.width, level + 1, width)
            && enough(self.height, level + 1, height)
        {
            level += 1;
        }
        level
    }

    /// The bytes of the pixels of mip level `level`.
    pub fn level_bytes(&self, level: u8) -> usize {
        let (w, h) = mip_size(self.width, self.height, level);
        w as usize * h as usize * 4
    }

    /// The pixels of mip level `level`, decoding the file if they are not
    /// there; `None` if it cannot be decoded.
    pub fn pixels(&self, level: u8) -> Option<Mip> {
        let (width, height) = mip_size(self.width, self.height, level);
        let mip = |pixels: &Arc<Vec<u8>>| {
            Some(Mip {
                width,
                height,
                pixels: Arc::clone(pixels),
            })
        };
        let mut held = self.held();
        let finer = loop {
            if let Some(l) = held.levels.iter_mut().find(|l| l.level == level) {
                l.used = Instant::now();
                return mip(&l.pixels);
            }
            if held.broken {
                return None;
            }
            // The nearest finer level makes this one.
            let finer = held.levels.iter().filter(|l| l.level < level);
            if let Some(l) = finer.max_by_key(|l| l.level) {
                break Some((l.level, Arc::clone(&l.pixels)));
            }
            if !held.busy {
                break None;
            }
            held = self
                .decoded
                .wait(held)
                .unwrap_or_else(PoisonError::into_inner);
        };
        let pixels = match &finer {
            Some((from, pixels)) => {
                drop(held);
                let (w, h) = mip_size(self.width, self.height, *from);
                Some(coarser(pixels, w, h, level - from))
            }
            None => {
                held.busy = true;
                drop(held);
                self.decode(level)
            }
        };
        let mut held = self.held();
        if finer.is_none() {
            held.busy = false;
            held.broken = pixels.is_none();
            self.decoded.notify_all();
        }
        let pixels = Arc::new(pixels?);
        if !held.levels.iter().any(|l| l.level == level) {
            held.levels.push(Level {
                level,
                pixels: Arc::clone(&pixels),
                used: Instant::now(),
            });
        }
        mip(&pixels)
    }

    fn decode(&self, level: u8) -> Option<Vec<u8>> {
        let (file, decoder) = match self.source.as_ref()? {
            Source::File { file, decoder } => (file, decoder),
            Source::Image { of, change } => {
                let mip = of.pixels(level)?;
                let mut pixels = mip.pixels.to_vec();
                // (Nobody else draws it, or soon wants it again.)
                of.trim(None, Instant::now(), Duration::ZERO);
                change(&mut pixels, mip.width as usize);
                return Some(pixels);
            }
        };
        // (A panicking decoder must not leave the others waiting.)
        let image = panic::catch_unwind(AssertUnwindSafe(|| decoder.decode(file, None)))
            .ok()?
            .ok()?;
        let whole = (image.width, image.height) == (self.width, self.height)
            && image.pixels.len() == self.level_bytes(0);
        whole.then(|| match level {
            0 => image.pixels,
            _ => coarser(&image.pixels, self.width, self.height, level),
        })
    }

    /// Whether the pixels of just this level are there (or never will be).
    pub fn holds(&self, level: u8) -> bool {
        let held = self.held();
        held.broken || held.levels.iter().any(|l| l.level == level)
    }

    /// Whether `level` can be drawn without decoding the file.
    pub fn ready(&self, level: u8) -> bool {
        let held = self.held();
        held.broken || held.levels.iter().any(|l| l.level <= level)
    }

    /// Whether decoding failed.
    pub fn broken(&self) -> bool {
        self.held().broken
    }

    /// Let go of all pixels but those of `keep` that nobody used within the
    /// last `rest`. When the next of them will have rested that long.
    pub fn trim(&self, keep: Option<u8>, now: Instant, rest: Duration) -> Option<Instant> {
        let mut held = self.held();
        if held.levels.is_empty() {
            return None;
        }
        // The level to keep is made from a finer one when it is drawn.
        let base = if self.source.is_none() {
            Some(0)
        } else {
            keep.filter(|k| !held.levels.iter().any(|l| l.level == *k))
                .and_then(|k| held.levels.iter().map(|l| l.level).filter(|l| *l < k).max())
        };
        let mut next: Option<Instant> = None;
        held.levels.retain(|l| {
            if Some(l.level) == keep || Some(l.level) == base {
                return true;
            }
            let due = l.used + rest;
            if due > now {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
            due > now
        });
        next
    }

    /// Bytes of pixels held now.
    pub fn pixel_bytes(&self) -> usize {
        self.held().levels.iter().map(|l| l.pixels.len()).sum()
    }

    /// Bytes held: the file and the pixels.
    pub fn byte_size(&self) -> usize {
        self.pixel_bytes() + self.source.as_ref().map_or(0, |s| s.file().len())
    }
}

/// Whether the picture in `file` has no clear parts, by its first bytes.
fn opaque_file(file: &[u8]) -> bool {
    let head = &file[..file.len().min(2048)];
    let says = |what: &[u8]| head.windows(what.len()).any(|w| w == what);
    if head.starts_with(b"\xFF\xD8") {
        true
    } else if head.starts_with(b"\x89PNG") {
        // Color types 4 and 6 have an alpha channel.
        head.get(25).is_some_and(|t| t & 4 == 0) && !says(b"tRNS")
    } else if head.starts_with(b"RIFF") && head.len() > 24 {
        match &head[12..16] {
            b"VP8 " => true,
            b"VP8X" => head[20] & 0x10 == 0,
            b"VP8L" => head[24] & 0x10 == 0,
            _ => false,
        }
    } else if says(b"ftypavif") {
        !says(b":alpha")
    } else {
        false
    }
}

/// The pictures of a document. Many pages ask for one file in several ways
/// (as an element and as a background, under two addresses): its bytes and
/// pixels are there once.
#[derive(Default)]
pub struct StoredImages(Mutex<Vec<Weak<StoredImage>>>);

impl StoredImages {
    /// `image`, or the one that is there with the same file.
    pub fn one(&self, image: Arc<StoredImage>) -> Arc<StoredImage> {
        let Some(own) = &image.source else {
            return image;
        };
        let mut images = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        images.retain(|image| image.strong_count() > 0);
        let same = |other: &Arc<StoredImage>| {
            (other.source.as_ref()).is_some_and(|source| source.file() == own.file())
        };
        if let Some(there) = images.iter().filter_map(Weak::upgrade).find(same) {
            return there;
        }
        images.push(Arc::downgrade(&image));
        image
    }
}

/// The size of mip level `level` of a `width × height` image.
fn mip_size(width: u32, height: u32, level: u8) -> (u32, u32) {
    (
        (width >> level.min(31)).max(1),
        (height >> level.min(31)).max(1),
    )
}

/// `levels` mip levels below the `width × height` bitmap `pixels`.
fn coarser(pixels: &[u8], width: u32, height: u32, levels: u8) -> Vec<u8> {
    let (mut w, mut h) = (width as usize, height as usize);
    let mut out = halve(pixels, w, h);
    for _ in 1..levels {
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
        out = halve(&out, w, h);
    }
    out
}

/// The next mip level: averages of 2 × 2 pixels; along an odd extent of
/// three, the middle one twice (as Skia's mip maps).
fn halve(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (dw, dh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = Vec::with_capacity(dw * dh * 4);
    let taps = |n: usize| -> &'static [u32] {
        match n {
            1 => &[1],
            n if n % 2 == 0 => &[1, 1],
            _ => &[1, 2, 1],
        }
    };
    let (tx, ty) = (taps(w), taps(h));
    if tx.len() == 2 && ty.len() == 2 {
        for rows in src.chunks_exact(w * 8) {
            let (top, bottom) = rows.split_at(w * 4);
            for (t, b) in top.chunks_exact(8).zip(bottom.chunks_exact(8)) {
                let mean = |c: usize| {
                    ((u16::from(t[c])
                        + u16::from(t[c + 4])
                        + u16::from(b[c])
                        + u16::from(b[c + 4]))
                        >> 2) as u8
                };
                out.extend_from_slice(&[mean(0), mean(1), mean(2), mean(3)]);
            }
        }
        return out;
    }
    let shift = tx.iter().sum::<u32>().ilog2() + ty.iter().sum::<u32>().ilog2();
    for y in 0..dh {
        for x in 0..dw {
            let mut sum = [0u32; 4];
            for (j, wy) in ty.iter().enumerate() {
                for (i, wx) in tx.iter().enumerate() {
                    let at = ((y * 2 + j) * w + x * 2 + i) * 4;
                    for (s, v) in sum.iter_mut().zip(&src[at..at + 4]) {
                        *s += u32::from(*v) * wx * wy;
                    }
                }
            }
            out.extend(sum.map(|s| (s >> shift) as u8));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::image::DecodedImage;
    use crate::{Error, Result};

    /// Files are `[width, height, value, …]`; a value of 0 is broken.
    #[derive(Default)]
    struct Fake {
        decodes: AtomicUsize,
    }

    impl ImageDecoder for Fake {
        fn decode(&self, bytes: &[u8], _: Option<&str>) -> Result<DecodedImage> {
            self.decodes.fetch_add(1, Ordering::SeqCst);
            let (w, h, v) = (u32::from(bytes[0]) * 4, u32::from(bytes[1]) * 4, bytes[2]);
            if v == 0 {
                return Err(Error::Decode("broken".to_owned()));
            }
            Ok(DecodedImage::raster(w, h, vec![v; (w * h * 4) as usize]))
        }

        fn still_size(&self, bytes: &[u8]) -> Option<(u32, u32)> {
            Some((u32::from(bytes[0]) * 4, u32::from(bytes[1]) * 4))
        }
    }

    fn open(file: &[u8]) -> (Arc<Fake>, StoredImage) {
        let fake = Arc::new(Fake::default());
        let decoder: Arc<dyn ImageDecoder> = fake.clone();
        let image = StoredImage::open(file.to_vec(), &decoder).ok().unwrap();
        (fake, image)
    }

    const REST: Duration = Duration::from_secs(1);

    #[test]
    fn decodes_when_asked_and_again_after_letting_go() {
        let (fake, image) = open(&[100, 50, 7]);
        assert_eq!((image.pixel_bytes(), image.byte_size()), (0, 3));
        let mip = image.pixels(0).unwrap();
        assert_eq!((mip.width, mip.height), (400, 200));
        assert_eq!(mip.pixels.len(), 400 * 200 * 4);
        image.pixels(0).unwrap();
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1);

        let now = Instant::now();
        assert!(image.trim(None, now, REST).is_some(), "used just now");
        assert!(image.ready(0));
        assert!(image.trim(None, now + REST * 2, REST).is_none());
        assert_eq!(image.pixel_bytes(), 0);
        assert!(!image.ready(0));
        assert!(image.pixels(0).unwrap().pixels.iter().all(|&b| b == 7));
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn one_file_is_there_once() {
        let images = StoredImages::default();
        let new = |file: &[u8]| Arc::new(open(file).1);
        let first = images.one(new(&[100, 50, 7]));
        assert!(Arc::ptr_eq(&images.one(new(&[100, 50, 7])), &first));
        assert!(!Arc::ptr_eq(&images.one(new(&[100, 50, 8])), &first));
        // Nothing is kept for it.
        let gone = Arc::downgrade(&first);
        drop(first);
        assert!(gone.upgrade().is_none());
        let next = images.one(new(&[100, 50, 7]));
        assert!(Arc::ptr_eq(&images.one(new(&[100, 50, 7])), &next));
    }

    #[test]
    fn holds_the_level_it_is_drawn_at() {
        let (fake, image) = open(&[100, 50, 9]);
        assert_eq!(image.level_for(400.0, 200.0), 0);
        assert_eq!(image.level_for(201.0, 100.0), 0);
        assert_eq!(image.level_for(200.0, 100.0), 1);
        assert_eq!(image.level_for(200.0, 60.0), 1, "both axes count");
        assert_eq!(image.level_for(60.0, 30.0), 2);
        assert_eq!(image.level_for(800.0, 10.0), 0);

        let mip = image.pixels(2).unwrap();
        assert_eq!((mip.width, mip.height), (100, 50));
        assert_eq!(image.pixel_bytes(), 100 * 50 * 4, "not the whole image");
        assert!(image.ready(3) && !image.ready(1));
        image.pixels(3).unwrap();
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1, "made from level 2");

        let later = Instant::now() + REST * 2;
        image.trim(Some(3), later, REST);
        assert_eq!(image.pixel_bytes(), 50 * 25 * 4);
        // A finer level stays until the one to keep is made from it.
        image.trim(Some(4), later, REST);
        assert!(image.ready(4));
    }

    #[test]
    fn small_images_keep_their_pixels() {
        let (fake, image) = open(&[10, 10, 3]);
        assert_eq!(image.byte_size(), 40 * 40 * 4, "without the file");
        image.trim(None, Instant::now() + REST * 2, REST);
        assert!(image.ready(0));
        assert_eq!(image.pixels(1).unwrap().width, 20);
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn broken_files_are_tried_once() {
        let (fake, image) = open(&[100, 50, 0]);
        assert!(image.pixels(0).is_none());
        assert!(image.pixels(1).is_none());
        assert!(image.broken() && image.ready(0));
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn derived_images_change_every_level() {
        let (fake, image) = open(&[100, 50, 7]);
        let image = Arc::new(image);
        let brighter = StoredImage::derived(&image, |px, _| px.iter_mut().for_each(|v| *v += 1));
        assert_eq!(brighter.size(), image.size());
        let mip = brighter.pixels(1).unwrap();
        assert_eq!((mip.width, mip.height), (200, 100));
        assert!(mip.pixels.iter().all(|&b| b == 8));
        assert_eq!(image.pixel_bytes(), 0, "only the changed pixels are held");
        brighter.pixels(1).unwrap();
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn files_say_whether_they_cover_their_box() {
        let png = |kind: u8, more: &[u8]| {
            let mut f = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x08\0\0\0\x08\x08".to_vec();
            f.push(kind);
            f.extend_from_slice(more);
            f
        };
        assert!(opaque_file(&png(2, b"")) && !opaque_file(&png(6, b"")));
        assert!(!opaque_file(&png(3, b"....PLTE....tRNS")));
        assert!(opaque_file(b"\xFF\xD8\xFF\xE0"));
        let webp = |kind: &[u8; 4], flags: [u8; 5]| {
            let mut f = b"RIFF\0\0\0\0WEBP".to_vec();
            f.extend_from_slice(kind);
            f.extend_from_slice(&[0; 4]);
            f.extend_from_slice(&flags);
            f.extend_from_slice(&[0; 8]);
            f
        };
        assert!(opaque_file(&webp(b"VP8 ", [0; 5])));
        assert!(!opaque_file(&webp(b"VP8X", [0x10, 0, 0, 0, 0])));
        assert!(!opaque_file(&webp(b"VP8L", [0x2F, 0, 0, 0, 0x10])));
        assert!(opaque_file(&webp(b"VP8L", [0x2F, 0, 0, 0, 0])));
    }

    #[test]
    fn many_ask_one_decodes() {
        let (fake, image) = open(&[200, 200, 5]);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| assert!(image.pixels(1).is_some()));
            }
        });
        assert_eq!(fake.decodes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn halving_averages() {
        let px = |v: &[u8]| v.iter().flat_map(|&v| [v; 4]).collect::<Vec<u8>>();
        assert_eq!(halve(&px(&[0, 4, 8, 12]), 2, 2), px(&[6]));
        assert_eq!(halve(&px(&[0, 4, 8]), 3, 1), px(&[4]));
        assert_eq!(halve(&px(&[8, 0, 0, 0, 0, 0, 0, 0, 8]), 3, 3), px(&[1]));
        assert_eq!(halve(&px(&[1, 3, 5, 7]), 4, 1), px(&[2, 6]));
        assert_eq!(coarser(&px(&[10; 64]), 8, 8, 3), px(&[10]));
    }
}
