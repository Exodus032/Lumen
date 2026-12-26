//! What stands in for an image that did not load: a small icon with the
//! alternative text, or in a frame of the image's size.

use std::sync::{Arc, LazyLock};

use lumen_common::dom::{Document, ElementData, NodeId as DomId};
use lumen_common::forms::InputType;
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::style::{Color, ComputedStyle};

/// Width and height of the icon.
pub(crate) const ICON_SIZE: f32 = 16.0;

pub(crate) enum Fallback {
    /// The icon and this text, in the flow of the line.
    Text(String),
    /// A box of the stated size with a thin frame around the icon.
    Frame,
    Icon,
    Nothing,
}

/// What the image element `id` (without an image) shows; `None`: an empty
/// image, which may still be loading.
pub(crate) fn fallback(
    doc: &Document,
    id: DomId,
    e: &ElementData,
    style: &ComputedStyle,
) -> Option<Fallback> {
    let failed = doc.image_failed(id);
    let text = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_owned);
    if InputType::of(e) == Some(InputType::Image) {
        if !failed && e.has_attr("src") {
            return None;
        }
        return Some(match e.attr("alt").or(e.attr("value")) {
            Some("") => Fallback::Nothing,
            label => Fallback::Text(label.unwrap_or("Submit").to_owned()),
        });
    }
    let names_source = e.has_attr("src") || e.has_attr("srcset");
    if !e.is("img") || names_source && !failed {
        return None;
    }
    let alt = e.attr("alt");
    if let Some(label) = text(alt).or_else(|| text(e.attr("title"))) {
        return Some(Fallback::Text(label));
    }
    if !names_source || e.attr("src").is_some_and(|s| s.trim().is_empty()) {
        return None;
    }
    let sized = !style.width.is_auto() && !style.height.is_auto();
    match alt {
        _ if sized => Some(Fallback::Frame),
        Some(_) => None,
        None => Some(Fallback::Icon),
    }
}

/// `#` outline, `f` fold, `s` sky, `c` cloud, `g` hill.
const ICON: [&str; 16] = [
    " ###########    ",
    " #sssssssss##   ",
    " #sssccsssf##   ",
    " #ssccccssff##  ",
    " #sccccccssss#  ",
    " #sssssssssss#  ",
    " #ssssssssss    ",
    " #sssssssss  #  ",
    " #ssssgggs  s#  ",
    " #sssgggg  ss#  ",
    " #ssgggg  ggs#  ",
    " #sgggg  gggg#  ",
    " #gggg  ggggg#  ",
    " #ggg  gggggg#  ",
    " ###  ########  ",
    "                ",
];

pub(crate) fn icon() -> ImageRef {
    static PICTURE: LazyLock<ImageRef> = LazyLock::new(|| {
        let color = |c: u8| match c {
            b'#' => Color::rgb(0x8A, 0x8A, 0x8A),
            b'f' => Color::rgb(0xD8, 0xD8, 0xD8),
            b's' => Color::rgb(0xC3, 0xD9, 0xF5),
            b'c' => Color::WHITE,
            b'g' => Color::rgb(0x4F, 0xA8, 0x3D),
            _ => Color::TRANSPARENT,
        };
        let rows = ICON.iter().flat_map(|row| row.bytes());
        let pixels = rows.map(color).flat_map(|c| [c.r, c.g, c.b, c.a]).collect();
        let side = ICON.len() as u32;
        Arc::new(DecodedImage::raster(side, side, pixels))
    });
    PICTURE.clone()
}
