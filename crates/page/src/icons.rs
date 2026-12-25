//! The document's icon for the browser's tab strip and lists: which of its
//! `<link rel=icon>`s, or `/favicon.ico`, chosen as Chrome does on the
//! desktop. The shell is told the choice and only has it fetched when it
//! does not know that icon yet.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::ElementData;
use lumen_common::image::ImageRef;
use lumen_common::msg::{EngineEvent, SiteIcon, SiteIconEvent};
use lumen_common::net::{Destination, Request};

use crate::loader::{FetchCx, Target, Work};
use crate::state::DocState;

/// Side of an icon in CSS px.
const SHOWN: f32 = 16.0;
/// Largest side kept: the shown size at 200 %.
const KEPT: u32 = 32;
/// Icons tried of one document.
const MAX_TRIED: usize = 8;

/// A possible icon and how well its declared size fits (1: exactly; an
/// undeclared one may).
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    url: Url,
    cost: f32,
}

#[derive(Debug, Default)]
pub(crate) struct Icons {
    /// The document's links may have changed.
    pub dirty: bool,
    chosen: Vec<Candidate>,
    /// The place in `chosen` of the one asked for.
    at: usize,
    fetching: bool,
    best: Option<(f32, SiteIcon)>,
}

impl Icons {
    /// Of a new document: nothing is known.
    pub fn new() -> Icons {
        Icons {
            dirty: true,
            ..Icons::default()
        }
    }
}

/// How badly an image with this larger side looks at `wanted` px: 1 fits,
/// smaller ones that must grow are worse than larger ones.
fn cost(side: f32, wanted: f32) -> f32 {
    if side >= wanted {
        side / wanted
    } else {
        wanted / side.max(1.0) * 1.5
    }
}

/// `sizes` is unordered; `any` says nothing about how well it fits.
fn declared_cost(el: &ElementData, wanted: f32) -> f32 {
    el.attr("sizes")
        .unwrap_or("")
        .split_ascii_whitespace()
        .filter_map(|s| {
            let (w, h) = s.split_once(['x', 'X'])?;
            Some(w.parse::<u16>().ok()?.max(h.parse::<u16>().ok()?))
        })
        .map(|side| cost(f32::from(side), wanted))
        .reduce(f32::min)
        .unwrap_or(1.0)
}

fn is_icon_link(el: &ElementData) -> bool {
    el.is("link")
        && el.attr("rel").is_some_and(|rel| {
            rel.split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("icon"))
        })
}

impl DocState {
    fn icon_size(&self) -> f32 {
        (SHOWN * self.media.device_pixel_ratio).clamp(SHOWN, KEPT as f32)
    }

    fn icon_candidates(&self) -> Vec<Candidate> {
        let wanted = self.icon_size();
        let mut found = Vec::new();
        // (Only the head's; of equals, the last one is Chrome's first try.)
        if let Some(head) = self.doc.head() {
            let mut links: Vec<_> = self.doc.children(head).collect();
            links.reverse();
            for el in links.into_iter().filter_map(|n| self.doc.element(n)) {
                if !is_icon_link(el) {
                    continue;
                }
                let applies = el.attr("media").is_none_or(|m| {
                    m.trim().is_empty()
                        || crate::images::media_ok(m, &self.media, &*self.services.style)
                });
                let href = el.attr("href").filter(|h| !h.trim().is_empty());
                if let Some(url) = href.and_then(|h| self.doc.resolve_url(h))
                    && applies
                    && matches!(url.scheme(), "http" | "https" | "data" | "blob" | "file")
                    && !found.iter().any(|c: &Candidate| c.url == url)
                {
                    let cost = declared_cost(el, wanted);
                    found.push(Candidate { url, cost });
                }
            }
        }
        found.sort_by(|a, b| a.cost.total_cmp(&b.cost));
        found.truncate(MAX_TRIED);
        if found.is_empty()
            && matches!(self.doc.url.scheme(), "http" | "https")
            && let Ok(url) = self.doc.url.join("/favicon.ico")
        {
            found.push(Candidate { url, cost: 1.0 });
        }
        found
    }

    /// Tells the shell the icon of a loaded top-level document, when it is
    /// another one.
    pub(crate) fn check_icons(&mut self) {
        if !self.icons.dirty
            || !self.completely_loaded
            || self.error_page
            || self.place.is_frame()
            || lumen_common::net::is_internal_page(&self.doc.url)
        {
            return;
        }
        self.icons.dirty = false;
        let chosen = self.icon_candidates();
        if chosen == self.icons.chosen && !chosen.is_empty() {
            return;
        }
        self.icons = Icons {
            chosen,
            ..Icons::default()
        };
        self.want_icon();
    }

    /// Asks for the next candidate that may be better than what is here.
    fn want_icon(&mut self) {
        let icons = &mut self.icons;
        icons.fetching = false;
        let best = icons.best.as_ref().map_or(f32::INFINITY, |b| b.0);
        match icons.chosen.get(icons.at).filter(|c| c.cost < best) {
            // (The shell keeps none of these by their address.)
            Some(c) if matches!(c.url.scheme(), "data" | "blob") => self.fetch_icon(),
            Some(c) if best.is_infinite() && icons.at == 0 => {
                self.out
                    .emit(EngineEvent::SiteIcon(SiteIconEvent::Wanted(c.url.clone())));
            }
            Some(_) => self.fetch_icon(),
            None => {
                let icon = icons.best.take().map(|b| b.1);
                self.out
                    .emit(EngineEvent::SiteIcon(SiteIconEvent::Found(icon)));
            }
        }
    }

    /// Fetches the icon last asked for.
    pub(crate) fn fetch_icon(&mut self) {
        if self.icons.fetching {
            return;
        }
        if let Some(c) = self.icons.chosen.get(self.icons.at) {
            self.icons.fetching = true;
            let work = Work::Icon(c.url.clone());
            self.loader.push(Target::Icon(c.url.clone()), work);
        }
    }

    pub(crate) fn icon_arrived(&mut self, url: &Url, icon: Option<(u32, SiteIcon)>) {
        // (Another one was chosen meanwhile.)
        if !self.icons.fetching
            || self
                .icons
                .chosen
                .get(self.icons.at)
                .is_none_or(|c| c.url != *url)
        {
            return;
        }
        if let Some((side, icon)) = icon {
            let cost = match side {
                0 => 1.0,
                side => cost(side as f32, self.icon_size()),
            };
            if self.icons.best.as_ref().is_none_or(|b| cost < b.0) {
                self.icons.best = Some((cost, icon));
            }
        }
        self.icons.at += 1;
        self.want_icon();
    }
}

/// The icon at `url` in the size kept, with the larger side it has (0: any,
/// it is a vector image). Not an entry of the page's resource timing.
pub(crate) fn fetch(cx: &FetchCx, url: &Url) -> Option<(u32, SiteIcon)> {
    let mut request = Request::from_client(url.clone(), Destination::Image, &cx.client);
    request.cache = cx.cache;
    // (No service worker hears of it.)
    request.sandboxed = true;
    let response = cx.fetcher.fetch(&request).ok()?;
    if !response.is_success() || response.body.is_empty() {
        return None;
    }
    let image = cx
        .decoder
        .decode(&response.body, response.content_type())
        .ok()?;
    shrink(&Arc::new(image))
}

/// `image` with its larger side at most [`KEPT`].
fn shrink(image: &ImageRef) -> Option<(u32, SiteIcon)> {
    if let Some(vector) = &image.vector {
        let pixels = vector.render(KEPT, KEPT)?;
        return Some((0, SiteIcon::new(KEPT, KEPT, pixels)?));
    }
    let (w, h) = (image.width, image.height);
    let side = w.max(h);
    if side == 0 || w.min(h) == 0 {
        return None;
    }
    if side <= KEPT {
        return Some((side, SiteIcon::new(w, h, image.pixels.clone())?));
    }
    let to = |n: u32| (n * KEPT / side).max(1);
    let (tw, th) = (to(w), to(h));
    let mut pixels = Vec::with_capacity((tw * th * 4) as usize);
    // The mean of the pixels each one covers.
    for y in 0..th {
        let rows = y * h / th..((y + 1) * h).div_ceil(th);
        for x in 0..tw {
            let columns = x * w / tw..((x + 1) * w).div_ceil(tw);
            let mut sum = [0u64; 4];
            for row in rows.clone() {
                let from = (row * w + columns.start) as usize * 4;
                let to = (row * w + columns.end) as usize * 4;
                for p in image.pixels.get(from..to)?.chunks_exact(4) {
                    for (s, c) in sum.iter_mut().zip(p) {
                        *s += u64::from(*c);
                    }
                }
            }
            let count = (rows.len() * columns.len()) as u64;
            pixels.extend(sum.map(|s| ((s + count / 2) / count) as u8));
        }
    }
    Some((side, SiteIcon::new(tw, th, pixels)?))
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::{Attribute, Document};
    use lumen_common::image::DecodedImage;

    use super::*;

    /// Measured in Chrome 159 at 125 % (20 px wanted).
    #[test]
    fn declared_sizes_rank_as_in_chrome() {
        let link = |sizes: &str| {
            let mut doc = Document::new(Url::parse("https://a.test/").unwrap());
            let el = doc.create_element("link", vec![Attribute::new("sizes", sizes)]);
            declared_cost(doc.element(el).unwrap(), 20.0)
        };
        assert!(link("32x32") < link("16x16"));
        assert!(link("16x16") < link("48x48"));
        assert!(link("48x48") < link("192x192"));
        assert!(link("") < link("32x32"));
        assert_eq!(link("any"), link(""));
        assert_eq!(link("16x16 32X32"), link("32x32"));
    }

    #[test]
    fn large_icons_shrink_to_their_mean() {
        let mut pixels = Vec::new();
        for i in 0..64 * 32 {
            pixels.extend([if i % 2 == 0 { 255 } else { 0 }, 0, 0, 255]);
        }
        let image = Arc::new(DecodedImage::raster(64, 32, pixels));
        let (side, icon) = shrink(&image).unwrap();
        assert_eq!((side, icon.width, icon.height), (64, 32, 16));
        assert_eq!(icon.pixels[..4], [128, 0, 0, 255]);
    }
}
