//! Page layout math of the PDF viewer (Chrome's PDF viewer measured at
//! 1280×724: 56 px toolbar, pages stacked and centred, page insets of 3 px
//! above, 7 px below and 5 px beside each page plus a 4 px separator, all
//! scaled by the zoom) and the document title from the PDF's Info
//! dictionary.

use lumen_common::geom::{Rect, Size};

/// Height of the viewer toolbar, CSS px.
pub(crate) const TOOLBAR: f32 = 56.0;
/// Space above a page (at zoom 1).
pub(crate) const INSET_TOP: f32 = 3.0;
/// Space below a page, before the separator (at zoom 1).
pub(crate) const INSET_BOTTOM: f32 = 7.0;
/// Space left and right of the widest page (at zoom 1).
pub(crate) const INSET_SIDE: f32 = 5.0;
/// Gap between one page's bottom inset and the next page's top inset.
pub(crate) const SEPARATOR: f32 = 4.0;
/// Half the gap between the pages of a spread (at zoom 1).
pub(crate) const SPINE: f32 = 1.0;
/// The sidebar and its border.
pub(crate) const SIDEBAR: f32 = 301.0;
/// The scrollbar Chrome leaves out of fit-to-width.
const SCROLLBAR: f32 = 15.0;

/// Chrome's PDF zoom levels (Ctrl+=/Ctrl+-, the toolbar buttons).
pub(crate) const ZOOM_LEVELS: [f32; 17] = [
    0.25, 0.333, 0.5, 0.666, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];
pub(crate) const MIN_ZOOM: f32 = 0.25;
pub(crate) const MAX_ZOOM: f32 = 5.0;

/// How the zoom follows the viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// The initial zoom: the widest page fits the width, at most 100 %.
    Auto,
    /// The widest page fills the width.
    Width,
    /// The current page fits the viewport below the toolbar.
    Page,
    /// Its height does (presentation mode).
    Height,
    /// A zoom the user chose.
    Fixed,
}

/// `size` turned by `rotation` degrees (a multiple of 90).
pub(crate) fn rotated(size: Size, rotation: u16) -> Size {
    if rotation % 180 == 90 {
        Size::new(size.height, size.width)
    } else {
        size
    }
}

/// How the pages are arranged, and what the viewer's own parts take of the
/// viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Arrangement {
    pub rotation: u16,
    /// Two pages side by side.
    pub spreads: bool,
    /// Height of the toolbar and width of the sidebar, if they show.
    pub top: f32,
    pub left: f32,
}

impl Arrangement {
    /// The viewport without the viewer's parts.
    pub fn area(&self, viewport: Size) -> Size {
        Size::new(
            (viewport.width - self.left).max(1.0),
            (viewport.height - self.top).max(1.0),
        )
    }

    /// The pages next to `page`, itself included.
    pub fn spread(&self, page: usize) -> std::ops::Range<usize> {
        if self.spreads {
            page / 2 * 2..page / 2 * 2 + 2
        } else {
            page..page + 1
        }
    }

    /// Width of the pages and the space beside them (at zoom 1).
    fn width(&self, sizes: &[Size]) -> f32 {
        let widest = sizes
            .iter()
            .map(|&s| rotated(s, self.rotation).width)
            .fold(0.0, f32::max);
        if self.spreads {
            2.0 * (widest + INSET_SIDE + SPINE)
        } else {
            widest + 2.0 * INSET_SIDE
        }
    }
}

/// Where every page goes at a zoom, and the document size.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Layout {
    /// Each page's rect (document px).
    pub pages: Vec<Rect>,
    pub size: Size,
}

/// The layout at `zoom` for a viewport `width` CSS px wide.
pub(crate) fn layout(sizes: &[Size], how: &Arrangement, zoom: f32, width: f32) -> Layout {
    let doc_width = how.width(sizes) * zoom;
    let middle = how.left + (width - how.left).max(doc_width) / 2.0;
    let mut y = how.top;
    let mut pages = Vec::with_capacity(sizes.len());
    let separator = if how.spreads { 0.0 } else { SEPARATOR };
    for row in sizes.chunks(if how.spreads { 2 } else { 1 }) {
        y += INSET_TOP * zoom;
        let mut height = 0.0f32;
        for (i, &s) in row.iter().enumerate() {
            let s = rotated(s, how.rotation);
            let (w, h) = (s.width * zoom, s.height * zoom);
            let x = match (how.spreads, i) {
                (false, _) => middle - w / 2.0,
                (true, 0) => middle - SPINE * zoom - w,
                (true, _) => middle + SPINE * zoom,
            };
            pages.push(Rect::new(x, y, w, h));
            height = height.max(h);
        }
        y += height + (INSET_BOTTOM + separator) * zoom;
    }
    // The last page ends with its bottom inset, not a separator.
    let height = y - separator * zoom;
    Layout {
        pages,
        size: Size::new(how.left + doc_width, height),
    }
}

/// The zoom `fit` gives for `viewport` (`Fixed` keeps `current_zoom`);
/// `page` is the current page (fit to page).
pub(crate) fn fit_zoom(
    fit: Fit,
    sizes: &[Size],
    how: &Arrangement,
    viewport: Size,
    page: usize,
    current_zoom: f32,
) -> f32 {
    let area = how.area(viewport);
    let across = (area.width - SCROLLBAR).max(1.0);
    let width_zoom = across / how.width(sizes);
    // The tallest page of the spread.
    let shown = sizes.get(how.spread(page)).or(sizes.get(page..));
    let shown = shown.unwrap_or_default();
    let tallest = shown
        .iter()
        .map(|&s| rotated(s, how.rotation).height)
        .fold(0.0, f32::max);
    let height_zoom = area.height / (tallest + INSET_TOP + INSET_BOTTOM);
    let zoom = match fit {
        Fit::Fixed => current_zoom,
        Fit::Auto => width_zoom.min(1.0),
        Fit::Width => width_zoom,
        Fit::Page if how.spreads => width_zoom.min(height_zoom),
        Fit::Page => {
            let s = rotated(sizes.get(page).copied().unwrap_or_default(), how.rotation);
            (across / (s.width + 2.0 * INSET_SIDE)).min(height_zoom)
        }
        Fit::Height => height_zoom,
    };
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// The next zoom level above (`zoom_in`) or below `zoom`, clamped.
pub(crate) fn step_zoom(zoom: f32, zoom_in: bool) -> f32 {
    const EPS: f32 = 0.001;
    if zoom_in {
        ZOOM_LEVELS
            .iter()
            .copied()
            .find(|&z| z > zoom + EPS)
            .unwrap_or(MAX_ZOOM)
    } else {
        ZOOM_LEVELS
            .iter()
            .rev()
            .copied()
            .find(|&z| z < zoom - EPS)
            .unwrap_or(MIN_ZOOM)
    }
}

/// The zoom as the toolbar shows it.
pub(crate) fn zoom_label(zoom: f32) -> String {
    format!("{}%", (zoom * 100.0).round() as i32)
}

/// A typed zoom (`150`, `150%`, `75.5 %`) as a factor, clamped; `None` if
/// it is no number.
pub(crate) fn parse_zoom(text: &str) -> Option<f32> {
    let n: f32 = text.trim().trim_end_matches('%').trim().parse().ok()?;
    (n.is_finite() && n > 0.0).then(|| (n / 100.0).clamp(MIN_ZOOM, MAX_ZOOM))
}

/// The page showing the most of itself between the toolbar (`bar` high) and
/// the viewport's bottom at document scroll `top` (the first on ties).
pub(crate) fn most_visible(layout: &Layout, top: f32, bar: f32, viewport_height: f32) -> usize {
    let (lo, hi) = (top + bar, top + viewport_height);
    let mut best = (0, 0.0);
    for (i, r) in layout.pages.iter().enumerate() {
        if r.y > hi {
            break;
        }
        let shown = (r.max_y().min(hi) - r.y.max(lo)).max(0.0);
        if shown > best.1 + 0.01 {
            best = (i, shown);
        }
    }
    best.0
}

/// The document scroll offset that puts page `index`'s top inset right
/// below the toolbar.
pub(crate) fn page_top(layout: &Layout, index: usize, zoom: f32, bar: f32) -> f32 {
    layout
        .pages
        .get(index)
        .map_or(0.0, |r| (r.y - INSET_TOP * zoom - bar).max(0.0))
}

/// The pixel size the rasterizer renders a vector image drawn over
/// `width × height` device px at (lumen-paint's `fit_vector_size`): rounded,
/// at least 1×1, scaled down uniformly to `limit` pixels.
pub(crate) fn device_size(width: f32, height: f32, limit: u64) -> Option<(u32, u32)> {
    if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
        return None;
    }
    let fit = (limit as f32 / (width * height)).sqrt().min(1.0);
    let dim = |v: f32| {
        let scaled = if fit < 1.0 {
            (v * fit).floor()
        } else {
            v.round()
        };
        scaled.clamp(1.0, 65_535.0) as u32
    };
    let (w, h) = (dim(width), dim(height));
    (u64::from(w) * u64::from(h) <= limit).then_some((w, h))
}

/// The `/Title` of the PDF's document information dictionary (the trailer's
/// `/Info` object, when it is not inside a compressed object stream).
pub(crate) fn info_title(bytes: &[u8]) -> Option<String> {
    // Encrypted titles come with the overview, as others do for sure.
    if rfind(bytes, b"/Encrypt").is_some() {
        return None;
    }
    let info = rfind(bytes, b"/Info")?;
    let refs = &bytes[info + 5..bytes.len().min(info + 40)];
    let text = std::str::from_utf8(refs.get(..refs.iter().position(|&b| b == b'R')?)?).ok()?;
    let mut parts = text.split_ascii_whitespace();
    let (num, gen_) = (parts.next()?, parts.next()?);
    if !num.bytes().all(|b| b.is_ascii_digit()) || !gen_.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // The last definition wins (incremental updates append new versions);
    // a whole object number, not the tail of `11 0 obj` for `1 0 obj`.
    let header = format!("{num} {gen_} obj");
    let start = bytes
        .windows(header.len())
        .enumerate()
        .rev()
        .find(|&(i, w)| w == header.as_bytes() && (i == 0 || !bytes[i - 1].is_ascii_digit()))
        .map(|(i, _)| i + header.len())?;
    let body = &bytes[start..];
    let body = &body[..find(body, b"endobj").unwrap_or(body.len())];
    let t = find(body, b"/Title")? + 6;
    let rest = body[t..].trim_ascii_start();
    let raw = match rest.first()? {
        b'(' => literal_string(&rest[1..])?,
        b'<' => hex_string(&rest[1..])?,
        _ => return None,
    };
    let title = decode_text_string(&raw);
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// A PDF literal string's bytes up to its closing parenthesis (nested
/// parentheses and backslash escapes).
fn literal_string(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        i += 1;
        match c {
            b'\\' => {
                let e = *s.get(i)?;
                i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'0'..=b'7' => {
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            match s.get(i) {
                                Some(&d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(v as u8);
                    }
                    b'\r' | b'\n' => {}
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(c);
            }
            b')' if depth == 0 => return Some(out),
            b')' => {
                depth -= 1;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    None
}

fn hex_string(s: &[u8]) -> Option<Vec<u8>> {
    let end = s.iter().position(|&b| b == b'>')?;
    let digits: Vec<u8> = s[..end]
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|&b| (b as char).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    Some(
        digits
            .chunks(2)
            .map(|p| p[0] << 4 | p.get(1).copied().unwrap_or(0))
            .collect(),
    )
}

/// A PDF text string: UTF-16BE with a BOM, UTF-8 with a BOM, else
/// PDFDocEncoding (Latin-1 for the printable range).
fn decode_text_string(raw: &[u8]) -> String {
    if let Some(utf16) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = utf16
            .chunks_exact(2)
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(utf8) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(utf8).into_owned();
    }
    raw.iter().map(|&b| b as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Arrangement = Arrangement {
        rotation: 0,
        spreads: false,
        top: TOOLBAR,
        left: 0.0,
    };

    const LETTER: Size = Size::new(816.0, 1056.0);
    const A4_LANDSCAPE: Size = Size::new(1122.67, 793.33);

    #[test]
    fn pages_stack_with_chromes_insets() {
        // Chrome at 1280 px, 100 %: the Letter page spans x 232..1048, its
        // top 3 px below the 56 px toolbar, the next page 14 px lower.
        let l = layout(&[LETTER, LETTER], &PLAIN, 1.0, 1280.0);
        assert_eq!(l.pages[0], Rect::new(232.0, 59.0, 816.0, 1056.0));
        assert_eq!(l.pages[1].y - l.pages[0].max_y(), 14.0);
        assert_eq!(l.size, Size::new(826.0, 59.0 + 1056.0 * 2.0 + 14.0 + 7.0));
        // Insets scale with the zoom; narrower pages centre on the widest.
        let l = layout(&[LETTER, A4_LANDSCAPE], &PLAIN, 0.5, 400.0);
        assert_eq!(l.pages[0].y, 56.0 + 1.5);
        assert_eq!(l.size.width, (1122.67 + 10.0) * 0.5);
        let span = l.size.width;
        assert!((l.pages[0].x - (span - 408.0) / 2.0).abs() < 0.01);
        assert!((l.pages[1].x - 2.5).abs() < 0.01);
        // A quarter turn swaps every page's sides.
        let l = layout(
            &[LETTER],
            &Arrangement {
                rotation: 90,
                ..PLAIN
            },
            1.0,
            1280.0,
        );
        assert_eq!(l.pages[0].size(), Size::new(1056.0, 816.0));
    }

    #[test]
    fn spreads_and_the_sidebar_make_room() {
        // Chrome at 1500 px with its sidebar, 50 %: page 1 spans x
        // 492..899, page 2 starts at 901, the next row is 5 px lower.
        let how = Arrangement {
            spreads: true,
            left: SIDEBAR,
            ..PLAIN
        };
        let sizes = [LETTER, LETTER, LETTER, A4_LANDSCAPE, LETTER];
        let l = layout(&sizes, &how, 0.5, 1500.0);
        assert!((l.pages[0].x - 492.0).abs() < 1.0 && (l.pages[0].max_x() - 900.0).abs() < 1.0);
        assert!((l.pages[1].x - 901.0).abs() < 1.0);
        assert_eq!(l.pages[0].y, 57.5);
        assert_eq!(l.pages[2].y, 57.5 + 528.0 + 5.0);
        assert_eq!(l.pages[4].x, l.pages[0].x);
        assert_eq!(l.size.height, l.pages[4].max_y() + 3.5);
        // Fitted, both pages show.
        let v = Size::new(1500.0, 900.0);
        let z = fit_zoom(Fit::Page, &sizes, &how, v, 3, 1.0);
        assert!((0.52..0.54).contains(&z), "{z}");
        // One page beside the sidebar: x 382..1198 at 1280 px.
        let how = Arrangement {
            left: SIDEBAR,
            ..PLAIN
        };
        let l = layout(&[LETTER], &how, 1.0, 1280.0);
        assert_eq!(l.pages[0].x, 382.5);
        // Presenting: the page fills the height.
        let how = Arrangement { top: 0.0, ..PLAIN };
        let z = fit_zoom(
            Fit::Height,
            &[LETTER],
            &how,
            Size::new(1920.0, 1066.0),
            0,
            1.0,
        );
        assert_eq!(z, 1.0);
    }

    #[test]
    fn fitting_follows_the_viewport() {
        let sizes = [LETTER, A4_LANDSCAPE];
        let wide = Size::new(1280.0, 724.0);
        // Auto: 100 % when the widest page fits, else fit to width; Chrome
        // shows this document at 1280 → 100 %, at 700 px → page 1 493.6 px.
        assert_eq!(fit_zoom(Fit::Auto, &[LETTER], &PLAIN, wide, 0, 3.0), 1.0);
        let z = fit_zoom(Fit::Auto, &sizes, &PLAIN, Size::new(700.0, 724.0), 0, 1.0);
        assert!((816.0 * z - 493.6).abs() < 0.5, "{z}");
        // Width ignores the 100 % cap; page fits the height below the bar.
        let z = fit_zoom(Fit::Width, &[LETTER], &PLAIN, wide, 0, 1.0);
        assert!((z - 1265.0 / 826.0).abs() < 1e-4);
        let z = fit_zoom(Fit::Page, &[LETTER], &PLAIN, wide, 0, 1.0);
        assert!((z - 668.0 / 1066.0).abs() < 1e-4);
        assert_eq!(fit_zoom(Fit::Fixed, &sizes, &PLAIN, wide, 0, 2.5), 2.5);
        assert_eq!(
            fit_zoom(Fit::Width, &[LETTER], &PLAIN, Size::new(20.0, 10.0), 0, 1.0),
            MIN_ZOOM
        );
    }

    #[test]
    fn zoom_steps_labels_and_input() {
        assert_eq!(step_zoom(1.0, true), 1.1);
        assert_eq!(step_zoom(1.0, false), 0.9);
        assert_eq!(step_zoom(0.6, true), 0.666);
        assert_eq!(step_zoom(0.6, false), 0.5);
        assert_eq!(step_zoom(5.0, true), 5.0);
        assert_eq!(step_zoom(0.25, false), 0.25);
        assert_eq!(zoom_label(1.0), "100%");
        assert_eq!(zoom_label(0.333), "33%");
        assert_eq!(parse_zoom(" 150 % "), Some(1.5));
        assert_eq!(parse_zoom("9000"), Some(5.0));
        assert_eq!(parse_zoom("abc"), None);
    }

    #[test]
    fn current_page_and_page_tops() {
        let l = layout(&[LETTER; 3], &PLAIN, 1.0, 1280.0);
        // At the top page 1 fills the viewport.
        assert_eq!(most_visible(&l, 0.0, TOOLBAR, 724.0), 0);
        // Scrolled so page 2 starts a third of the way down: page 2 shows more.
        let top = l.pages[1].y - 56.0 - 200.0;
        assert_eq!(most_visible(&l, top, TOOLBAR, 724.0), 1);
        assert_eq!(page_top(&l, 0, 1.0, TOOLBAR), 0.0);
        assert_eq!(page_top(&l, 2, 1.0, TOOLBAR), l.pages[2].y - 3.0 - 56.0);
        assert_eq!(
            most_visible(&l, page_top(&l, 2, 1.0, TOOLBAR), TOOLBAR, 724.0),
            2
        );
    }

    #[test]
    fn device_sizes_match_the_rasterizer() {
        assert_eq!(device_size(816.0, 1056.0, 1 << 30), Some((816, 1056)));
        assert_eq!(device_size(1020.4, 1319.5, 1 << 30), Some((1020, 1320)));
        let (w, h) = device_size(4000.0, 4000.0, 4_000_000).unwrap();
        assert!(u64::from(w) * u64::from(h) <= 4_000_000 && w == h && w >= 1999);
        assert_eq!(device_size(0.0, 10.0, 100), None);
    }

    #[test]
    fn titles_come_from_the_info_dictionary() {
        let pdf = b"%PDF-1.4\n1 0 obj << /Title (Outline item) >> endobj\n\
            11 0 obj << /Title (Not this) >> endobj\n\
            1 0 obj\n<< /Producer (x) /Title (Annual \\(draft\\)  report\\051) >>\nendobj\n\
            trailer << /Root 2 0 R /Info 1 0 R >>";
        // The last definition of the trailer's object (not `11 0 obj`),
        // escapes decoded, white space collapsed.
        assert_eq!(info_title(pdf).as_deref(), Some("Annual (draft) report)"));
        let pdf = b"%PDF-1.7\n7 0 obj<</Title<FEFF00480069>>>endobj\ntrailer<</Info 7 0 R>>";
        assert_eq!(info_title(pdf).as_deref(), Some("Hi"));
        let pdf = b"%PDF-1.7\n7 0 obj<</Title()>>endobj\ntrailer<</Info 7 0 R>>";
        assert_eq!(info_title(pdf), None);
        assert_eq!(info_title(b"%PDF-1.7 no info"), None);
    }
}
