//! Form controls (phase 3, PLAN.md §9.2 "Rendering").
//!
//! `<input>` (except `hidden`, and `image` with a decoded image, which stays
//! a replaced image), `<textarea>` and `<select>` become atomic,
//! replaced-like [`BoxKind::Control`] boxes:
//!
//! * **Sizing**: a natural content size from `size`/`cols`/`rows` × the
//!   font's average character width, the line height, the widest option
//!   label (+ the drop-down arrow area), the button label, 13 px squares for
//!   checkboxes/radios and 129×16 for ranges; CSS `width`/`height` override
//!   it (replaced sizing without a natural aspect ratio).
//! * **Inner text** (value, `::placeholder`, `•` per grapheme for passwords,
//!   button/select labels) lives in an anonymous inline formatting context
//!   box that is *not* a taffy child: [`layout_inner`] lays it out after the
//!   main pass with the control's final content width (`white-space: pre`
//!   for single-line controls, `pre-wrap` for textareas). Its text runs
//!   carry the control element as `node` and value byte offsets.
//! * **Focused text control**: the selection splits the value into runs
//!   with the `::selection` text color; emission computes caret stops per
//!   visual line, the used scroll offset keeping the selection focus
//!   visible, highlight boxes and [`lumen_common::layout::TextControlGeometry`].
//! * **List boxes** (`multiple` or `size > 1`): option rows shaped here,
//!   emitted as option boxes (checked ones highlighted) with their labels.
//!
//! Everything is per-layout scratch data dropped with the box tree.

use std::borrow::Cow;
use std::sync::Arc;

use lumen_common::datetime::{self, DateKind};
use lumen_common::display::Icon;
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId as DomId};
use lumen_common::forms::{InputType, TextSelection};
use lumen_common::geom::{Edges, Point, Size};
use lumen_common::layout::{BarFill, CaretLine, SCROLLBAR_WIDTH, Widget};
use lumen_common::style::{
    Appearance, BorderStyle, Color, ColorScheme, ComputedStyle, Direction, Display, FontWeight,
    LengthPercentage, LengthPercentageAuto, LineHeight, Overflow, PseudoElement, ScrollbarWidth,
    StyleMap, TextAlign, Visibility, WhiteSpace,
};
use lumen_common::text::{ControlCharWidths, FontDescriptor, ShapedText, TextSystem};
use taffy::{AvailableSpace, LayoutPartialTree, NodeId, ResolveOrZero, RunMode};
use unicode_segmentation::UnicodeSegmentation;

use crate::convert;
use crate::inline::{self, FontInfo, InlineContent, Item, PieceKind, TextRun};
use crate::inline_build::{RunBuilder, font_info};
use crate::tree::{BoxKind, BoxNode, BoxTree, TaffyInput, replaced_size};

/// Caret width kept inside the visible area when scrolling a text control.
pub(crate) const CARET_WIDTH: f32 = 1.0;
/// Inline padding of list-box option rows.
const ROW_PADDING: f32 = 2.0;
/// The same of those in a group.
const GROUP_PADDING: f32 = 20.0;
/// Natural size of checkboxes and radio buttons.
const CHECK_SIZE: f32 = 13.0;
/// Natural size of range inputs.
pub(crate) const RANGE_SIZE: (f32, f32) = (129.0, 16.0);
/// Width and height of the browser's own slider thumb.
pub(crate) const SLIDER_THUMB: f32 = 16.0;

/// What kind of control an element renders as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlKind {
    /// Single-line text field (every text-entry `<input>` type).
    Text {
        password: bool,
    },
    TextArea,
    /// `submit`, `reset`, `button`, or `image` without a decoded image.
    Button(InputType),
    File,
    Checkbox,
    Radio,
    Range,
    /// `<select>` with display size 1.
    Dropdown,
    /// `<select multiple>` or `size > 1`.
    ListBox,
    /// `date`/`month`/`week`/`time`/`datetime-local`: Chrome's segmented
    /// editor and picker indicator.
    DateTime(DateKind),
    /// `<input type=color>`: Chrome's swatch button.
    Color,
    /// `<progress>` and `<meter>` with the native look.
    Bar,
}

impl ControlKind {
    /// What the automatic minimum size of the control as a flex item is at
    /// most, as in Chromium: a percentage counts as zero, and those that
    /// scroll have none.
    pub fn automatic_minimum(self, style: &ComputedStyle) -> taffy::Size<Option<f32>> {
        match self {
            ControlKind::TextArea | ControlKind::ListBox | ControlKind::Color => taffy::Size {
                width: Some(0.0),
                height: Some(0.0),
            },
            ControlKind::Text { .. }
            | ControlKind::File
            | ControlKind::Range
            | ControlKind::Dropdown => taffy::Size {
                width: match style.width {
                    w @ (LengthPercentageAuto::Percent(_) | LengthPercentageAuto::Calc(_)) => {
                        w.resolve(0.0)
                    }
                    _ => None,
                },
                height: None,
            },
            _ => taffy::Size::NONE,
        }
    }
}

/// The control kind of element `id`, or `None` if it is no control box.
pub(crate) fn control_kind(e: &ElementData, style: &ComputedStyle) -> Option<ControlKind> {
    if e.namespace != Namespace::Html {
        return None;
    }
    match e.name.as_str() {
        "textarea" => Some(ControlKind::TextArea),
        "select" => Some(if is_list_box(e) {
            ControlKind::ListBox
        } else {
            ControlKind::Dropdown
        }),
        "input" => {
            let t = InputType::parse(e.attr("type"));
            Some(match t {
                InputType::Hidden | InputType::Image => return None,
                InputType::Checkbox => ControlKind::Checkbox,
                InputType::Radio => ControlKind::Radio,
                InputType::Range => ControlKind::Range,
                InputType::File => ControlKind::File,
                InputType::Submit | InputType::Reset | InputType::Button => ControlKind::Button(t),
                InputType::Color => ControlKind::Color,
                _ if DateKind::of(t).is_some() => {
                    ControlKind::DateTime(DateKind::of(t).unwrap_or(DateKind::Date))
                }
                _ => ControlKind::Text {
                    password: t == InputType::Password,
                },
            })
        }
        "progress" | "meter" if style.native_frame => Some(ControlKind::Bar),
        _ => None,
    }
}

/// How much higher the marks of its `list` make a range.
const RANGE_TICKS: f32 = 6.0;

/// How far and how a `<progress>` or `<meter>` is filled.
pub(crate) fn bar(e: &ElementData) -> (f32, f32, BarFill) {
    let num = |name: &str| {
        e.attr(name)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    if e.is("progress") {
        let max = num("max").filter(|m| *m > 0.0).unwrap_or(1.0);
        return match num("value") {
            Some(v) => (0.0, (v / max).clamp(0.0, 1.0) as f32, BarFill::Accent),
            // (It only says that something goes on.)
            None => (0.0, 0.0, BarFill::Busy),
        };
    }
    let min = num("min").unwrap_or(0.0);
    let max = num("max").unwrap_or(1.0).max(min);
    let value = num("value").unwrap_or(0.0).clamp(min, max);
    let low = num("low").unwrap_or(min).clamp(min, max);
    let high = num("high").unwrap_or(max).clamp(low, max);
    let best = num("optimum").unwrap_or((min + max) / 2.0).clamp(min, max);
    let inside = (low..=high).contains(&value);
    let fill = match () {
        () if (low..=high).contains(&best) => match inside {
            true => BarFill::Good,
            false => BarFill::Fair,
        },
        // The best is at one end: the value there, between, or at the other.
        () if best < low && value <= low || best > high && value >= high => BarFill::Good,
        () if inside => BarFill::Fair,
        () => BarFill::Poor,
    };
    let to = if max > min {
        (value - min) / (max - min)
    } else {
        0.0
    };
    (0.0, to as f32, fill)
}

/// HTML "rules for parsing non-negative integers" (leading digits).
fn parse_uint(v: Option<&str>) -> Option<u32> {
    let v = v?.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let digits = v.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    Some(v[..digits].parse::<u32>().unwrap_or(u32::MAX))
}

fn is_list_box(e: &ElementData) -> bool {
    e.has_attr("multiple") || parse_uint(e.attr("size")).is_some_and(|s| s > 1)
}

/// Rows shown by a list box (`size`, default 4 for `multiple`, else 1).
fn list_box_rows(e: &ElementData) -> u32 {
    match parse_uint(e.attr("size")) {
        Some(n) if n > 0 => n.min(10_000),
        _ if e.has_attr("multiple") => 4,
        _ => 1,
    }
}

/// Text-control character widths per font, measured once per layout
/// (bounded: at most 16 fonts, oldest dropped).
#[derive(Default)]
pub(crate) struct AvgCharCache(Vec<(FontDescriptor, ControlCharWidths)>);

impl AvgCharCache {
    const LIMIT: usize = 16;

    fn get(&mut self, text: &dyn TextSystem, font: &FontDescriptor) -> ControlCharWidths {
        if let Some(&(_, w)) = self.0.iter().find(|(f, _)| f == font) {
            return w;
        }
        let w = text.control_char_widths(font);
        if self.0.len() >= Self::LIMIT {
            self.0.remove(0);
        }
        self.0.push((font.clone(), w));
        w
    }
}

/// A control box's layout data.
#[derive(Debug)]
pub(crate) struct ControlBox {
    pub widget: Widget,
    /// The element's state flags, copied into the fragment for paint.
    pub state: ElementState,
    /// Natural content-box size.
    pub natural: (f32, f32),
    /// Anonymous inline formatting context with the inner text (laid out by
    /// [`layout_inner`], not a taffy child).
    pub inner: Option<NodeId>,
    /// Center the inner text vertically in the content box (single-line
    /// controls).
    pub center: bool,
    /// Space at the inline end of the content box kept free of text (the
    /// drop-down arrow).
    pub end_reserve: f32,
    /// Space at the inline start kept free of text (Chrome's menu-list
    /// internal padding).
    pub start_reserve: f32,
    /// Font of the inner text (empty lines, baseline).
    pub strut: FontInfo,
    pub rtl: bool,
    pub align: TextAlign,
    /// Stored scroll offset (`ControlState::scroll`).
    pub scroll: Point,
    /// Text controls only.
    pub text: Option<Box<TextEdit>>,
    /// List boxes only.
    pub list: Option<Box<ListBox>>,
    /// Whether the box has a text baseline.
    pub baseline: bool,
    /// Without one: how far the baseline is above the lower border edge
    /// (`None`: it is the bottom margin edge).
    pub lift: Option<f32>,
    /// `field-sizing: content`: the natural size is the inner text's.
    pub fits_text: bool,
    /// Tick marks of a range: fractions of its values.
    pub ticks: Vec<f32>,
}

/// `field-sizing: content`.
pub(crate) fn fits_content(style: &ComputedStyle) -> bool {
    style
        .property_text("field-sizing")
        .is_some_and(|t| &**t == "content")
}

/// Editing data of a text control.
#[derive(Debug)]
pub(crate) struct TextEdit {
    pub element: DomId,
    pub multiline: bool,
    pub value_len: u32,
    /// Value offsets of the line feeds, one per forced break of the inner
    /// text, in order.
    pub newlines: Vec<u32>,
    /// The inner text is the placeholder (the value is empty).
    pub placeholder: bool,
    /// `ControlState::scrolled_at` holds: the caret may be out of sight.
    pub scrolled: bool,
    /// Present for the focused control only.
    pub focus: Option<Focus>,
}

/// Selection of the focused text control.
#[derive(Debug)]
pub(crate) struct Focus {
    /// Clamped to the value, on `char` boundaries.
    pub selection: TextSelection,
    /// Style of the highlight boxes (non-collapsed selections only).
    pub highlight: Option<Arc<ComputedStyle>>,
}

/// Rows of a list-box `<select>`.
#[derive(Debug)]
pub(crate) struct ListBox {
    pub rows: Vec<Row>,
    pub row_height: f32,
}

/// One option (or optgroup label) row of a list box.
#[derive(Debug)]
pub(crate) struct Row {
    pub dom: DomId,
    pub style: Arc<ComputedStyle>,
    pub shaped: ShapedText,
    /// Inline-start offset of the label in the row.
    pub indent: f32,
}

/// What [`build`] needs from the box-tree builder.
pub(crate) struct Ctx<'a, 'c> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub text: &'a dyn TextSystem,
    pub avg: &'c mut AvgCharCache,
    pub tree: &'c mut BoxTree,
}

// --- colors -------------------------------------------------------------------

/// UA highlight background and text color for the used scheme.
fn highlight_colors(scheme: ColorScheme) -> (Color, Color) {
    match scheme {
        ColorScheme::Light => (Color::rgb(0x00, 0x78, 0xD7), Color::WHITE),
        ColorScheme::Dark => (Color::rgb(0x99, 0xC8, 0xFF), Color::BLACK),
    }
}

/// `ButtonFace`, `ButtonBorder`, `ButtonText`.
fn button_colors(scheme: ColorScheme) -> (Color, Color, Color) {
    match scheme {
        ColorScheme::Light => (
            Color::rgb(0xF0, 0xF0, 0xF0),
            Color::rgb(0x76, 0x76, 0x76),
            Color::BLACK,
        ),
        ColorScheme::Dark => (
            Color::rgb(0x6B, 0x6B, 0x6B),
            Color::rgb(0x6B, 0x6B, 0x6B),
            Color::WHITE,
        ),
    }
}

fn placeholder_color(scheme: ColorScheme) -> Color {
    match scheme {
        ColorScheme::Light => Color::rgb(0x75, 0x75, 0x75),
        ColorScheme::Dark => Color::rgb(0x8E, 0x8E, 0x8E),
    }
}

// --- building -----------------------------------------------------------------

/// Style of the inner text: inherits from the control, with `white_space`.
fn inner_style(style: &ComputedStyle, ws: WhiteSpace) -> Arc<ComputedStyle> {
    Arc::new(ComputedStyle {
        white_space: ws,
        ..ComputedStyle::inherit_from(style)
    })
}

/// Remove CR/LF (single-line controls never show line breaks).
fn strip_newlines(s: &str) -> Cow<'_, str> {
    if s.contains(['\r', '\n']) {
        Cow::Owned(s.replace(['\r', '\n'], ""))
    } else {
        Cow::Borrowed(s)
    }
}

/// Largest `char` boundary of `s` that is `<= i`.
fn floor_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// HTML "strip and collapse ASCII whitespace".
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s
        .split(|c: char| c.is_ascii_whitespace())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// An `<option>`'s label: its `label` attribute or its collapsed text.
fn option_label(doc: &Document, opt: DomId) -> String {
    match doc
        .element(opt)
        .and_then(|e| e.attr("label"))
        .filter(|l| !l.is_empty())
    {
        Some(l) => l.to_owned(),
        None => collapse_whitespace(&doc.text_content(opt)),
    }
}

/// A list entry of a `<select>`: `(element, is_optgroup, inside_optgroup)`.
fn select_items(doc: &Document, select: DomId) -> Vec<(DomId, bool, bool)> {
    let is = |id: DomId, name: &str| {
        doc.element(id)
            .is_some_and(|e| e.namespace == Namespace::Html && e.is(name))
    };
    let mut out = Vec::new();
    for c in doc.children(select) {
        if is(c, "option") {
            out.push((c, false, false));
        } else if is(c, "optgroup") {
            out.push((c, true, false));
            for g in doc.children(c) {
                if is(g, "option") {
                    out.push((g, false, true));
                }
            }
        }
    }
    out
}

/// File input button: border reserved for the native frame, padding
/// (inline, block) and the gap before the label (Chrome's).
const FILE_BUTTON_BORDER: f32 = 2.0;
const FILE_BUTTON_PADDING: (f32, f32) = (6.0, 1.0);
const FILE_BUTTON_GAP: f32 = 4.0;
/// Chrome's file input intrinsic width in "0" advances.
const FILE_WIDTH_CHARS: f32 = 34.0;
const NO_FILE_LABEL: &str = "No file chosen";

/// `text` shortened in the middle with `…` to fit `max` px (Chrome's file
/// input label); unchanged when it fits.
fn center_truncate<'a>(text: &'a str, max: f32, width: &dyn Fn(&str) -> f32) -> Cow<'a, str> {
    if width(text) <= max {
        return Cow::Borrowed(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let shortened = |keep: usize| -> String {
        let head = keep.saturating_sub(1) / 2;
        let tail = keep - head;
        chars[..head]
            .iter()
            .chain(std::iter::once(&'…'))
            .chain(&chars[chars.len() - tail..])
            .collect()
    };
    // The most characters that still fit (binary search; at least none).
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&shortened(mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Cow::Owned(shortened(lo))
}

/// Natural inline size of single-line content (sum of runs and box edges).
fn line_width(ic: &InlineContent) -> f32 {
    let lpa = |v: LengthPercentageAuto| v.resolve(0.0).unwrap_or(0.0);
    let lp = |v: LengthPercentage| v.resolve(0.0);
    ic.items
        .iter()
        .map(|it| match *it {
            Item::Text(r) => ic.texts[r as usize].prefix.last().copied().unwrap_or(0.0),
            Item::Start(b) => {
                let s = &ic.boxes[b as usize].style;
                lpa(s.margin.left)
                    + lpa(s.margin.right)
                    + s.border_width.left
                    + s.border_width.right
                    + lp(s.padding.left)
                    + lp(s.padding.right)
            }
            _ => 0.0,
        })
        .sum()
}

fn finite(v: Option<&str>) -> Option<f32> {
    v.and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

/// The least and the greatest value of an `<input type=range>`.
fn slider_limits(e: &ElementData) -> (f32, f32) {
    let min = finite(e.attr("min")).unwrap_or(0.0);
    (min, finite(e.attr("max")).unwrap_or(100.0).max(min))
}

/// Where the thumb of an `<input type=range>` is on its way.
pub(crate) fn slider_fraction(doc: &Document, id: DomId, e: &ElementData) -> f32 {
    let (min, max) = slider_limits(e);
    let stored = doc.control(id).and_then(|s| s.value.as_deref());
    let value = finite(stored.or(e.attr("value")))
        .unwrap_or(min + (max - min) / 2.0)
        .clamp(min, max);
    if max > min {
        (value - min) / (max - min)
    } else {
        0.0
    }
}

/// The color of the browser's own slider thumb.
pub(crate) fn slider_accent(doc: &Document, id: DomId, style: &ComputedStyle) -> Color {
    if doc.element_state(id).contains(ElementState::DISABLED) {
        return Color::rgb(0xC5, 0xC5, 0xC5);
    }
    style.accent_color.unwrap_or(match style.color_scheme {
        ColorScheme::Light => Color::rgb(0x00, 0x75, 0xFF),
        ColorScheme::Dark => Color::rgb(0x99, 0xC8, 0xFF),
    })
}

/// Build the control box for element `id` (with taffy style `ts`).
pub(crate) fn build(
    cx: &mut Ctx<'_, '_>,
    id: DomId,
    e: &ElementData,
    style: &Arc<ComputedStyle>,
    kind: ControlKind,
    ts: taffy::Style,
) -> NodeId {
    let doc = cx.doc;
    let state = doc.element_state(id);
    let auto = style.appearance == Appearance::Auto;
    let zoom = style.zoom();
    let strut = font_info(cx.text, style);
    let line = strut.line_height;
    let mut cb = ControlBox {
        widget: Widget::Plain,
        state,
        natural: (0.0, line),
        inner: None,
        center: true,
        end_reserve: 0.0,
        start_reserve: 0.0,
        strut,
        rtl: style.direction == Direction::Rtl,
        align: style.text_align,
        scroll: doc.control(id).map_or(Point::ZERO, |s| s.scroll),
        text: None,
        list: None,
        baseline: true,
        lift: None,
        fits_text: false,
        ticks: Vec::new(),
    };
    let fits = fits_content(style);
    let stored_value = doc.control(id).and_then(|s| s.value.as_deref());
    let mut content: Option<InlineContent> = None;
    match kind {
        ControlKind::Checkbox | ControlKind::Radio => {
            let checked = state.contains(ElementState::CHECKED);
            cb.widget = match (auto, kind) {
                (false, _) => Widget::Plain,
                (true, ControlKind::Checkbox) => Widget::Checkbox {
                    checked,
                    indeterminate: state.contains(ElementState::INDETERMINATE),
                },
                (true, _) => Widget::Radio { checked },
            };
            cb.natural = if auto {
                (CHECK_SIZE * zoom, CHECK_SIZE * zoom)
            } else {
                (0.0, 0.0)
            };
            cb.baseline = false;
            cb.lift = Some(0.0);
        }
        ControlKind::Range => {
            let num = finite;
            let (min, max) = slider_limits(e);
            if auto {
                cb.widget = Widget::Range {
                    fraction: slider_fraction(doc, id, e),
                };
            }
            cb.natural = (RANGE_SIZE.0 * zoom, RANGE_SIZE.1 * zoom);
            if let Some(list) = e.attr("list").and_then(|l| cx.doc.element_by_id(l))
                && auto
            {
                let step = match e.attr("step") {
                    Some(s) if s.trim().eq_ignore_ascii_case("any") => None,
                    s => Some(num(s).filter(|s| *s > 0.0).unwrap_or(1.0)),
                };
                let valid = |v: &f32| {
                    let steps = step.map_or(0.0, |s| (v - min) / s);
                    *v >= min && *v <= max && (steps - steps.round()).abs() < 1e-3
                };
                let options = cx.doc.descendants(list).filter_map(|o| cx.doc.element(o));
                cb.ticks = options
                    .filter(|o| o.is("option") && !o.has_attr("disabled") && max > min)
                    .filter_map(|o| num(o.attr("value")).filter(valid))
                    .map(|v| (v - min) / (max - min))
                    .collect();
                // (Below the track.)
                cb.natural.1 += RANGE_TICKS * zoom;
            }
            cb.baseline = false;
            cb.lift = Some(0.0);
        }
        ControlKind::Bar => {
            let (from, to, fill) = bar(e);
            cb.widget = Widget::Bar { from, to, fill };
            cb.natural = (0.0, 0.0);
            cb.baseline = false;
        }
        ControlKind::Text { password } => {
            content = build_text(cx, id, e, style, &mut cb, false, password);
            if !password {
                datalist_indicator(cx, id, e, style, &mut cb);
            }
        }
        ControlKind::TextArea => {
            cb.center = false;
            // A scroll container: aligned by its bottom margin edge.
            cb.baseline = false;
            content = build_text(cx, id, e, style, &mut cb, true, false);
        }
        ControlKind::DateTime(kind) => {
            content = build_date(cx, id, e, style, &mut cb, kind);
        }
        ControlKind::Color => {
            // Chrome: a 1 px #777 framed swatch inside the wrapper's
            // 4 px (block) / 2 px (inline) padding; both pseudo-elements
            // are styleable.
            let raw = stored_value.or(e.attr("value")).unwrap_or("");
            let (r, g, b) = datetime::parse_color(raw).unwrap_or((0, 0, 0));
            let px = |v: LengthPercentage| v.resolve(0.0);
            let inset = match cx.styles.pseudo(id, PseudoElement::ColorSwatchWrapper) {
                Some(w) => Edges::new(
                    px(w.padding.top),
                    px(w.padding.right),
                    px(w.padding.bottom),
                    px(w.padding.left),
                ),
                None => Edges::new(4.0, 2.0, 4.0, 2.0).map(|v| v * zoom),
            };
            let (border, border_color, radius) =
                match cx.styles.pseudo(id, PseudoElement::ColorSwatch) {
                    Some(s) => (
                        if s.border_style.top == BorderStyle::None {
                            0.0
                        } else {
                            s.border_width.top
                        },
                        s.border_color.top,
                        // Percentages of the swatch are approximated by its
                        // 15 px default height (`50%` → round ends).
                        s.border_radius[0].x.resolve(15.0 * zoom),
                    ),
                    None => (zoom, Color::rgb(0x77, 0x77, 0x77), 0.0),
                };
            cb.widget = Widget::Swatch {
                color: Color::rgb(r, g, b),
                inset,
                border,
                border_color,
                radius,
            };
            cb.natural = (44.0 * zoom, 23.0 * zoom);
            cb.baseline = false;
            cb.lift = Some(5.0);
        }
        ControlKind::Button(t) => {
            let label: Cow<'_, str> = match stored_value.or(e.attr("value")) {
                Some(v) => Cow::Borrowed(v),
                None => Cow::Borrowed(match t {
                    InputType::Submit => "Submit",
                    InputType::Reset => "Reset",
                    _ => "",
                }),
            };
            // (`pre` by the user agent sheet: a page may let it wrap.)
            let vs = inner_style(style, style.white_space);
            cb.fits_text = style.white_space.wraps() || label.contains(['\r', '\n']);
            let mut run = RunBuilder::new(cx.text, &vs);
            if !label.is_empty() {
                run.push_generated(id, &label, &vs);
            }
            if run.significant {
                let ic = run.finish();
                cb.natural.0 = line_width(&ic);
                content = Some(ic);
            }
        }
        ControlKind::File => {
            // Chrome: a "Choose File(s)" button (2 px border reserved for
            // the native frame, 1×6 px padding, 4 px gap), then "No file
            // chosen", the file name (shortened in the middle) or "N files".
            let vs = inner_style(style, WhiteSpace::Pre);
            let (face, border, text) = button_colors(style.color_scheme);
            let gap = LengthPercentageAuto::Px(FILE_BUTTON_GAP * zoom);
            let mut bs = ComputedStyle::inherit_from(&vs);
            bs.background_color = face;
            bs.color = text;
            bs.border_width = Edges::all(FILE_BUTTON_BORDER * zoom);
            bs.border_style = Edges::all(BorderStyle::Solid);
            bs.border_color = Edges::all(border);
            bs.native_frame = auto;
            bs.padding = Edges::new(
                LengthPercentage::Px(FILE_BUTTON_PADDING.1 * zoom),
                LengthPercentage::Px(FILE_BUTTON_PADDING.0 * zoom),
                LengthPercentage::Px(FILE_BUTTON_PADDING.1 * zoom),
                LengthPercentage::Px(FILE_BUTTON_PADDING.0 * zoom),
            );
            if cb.rtl {
                bs.margin.left = gap;
            } else {
                bs.margin.right = gap;
            }
            if let Some(own) = cx.styles.pseudo(id, PseudoElement::FileButton) {
                // The UA sheet's look is drawn natively, in the colors above.
                let disabled = doc.element_state(id).contains(ElementState::DISABLED);
                let native = auto
                    && own.border_width == bs.border_width
                    && own.border_style == Edges::all(BorderStyle::Outset)
                    && (disabled || own.background_color == face)
                    && own.background_image.is_none()
                    && own.border_radius == bs.border_radius;
                let plain = bs;
                bs = (**own).clone();
                bs.white_space = WhiteSpace::Pre;
                bs.native_frame = native;
                if native {
                    bs.background_color = plain.background_color;
                    bs.border_color = plain.border_color;
                    bs.border_style = plain.border_style;
                }
            }
            let hidden = bs.display == Display::None;
            let bs = Arc::new(bs);
            let files = doc.control(id).map_or(&[][..], |s| s.files.as_slice());
            let button = if e.has_attr("multiple") {
                "Choose Files"
            } else {
                "Choose File"
            };
            let font = FontDescriptor::from_style(&vs);
            let width_of = |s: &str| cx.text.shape(s, &font).width;
            // The button's margin box.
            let side = |v: LengthPercentageAuto| match v {
                LengthPercentageAuto::Px(v) => v,
                _ => 0.0,
            };
            let across = bs.padding.left.resolve(0.0)
                + bs.padding.right.resolve(0.0)
                + bs.border_width.left
                + bs.border_width.right
                + side(bs.margin.left)
                + side(bs.margin.right);
            let along = bs.padding.top.resolve(0.0)
                + bs.padding.bottom.resolve(0.0)
                + bs.border_width.top
                + bs.border_width.bottom
                + side(bs.margin.top)
                + side(bs.margin.bottom);
            let own_font = FontDescriptor::from_style(&bs);
            let own_line = bs.line_height_with(&cx.text.font_metrics(&own_font));
            let (button_w, button_h) = if hidden {
                (0.0, 0.0)
            } else {
                let text = cx.text.shape(button, &own_font).width;
                (text + across, own_line + along)
            };
            // Chrome's intrinsic width: 34 "0"s, or the button and the
            // empty label when wider.
            let plain_w = width_of(button)
                + (2.0 * (FILE_BUTTON_PADDING.0 + FILE_BUTTON_BORDER) + FILE_BUTTON_GAP) * zoom;
            let natural = (FILE_WIDTH_CHARS * width_of("0"))
                .max(plain_w + width_of(NO_FILE_LABEL))
                .ceil();
            let room = match style.width {
                LengthPercentageAuto::Px(w) => w,
                _ => natural,
            } - button_w;
            let label: Cow<'_, str> = match files {
                [] => center_truncate(NO_FILE_LABEL, room, &width_of),
                [f] => center_truncate(&f.name, room, &width_of),
                _ => Cow::Owned(format!("{} files", files.len())),
            };
            let mut run = RunBuilder::new(cx.text, &vs);
            if !hidden {
                run.open_box(id, &bs, true);
                run.push_generated(id, button, &bs);
                run.close_box();
            }
            run.push_generated(id, &label, &vs);
            let ic = run.finish();
            cb.natural = (natural, line.max(button_h));
            content = Some(ic);
        }
        ControlKind::Dropdown => {
            let items = select_items(doc, id);
            let options = || items.iter().filter(|it| !it.1).map(|it| it.0);
            let selected = options()
                .find(|&o| doc.element_state(o).contains(ElementState::CHECKED))
                .or_else(|| {
                    options().find(|&o| !doc.element_state(o).contains(ElementState::DISABLED))
                })
                .or_else(|| options().next());
            let font = FontDescriptor::from_style(style);
            let width_of = |o: DomId| {
                let label = option_label(doc, o);
                cx.text.shape(&label, &font).width
                    + style.letter_spacing * label.chars().count() as f32
            };
            // The widest label only matters without a fixed CSS width.
            let widest = if matches!(style.width, LengthPercentageAuto::Px(_)) {
                0.0
            } else if fits {
                // Only the label shown.
                selected.map_or(0.0, width_of)
            } else {
                options().map(width_of).fold(0.0, f32::max)
            };
            // Like Chrome: a native drop-down ignores `line-height`, and
            // `normal` is the font's height without its line gap.
            let height = if auto || style.line_height == LineHeight::Normal {
                strut.ascent + strut.descent
            } else {
                line
            };
            cb.natural = (widest.ceil(), height);
            if auto {
                // Chrome's `PopupInternalPadding*`: 4 px at the start, the
                // arrow at the end, 1 px above and below the label.
                cb.widget = Widget::Dropdown;
                cb.end_reserve = ARROW_AREA * zoom;
                cb.start_reserve = MENU_LIST_START * zoom;
                cb.natural = (
                    widest.floor() + cb.start_reserve + cb.end_reserve,
                    height + 2.0 * MENU_LIST_BLOCK * zoom,
                );
            }
            if let Some(sel) = selected {
                let label = option_label(doc, sel);
                let mut vs = inner_style(style, WhiteSpace::Pre);
                Arc::make_mut(&mut vs).line_height = LineHeight::Px(height);
                let mut run = RunBuilder::new(cx.text, &vs);
                if !label.is_empty() {
                    run.push_generated(id, &label, &vs);
                }
                if run.significant {
                    content = Some(run.finish());
                }
            }
        }
        ControlKind::ListBox => {
            cb.center = false;
            cb.baseline = false;
            cb.lift = Some(3.0);
            let list = build_list(cx, id, style);
            let widest = list
                .rows
                .iter()
                .map(|r| r.indent + r.shaped.width + ROW_PADDING * zoom)
                .fold(0.0, f32::max);
            let rows = if fits {
                list.rows.len()
            } else {
                list_box_rows(e) as usize
            };
            cb.natural = (widest, rows as f32 * list.row_height);
            cb.list = Some(Box::new(list));
        }
    }
    if fits && matches!(kind, ControlKind::Text { .. } | ControlKind::TextArea) {
        // The caret takes a pixel.
        cb.natural = (1.0, line);
        if e.attr("type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("number"))
        {
            cb.end_reserve = SPIN_BUTTON * zoom;
        }
        cb.fits_text = true;
    }
    let node = cx.tree.push(BoxNode::new(
        BoxKind::Control(Box::new(cb)),
        Some(id),
        style.clone(),
        ts,
    ));
    if let Some(ic) = content {
        // The inner box itself is never painted: share the control's style.
        let inner = cx.tree.push(BoxNode::new(
            BoxKind::Inline(Box::new(ic)),
            None,
            style.clone(),
            convert::anonymous_block(),
        ));
        if let BoxKind::Control(cb) = &mut cx.tree.node_mut(node).kind {
            cb.inner = Some(inner);
        }
    }
    node
}

/// `::-webkit-calendar-picker-indicator` of `id`: `None` with
/// `display: none`, else its author style (if any).
pub(crate) fn indicator_pseudo(cx: &Ctx<'_, '_>, id: DomId) -> Option<Option<Arc<ComputedStyle>>> {
    match cx.styles.pseudo(id, PseudoElement::CalendarPickerIndicator) {
        Some(s) if s.display == Display::None => None,
        s => Some(s.cloned()),
    }
}

/// The UA `background-image` marking Chrome's native indicator icon
/// (`ua.css`); author rules replacing it hide the icon.
const INDICATOR_MARKER: &str = "about:lumen-picker-indicator";

/// A date/time editor: fields (1 px padding, the focused one highlighted)
/// and literals as inline content, the picker indicator as the widget;
/// Chrome's intrinsic width (each field at its widest possible text).
fn build_date(
    cx: &mut Ctx<'_, '_>,
    id: DomId,
    e: &ElementData,
    style: &Arc<ComputedStyle>,
    cb: &mut ControlBox,
    kind: DateKind,
) -> Option<InlineContent> {
    let doc = cx.doc;
    let cs = doc.control(id);
    let raw = cs
        .and_then(|c| c.value.as_deref())
        .or(e.attr("value"))
        .unwrap_or("");
    let loc = datetime::locale();
    let ed = datetime::editor_state(
        kind,
        raw,
        [
            e.attr("min"),
            e.attr("max"),
            e.attr("step"),
            e.attr("value"),
        ],
        cs.and_then(|c| c.date_edit.as_deref()),
        &loc,
    );
    let state = doc.element_state(id);
    let focused = doc.focused() == Some(id);
    let readonly = e.has_attr("readonly");
    let disabled = state.contains(ElementState::DISABLED);
    let count = ed.ranges.len();
    let focus = usize::from(ed.edit.focus);
    // `::-webkit-datetime-edit*`: color and opacity of the fields.
    let mut vs = (*inner_style(style, WhiteSpace::Pre)).clone();
    if let Some(p) = cx.styles.pseudo(id, PseudoElement::DateTimeEdit) {
        vs.color = p.color.with_opacity(p.opacity);
    }
    let vs = Arc::new(vs);
    let font = FontDescriptor::from_style(&vs);
    let width_of = |s: &str| cx.text.shape(s, &font).width;
    let field_pad = datetime::FIELD_PADDING * style.zoom();
    let pad = LengthPercentage::Px(field_pad);
    let field_style = |highlight: bool| {
        let mut s = ComputedStyle::inherit_from(&vs);
        s.padding = Edges::new(pad, pad, pad, pad);
        if highlight {
            let (bg, fg) = highlight_colors(style.color_scheme);
            s.background_color = bg;
            s.color = fg;
        }
        Arc::new(s)
    };
    let (normal, highlighted) = (field_style(false), field_style(true));
    let mut run = RunBuilder::new(cx.text, &vs);
    // The value changes with every keystroke while focused.
    if focused {
        run.set_transient();
    }
    let mut natural = 0.0;
    let mut fields = datetime::fields(&ed.tokens);
    for seg in datetime::segments(kind, &ed.tokens, &ed.edit.values, &loc) {
        match seg.field {
            Some(i) => {
                let f = fields.next().unwrap_or(datetime::Field::Day);
                let widest = datetime::field_width_candidates(kind, f, &ed.ranges[i], &loc)
                    .iter()
                    .map(|s| width_of(s))
                    .fold(width_of(&seg.text), f32::max);
                natural += widest + 2.0 * field_pad;
                let s = if focused && i == focus && !disabled {
                    &highlighted
                } else {
                    &normal
                };
                run.open_box(id, s, true);
                run.push_generated(id, &seg.text, s);
                run.close_box();
            }
            None => {
                natural += width_of(&seg.text);
                run.push_generated(id, &seg.text, &vs);
            }
        }
    }
    let line = cb.strut.line_height;
    let indicator = indicator_pseudo(cx, id);
    let (glyph, ipad, margin) = datetime::indicator_metrics(kind, style.font_size);
    let side = glyph + 2.0 * ipad;
    let mut natural_w = (natural - 0.01).ceil();
    let mut natural_h = line + 2.0 * field_pad;
    if let Some(p) = indicator {
        cb.end_reserve = side + margin;
        natural_w += side + margin;
        natural_h = natural_h.max(side);
        let shown = p.as_ref().is_none_or(|p| {
            p.visibility == Visibility::Visible
                && p.background_image
                    .as_ref()
                    .is_some_and(|u| u.as_str() == INDICATOR_MARKER)
        });
        let opacity = if shown && !readonly && !disabled {
            p.as_ref().map_or(1.0, |p| p.opacity)
        } else {
            0.0
        };
        cb.widget = Widget::Indicator {
            icon: if kind == DateKind::Time {
                Icon::Clock
            } else {
                Icon::Calendar
            },
            size: Size::new(glyph, glyph),
            end: ipad,
            pad: ipad,
            opacity,
            focused: focused && focus == count && opacity > 0.0,
        };
    }
    cb.natural = (natural_w, natural_h);
    run.significant.then(|| run.finish())
}

/// Chrome's datalist indicator for a text field whose `list` names a
/// `<datalist>`: a 0.66em ▼ with 0.17em padding at the inline end, its
/// space always taken from the text area, drawn only while the field is
/// hovered or focused (`::-webkit-calendar-picker-indicator`, which author
/// styles may hide).
fn datalist_indicator(
    cx: &Ctx<'_, '_>,
    id: DomId,
    e: &ElementData,
    style: &ComputedStyle,
    cb: &mut ControlBox,
) {
    if !matches!(
        InputType::parse(e.attr("type")),
        InputType::Text | InputType::Search | InputType::Url | InputType::Tel | InputType::Email
    ) {
        return;
    }
    let Some(list) = e.attr("list").filter(|l| !l.is_empty()) else {
        return;
    };
    let doc = cx.doc;
    let root = doc.root_node(id);
    let is_datalist = doc
        .descendants(root)
        .find(|&n| doc.element(n).is_some_and(|x| x.id() == Some(list)))
        .is_some_and(|n| doc.element(n).is_some_and(|x| x.is("datalist")));
    if !is_datalist {
        return;
    }
    let Some(pseudo) = indicator_pseudo(cx, id) else {
        return;
    };
    let glyph = style.font_size * 0.66;
    let pad = style.font_size * 0.17;
    cb.end_reserve = glyph + 2.0 * pad;
    let state = doc.element_state(id);
    let active = state.intersects(ElementState::HOVER.union(ElementState::FOCUS))
        && !state.contains(ElementState::DISABLED)
        && !e.has_attr("readonly");
    let shown = pseudo.as_ref().is_none_or(|p| {
        p.visibility == Visibility::Visible
            && p.background_image
                .as_ref()
                .is_some_and(|u| u.as_str() == INDICATOR_MARKER)
    });
    cb.widget = Widget::Indicator {
        icon: Icon::DatalistArrow,
        size: Size::new(glyph, glyph),
        end: pad,
        pad,
        opacity: if active && shown {
            pseudo.as_ref().map_or(1.0, |p| p.opacity)
        } else {
            0.0
        },
        focused: false,
    };
}

/// Width of the spin button inside a number field.
const SPIN_BUTTON: f32 = 15.0;

/// Chrome's menu-list internal paddings (inline start, block start/end).
const MENU_LIST_START: f32 = 4.0;
const MENU_LIST_BLOCK: f32 = 1.0;

/// Width reserved for the drop-down arrow of a `<select>`, whatever its font.
pub(crate) const ARROW_AREA: f32 = 17.0;

/// Inner text of a text field or textarea; fills `cb.text` and the natural size.
fn build_text(
    cx: &mut Ctx<'_, '_>,
    id: DomId,
    e: &ElementData,
    style: &Arc<ComputedStyle>,
    cb: &mut ControlBox,
    multiline: bool,
    password: bool,
) -> Option<InlineContent> {
    let doc = cx.doc;
    let cs = doc.control(id);
    let value: Cow<'_, str> = match cs.and_then(|s| s.value.as_deref()) {
        Some(v) => Cow::Borrowed(v),
        None if multiline => Cow::Owned(doc.text_content(id)),
        None => Cow::Borrowed(e.attr("value").unwrap_or("")),
    };
    let widths = cx.avg.get(cx.text, &FontDescriptor::from_style(style));
    let line = cb.strut.line_height;
    // Chrome: a textarea reserves a vertical scrollbar; a field adds the
    // widest glyph's overhang.
    cb.natural = if multiline {
        let cols = parse_uint(e.attr("cols")).filter(|&c| c > 0).unwrap_or(20);
        let rows = parse_uint(e.attr("rows")).filter(|&r| r > 0).unwrap_or(2);
        let bar = if style.scrollbar_width == ScrollbarWidth::None
            || matches!(style.overflow_y, Overflow::Hidden | Overflow::Clip)
        {
            0.0
        } else {
            SCROLLBAR_WIDTH
        };
        (
            (cols.min(10_000) as f32 * widths.avg + bar).ceil(),
            rows.min(10_000) as f32 * line,
        )
    } else {
        let size = parse_uint(e.attr("size")).filter(|&s| s > 0).unwrap_or(20);
        (
            (size.min(10_000) as f32 * widths.avg).ceil() + widths.max - widths.avg,
            line,
        )
    };
    let unwrapped = matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::Nowrap)
        || e.attr("wrap")
            .is_some_and(|w| w.eq_ignore_ascii_case("off"));
    let ws = if multiline && !unwrapped {
        WhiteSpace::PreWrap
    } else {
        WhiteSpace::Pre
    };
    let vs = inner_style(style, ws);
    let focused = doc.focused() == Some(id);
    let placeholder = e
        .attr("placeholder")
        .map(|p| {
            if multiline {
                Cow::Borrowed(p)
            } else {
                strip_newlines(p)
            }
        })
        .filter(|p| !p.is_empty());
    // A suggested value (credentials filled before any user interaction,
    // the preview of an autofill suggestion) shows in place of the value,
    // as generated text like the placeholder: it is no part of the value.
    let suggested = cs
        .and_then(|s| s.suggested.as_deref())
        .filter(|s| !multiline && !s.is_empty());
    let shows_placeholder = value.is_empty() && placeholder.is_some() && suggested.is_none();
    let mut edit = TextEdit {
        element: id,
        multiline,
        value_len: value.len() as u32,
        newlines: Vec::new(),
        placeholder: shows_placeholder || suggested.is_some(),
        scrolled: cs.is_some_and(|s| s.scrolled_at == Some((s.selection, value.len() as u32))),
        focus: None,
    };
    let mut selected_style = None;
    if focused {
        let sel = cs.map(|s| s.selection).unwrap_or_default();
        let start = floor_boundary(&value, sel.start as usize) as u32;
        let end = floor_boundary(&value, sel.end as usize) as u32;
        let selection = TextSelection {
            start: start.min(end),
            end: start.max(end),
            backward: sel.backward,
        };
        let mut highlight = None;
        if !selection.is_collapsed() && !edit.placeholder {
            let (ua_bg, ua_text) = highlight_colors(style.color_scheme);
            let (bg, text) = match cx.styles.pseudo(id, PseudoElement::Selection) {
                Some(p) if !p.background_color.is_transparent() => (p.background_color, p.color),
                Some(p) => (ua_bg, p.color),
                None => (ua_bg, ua_text),
            };
            highlight = Some(Arc::new(ComputedStyle {
                background_color: bg,
                ..ComputedStyle::inherit_from(style)
            }));
            selected_style = Some((
                selection.start as usize,
                selection.end as usize,
                Arc::new(ComputedStyle {
                    color: text,
                    ..(*vs).clone()
                }),
            ));
        }
        edit.focus = Some(Focus {
            selection,
            highlight,
        });
    }
    let mut run = RunBuilder::new(cx.text, &vs);
    if let Some(sv) = suggested {
        let shown: Cow<'_, str> = if password {
            Cow::Owned("\u{2022}".repeat(sv.graphemes(true).count()))
        } else {
            strip_newlines(sv)
        };
        run.push_generated(id, &shown, &vs);
    } else if let Some(p) = placeholder.filter(|_| shows_placeholder) {
        let ps = match cx.styles.pseudo(id, PseudoElement::Placeholder) {
            Some(s) => Arc::new(ComputedStyle {
                white_space: ws,
                // The placeholder is a glyph run inside the control's box,
                // so pseudo-element opacity is not applied by the painter;
                // fold it into the colors (GitHub fades the placeholder in
                // on `:focus`).
                color: s.color.with_opacity(s.opacity),
                text_decoration_color: s.text_decoration_color.with_opacity(s.opacity),
                ..(**s).clone()
            }),
            None => Arc::new(ComputedStyle {
                color: placeholder_color(style.color_scheme),
                ..(*vs).clone()
            }),
        };
        if ps.opacity > 0.0 {
            run.push_generated(id, &p, &ps);
        }
    } else if !value.is_empty() {
        // The value being edited changes with every keystroke: keep its
        // intermediate states out of the shared shape cache.
        if focused {
            run.set_transient();
        }
        let mut pusher = ValuePusher {
            run: &mut run,
            id,
            value: &value,
            password,
            normal: &vs,
            selected: selected_style.as_ref(),
        };
        let mut start = 0;
        for (n, _) in value.match_indices('\n') {
            pusher.push_line(start, n);
            if multiline {
                pusher.run.push_break();
                edit.newlines.push(n as u32);
            }
            start = n + 1;
        }
        pusher.push_line(start, value.len());
    }
    cb.text = Some(Box::new(edit));
    run.significant.then(|| run.finish())
}

/// Pushes slices of a control value, split by selection style.
struct ValuePusher<'r, 't, 'v> {
    run: &'r mut RunBuilder<'t>,
    id: DomId,
    value: &'v str,
    password: bool,
    normal: &'v Arc<ComputedStyle>,
    /// `(start, end, style)` of the selected text.
    selected: Option<&'v (usize, usize, Arc<ComputedStyle>)>,
}

impl ValuePusher<'_, '_, '_> {
    /// Push `value[s..e]` (no line feeds inside).
    fn push_line(&mut self, s: usize, e: usize) {
        match self.selected {
            Some(&(a, b, ref sel)) => {
                self.push_chunk(s, e.min(a), self.normal);
                self.push_chunk(s.max(a), e.min(b), sel);
                self.push_chunk(s.max(b), e, self.normal);
            }
            None => self.push_chunk(s, e, self.normal),
        }
    }

    fn push_chunk(&mut self, s: usize, e: usize, style: &Arc<ComputedStyle>) {
        if s >= e {
            return;
        }
        let src = &self.value[s..e];
        if !self.password {
            self.run.push_text(self.id, src, s, style, false);
            return;
        }
        let mut text = String::with_capacity(src.len() * 3);
        let mut map = Vec::new();
        for (g, _) in src.grapheme_indices(true) {
            map.push((text.len() as u32, (s + g) as u32));
            text.push('\u{2022}');
        }
        map.push((text.len() as u32, e as u32));
        self.run.push_mapped(self.id, text, map, style);
    }
}

/// Option rows of a list box, all as high as the highest.
fn build_list(cx: &mut Ctx<'_, '_>, id: DomId, style: &Arc<ComputedStyle>) -> ListBox {
    let doc = cx.doc;
    // Whatever their `line-height`; with the least height and the lower
    // padding of an option.
    let height = |s: &ComputedStyle| {
        let m = cx.text.font_metrics(&FontDescriptor::from_style(s));
        (m.ascent + m.descent + m.line_gap).max(s.font_size * 1.2) + s.zoom()
    };
    let mut row_height = height(style);
    // Gray while the keyboard is elsewhere.
    let (sel_bg, sel_text) = match style.color_scheme {
        ColorScheme::Light if doc.focused() != Some(id) => {
            (Color::rgb(0xCE, 0xCE, 0xCE), style.color)
        }
        scheme => highlight_colors(scheme),
    };
    let mut rows = Vec::new();
    for (el, group, in_group) in select_items(doc, id) {
        if doc.element(el).is_some_and(|e| e.has_attr("hidden")) {
            continue;
        }
        let own = cx
            .styles
            .get(el)
            .cloned()
            .unwrap_or_else(|| Arc::new(ComputedStyle::inherit_from(style)));
        let (label, row_style) = if group {
            let label = doc
                .element(el)
                .and_then(|e| e.attr("label"))
                .unwrap_or("")
                .to_owned();
            let s = if own.font_weight == FontWeight::BOLD {
                own
            } else {
                Arc::new(ComputedStyle {
                    font_weight: FontWeight::BOLD,
                    ..(*own).clone()
                })
            };
            (label, s)
        } else {
            let checked = doc.element_state(el).contains(ElementState::CHECKED);
            let s = if checked && own.background_color.is_transparent() {
                Arc::new(ComputedStyle {
                    background_color: sel_bg,
                    color: sel_text,
                    ..(*own).clone()
                })
            } else {
                own
            };
            (option_label(doc, el), s)
        };
        let shaped = cx.text.shape_with_direction(
            &label,
            &FontDescriptor::from_style(&row_style),
            row_style.direction,
        );
        let indent = row_style.zoom() * if in_group { GROUP_PADDING } else { ROW_PADDING };
        row_height = row_height.max(height(&row_style));
        rows.push(Row {
            dom: el,
            style: row_style,
            shaped,
            indent,
        });
    }
    ListBox { rows, row_height }
}

// --- layout -------------------------------------------------------------------

/// Taffy sizing of a control box: replaced sizing of its natural size and a
/// text baseline from its font.
pub(crate) fn compute_control(
    tree: &mut BoxTree,
    id: NodeId,
    inputs: TaffyInput,
) -> taffy::LayoutOutput {
    let mut natural = None;
    if let BoxKind::Control(cb) = &tree.node(id).kind
        && cb.fits_text
        && let Some(inner) = cb.inner
    {
        natural = Some(text_size(tree, id, inputs, inner));
    }
    let t: &BoxTree = tree;
    let node = t.node(id);
    let BoxKind::Control(cb) = &node.kind else {
        unreachable!("compute_control on a non-control box")
    };
    let mut out = replaced_size(t, id, inputs, Some(natural.unwrap_or(cb.natural)), None);
    if cb.baseline {
        let s = &node.taffy;
        let calc = |v, b| t.resolve_calc_value(v, b);
        let pw = inputs.parent_size.width;
        let border = s.border.resolve_or_zero(pw, calc);
        let padding = s.padding.resolve_or_zero(pw, calc);
        let top = border.top + padding.top;
        let content_h = (out.size.height - top - border.bottom - padding.bottom).max(0.0);
        let off = if cb.center {
            (content_h - cb.strut.line_height) / 2.0
        } else {
            0.0
        };
        out.baselines.first = Some(top + off + cb.strut.above());
    } else if let Some(lift) = cb.lift {
        out.baselines.first = Some(out.size.height - lift);
    }
    out
}

/// The size of the text `inner` of control `id` (`field-sizing: content`):
/// its widest line within the available width, and as high as it gets in the
/// width used.
fn text_size(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput, inner: NodeId) -> (f32, f32) {
    let measure = |tree: &mut BoxTree, width: AvailableSpace| {
        let known = match width {
            AvailableSpace::Definite(w) => Some(w),
            _ => None,
        };
        let size = |width| taffy::Size {
            width,
            height: None,
        };
        let space = taffy::Size {
            width,
            height: AvailableSpace::MaxContent,
        };
        tree.compute_node(
            inner,
            inline::input(size(known), size(known), space, RunMode::ComputeSize),
            None,
        )
        .size
    };
    let widest = measure(tree, AvailableSpace::MaxContent);
    let s = &tree.node(id).taffy;
    let calc = |v, b| tree.resolve_calc_value(v, b);
    let basis = inputs.parent_size.width;
    let border = s.border.resolve_or_zero(basis, calc);
    let padding = s.padding.resolve_or_zero(basis, calc);
    let around = border.left + border.right + padding.left + padding.right;
    let reserve = match &tree.node(id).kind {
        BoxKind::Control(cb) => cb.end_reserve,
        _ => 0.0,
    };
    let mut width = widest.width.max(1.0) + reserve;
    if let AvailableSpace::Definite(w) = inputs.available_space.width {
        width = width.min((w - around).max(1.0));
    }
    let used = replaced_size(tree, id, inputs, Some((width, widest.height)), None);
    let content = (used.size.width - around - reserve).max(0.0);
    let height = if content + 0.01 < widest.width {
        measure(tree, AvailableSpace::Definite(content)).height
    } else {
        widest.height
    };
    (width, height)
}

/// Lay out every control's inner text box with the control's final content
/// width, as snapped in its fragment (`pos`: absolute border-box origins).
/// Emission places it.
pub(crate) fn layout_inner(tree: &mut BoxTree, pos: &[taffy::Point<f32>]) {
    for (idx, &origin) in pos.iter().enumerate().take(tree.nodes.len()) {
        let node = &tree.nodes[idx];
        let BoxKind::Control(cb) = &node.kind else {
            continue;
        };
        let Some(inner) = cb.inner else { continue };
        let (_, content) = crate::emit::snapped_boxes(origin, &node.layout);
        let mut w = (content.width - cb.start_reserve - cb.end_reserve).max(0.0);
        if cb.fits_text {
            // (What fits its text exactly must not break it for the snapping.)
            let l = &node.layout;
            let sides = l.border.left + l.border.right + l.padding.left + l.padding.right;
            w = w.max(l.size.width - sides) + 0.01;
        }
        let out = tree.compute_node(
            inner,
            inline::input(
                taffy::Size {
                    width: Some(w),
                    height: None,
                },
                taffy::Size {
                    width: Some(w),
                    height: None,
                },
                taffy::Size {
                    width: AvailableSpace::Definite(w),
                    height: AvailableSpace::MaxContent,
                },
                RunMode::PerformLayout,
            ),
            None,
        );
        tree.node_mut(inner).layout.size = out.size;
    }
}

// --- caret geometry -------------------------------------------------------------

/// x of an empty line's caret in a content area of width `w`.
pub(crate) fn empty_line_x(align: TextAlign, rtl: bool, w: f32) -> f32 {
    let end = (w - CARET_WIDTH).max(0.0);
    match align {
        TextAlign::Left | TextAlign::WebkitLeft => 0.0,
        TextAlign::Right | TextAlign::WebkitRight => end,
        TextAlign::Center | TextAlign::WebkitCenter => w / 2.0,
        TextAlign::Start | TextAlign::Justify => {
            if rtl {
                end
            } else {
                0.0
            }
        }
        TextAlign::End => {
            if rtl {
                0.0
            } else {
                end
            }
        }
    }
}

/// Caret stops of one text piece (`seg` of run `r` placed at `x`).
fn piece_stops(r: &TextRun, seg: u32, x: f32, trim: bool, extra: f32, stops: &mut Vec<(u32, f32)>) {
    let s = r.segs[seg as usize];
    let (g0, g1) = (r.glyph_at(s.start as usize), r.glyph_at(s.end as usize));
    let bytes = r.text.as_bytes();
    let adv = |gi: usize| {
        let mut a = r.prefix[gi + 1] - r.prefix[gi];
        if extra != 0.0 && bytes.get(r.glyphs[gi].cluster as usize) == Some(&b' ') {
            a += extra;
        }
        a
    };
    let src = |p: usize| r.source_offset(p) as u32;
    let starts_cluster = |gi: usize| gi == g0 || r.glyphs[gi - 1].cluster != r.glyphs[gi].cluster;
    let mut pen = x;
    if r.rtl() {
        // Hanging trailing spaces are not painted: their stops sit at the
        // run's left edge.
        let gv = if trim {
            r.glyph_at(s.ws_start as usize)
        } else {
            g1
        };
        stops.push((src(s.end as usize), pen));
        for gi in (gv..g1).rev() {
            if starts_cluster(gi) {
                stops.push((src(r.glyphs[gi].cluster as usize), pen));
            }
        }
        for gi in (g0..gv).rev() {
            pen += adv(gi);
            if starts_cluster(gi) {
                stops.push((src(r.glyphs[gi].cluster as usize), pen));
            }
        }
    } else {
        for gi in g0..g1 {
            if starts_cluster(gi) {
                stops.push((src(r.glyphs[gi].cluster as usize), pen));
            }
            pen += adv(gi);
        }
        stops.push((src(s.end as usize), pen));
    }
}

/// Caret lines of a text control relative to its inner box origin
/// (unscrolled). `w` is the inner width.
pub(crate) fn caret_lines(
    ic: Option<&InlineContent>,
    edit: &TextEdit,
    cb: &ControlBox,
    w: f32,
) -> Vec<CaretLine> {
    let empty_x = empty_line_x(cb.align, cb.rtl, w);
    let res = ic.and_then(|ic| ic.result.as_ref().map(|r| (ic, r)));
    let Some((ic, res)) = res.filter(|_| !edit.placeholder) else {
        // Empty value (or placeholder): one line at the start.
        let height = res
            .and_then(|(_, r)| r.lines.first())
            .map_or(cb.strut.line_height, |l| l.height);
        return vec![CaretLine {
            top: 0.0,
            height,
            stops: vec![(0, empty_x)],
        }];
    };
    let mut out = Vec::with_capacity(res.lines.len() + 1);
    let mut next = 0u32;
    let mut newline = 0usize;
    let mut ended_with_break = false;
    let mut bottom = 0.0f32;
    for (li, line) in res.lines.iter().enumerate() {
        let texts = ic.texts_for(li);
        let mut stops = Vec::new();
        let mut brk = None;
        for k in line.start..line.end {
            let p = &res.pieces[k as usize];
            match p.kind {
                PieceKind::Text { run, seg } => piece_stops(
                    &texts[run as usize],
                    seg,
                    p.x,
                    p.trim,
                    line.extra,
                    &mut stops,
                ),
                PieceKind::Break { .. } => {
                    if brk.is_none() {
                        brk = edit.newlines.get(newline).copied();
                    }
                    newline += 1;
                }
                _ => {}
            }
        }
        stops.sort_by_key(|s| s.0);
        stops.dedup_by_key(|s| s.0);
        if stops.is_empty() {
            stops.push((next, empty_x));
        }
        let last = stops[stops.len() - 1];
        if let Some(n) = brk
            && last.0 < n
        {
            stops.push((n, last.1));
        }
        next = brk.map_or(stops[stops.len() - 1].0, |n| n + 1);
        ended_with_break = brk.is_some();
        bottom = line.top + line.height;
        out.push(CaretLine {
            top: line.top,
            height: line.height,
            stops,
        });
    }
    if out.is_empty() || (ended_with_break && next <= edit.value_len) {
        out.push(CaretLine {
            top: bottom,
            height: cb.strut.line_height,
            stops: vec![(next.min(edit.value_len), empty_x)],
        });
    }
    out
}

/// The line holding the caret at `offset`: the last line starting at or
/// before it (a soft-wrapped line's end belongs to the next line).
pub(crate) fn caret_line(lines: &[CaretLine], offset: u32) -> usize {
    lines
        .iter()
        .rposition(|l| l.stops.first().is_some_and(|s| s.0 <= offset))
        .unwrap_or(0)
}

/// x of `offset` on `line` (the nearest stop at or before it).
pub(crate) fn caret_x(line: &CaretLine, offset: u32) -> f32 {
    let i = line.stops.partition_point(|s| s.0 <= offset);
    line.stops[i.saturating_sub(1)].1
}

/// Horizontal extent `(min x, max x)` of caret lines.
pub(crate) fn extent_x(lines: &[CaretLine]) -> (f32, f32) {
    lines
        .iter()
        .flat_map(|l| l.stops.iter())
        .fold((0.0f32, 0.0f32), |(lo, hi), s| (lo.min(s.1), hi.max(s.1)))
}
