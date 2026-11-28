//! Decoded image contract. Decoder implemented by `lumen-paint` (`ImageCodec`).

use std::fmt;
use std::sync::Arc;

use crate::Result;

/// A decoded bitmap: RGBA8, **premultiplied** alpha, row-major, no padding
/// (`pixels.len() == width * height * 4`).
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl DecodedImage {
    /// Bytes of pixel memory held (for memory accounting).
    pub fn byte_size(&self) -> usize {
        self.pixels.len()
    }
}

impl fmt::Debug for DecodedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DecodedImage({}x{})", self.width, self.height)
    }
}

/// Shared, immutable decoded image. The same `Arc` is referenced from the
/// page's image map, layout fragments and display list (never copied).
pub type ImageRef = Arc<DecodedImage>;

/// Image decoding contract.
pub trait ImageDecoder: Send + Sync {
    /// Decode PNG/JPEG/GIF (first frame)/WebP, sniffing the format from the
    /// bytes (`content_type` is only a hint). Images above the pixel limit
    /// (PLAN.md: 32 Mpx) → [`crate::Error::TooLarge`]; garbage → [`crate::Error::Decode`].
    fn decode(&self, bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage>;
}
