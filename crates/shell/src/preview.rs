//! The print preview without a window: what is chosen, where everything is and
//! how it looks. `app_print` connects it to the engine, the printers and the
//! window.
//!
//! The engine lays the document out again for every choice that needs it
//! ([`Preview::settings`]); what else changes (pages, color, headers) is done
//! here.

use crate::a11y::{Part, Parts};
use lumen_common::a11y::{Role, States};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, Icon};
use lumen_common::geom::Size;
use lumen_common::image::ImageRef;
use lumen_common::msg::{Key, NamedKey, PrintJob, PrintSettings, TabId};
use lumen_common::style::{BorderStyle, Color, ObjectFit};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_common::{EdgeSizes, Edges, Point, Rect};

use crate::chrome::{
    Fonts, draw_field_text, ellipsize, push_centered, push_chevron, push_shaped, push_text,
};
use crate::omnibox::Omnibox;
use crate::theme::Theme;

const PAD: f32 = 24.0;
const COLUMN_W: f32 = 320.0;
const LABEL_W: f32 = 112.0;
const ROW_H: f32 = 40.0;
const FIELD_H: f32 = 32.0;
const BUTTON_W: f32 = 88.0;
/// Around the pages.
const PAGE_GAP: f32 = 24.0;
/// Narrower windows show no pages.
const MIN_PANE_W: f32 = 240.0;
/// Chrome's "Minimum" margins where the printer does not say.
const MINIMUM_MARGIN: f32 = 17.0;

const MM: f32 = 96.0 / 25.4;
const INCH: f32 = 96.0;

/// Paper sizes: the name, the size (CSS px) and Windows' number (`DMPAPER_…`).
pub const PAPERS: [(&str, Size, i16); 6] = [
    ("A3", Size::new(297.0 * MM, 420.0 * MM), 8),
    ("A4", PrintSettings::A4, 9),
    ("A5", Size::new(148.0 * MM, 210.0 * MM), 11),
    ("Legal", Size::new(8.5 * INCH, 14.0 * INCH), 5),
    ("Letter", PrintSettings::LETTER, 1),
    ("Tabloid", Size::new(11.0 * INCH, 17.0 * INCH), 3),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Margins {
    #[default]
    Default,
    None,
    Minimum,
    Custom,
}

impl Margins {
    const ALL: [Margins; 4] = [
        Margins::Default,
        Margins::None,
        Margins::Minimum,
        Margins::Custom,
    ];

    fn label(self) -> &'static str {
        match self {
            Margins::Default => "Default",
            Margins::None => "None",
            Margins::Minimum => "Minimum",
            Margins::Custom => "Custom",
        }
    }
}

/// What stays chosen for the next print.
#[derive(Clone, Debug, PartialEq)]
pub struct Choices {
    /// A printer's name; `None`: a PDF file.
    pub printer: Option<String>,
    pub landscape: bool,
    pub color: bool,
    /// Of [`PAPERS`].
    pub paper: usize,
    pub margins: Margins,
    /// Top, right, bottom, left, in millimeters or inches.
    pub custom: [String; 4],
    /// In percent, where it is not 100.
    pub scale: Option<String>,
    pub headers: bool,
    pub backgrounds: bool,
}

impl Choices {
    /// `letter`: the user lives where paper is measured in inches.
    pub fn new(letter: bool) -> Choices {
        let name = if letter { "Letter" } else { "A4" };
        let usual = if letter { "0.4" } else { "10" };
        Choices {
            printer: None,
            landscape: false,
            color: true,
            paper: PAPERS.iter().position(|p| p.0 == name).unwrap_or(0),
            margins: Margins::Default,
            custom: std::array::from_fn(|_| usual.to_owned()),
            scale: None,
            headers: false,
            backgrounds: false,
        }
    }
}

/// Something to click or to reach with Tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    Destination,
    Pages,
    PagesField,
    Copies,
    Layout,
    Color,
    Paper,
    Margins,
    Margin(usize),
    Scale,
    ScaleField,
    Headers,
    Backgrounds,
    /// "Print using system dialog"
    System,
    Cancel,
    Go,
}

/// An entry of one of the lists.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Printer(Option<String>),
    /// Only some pages.
    Some(bool),
    Landscape(bool),
    Color(bool),
    Paper(usize),
    Margins(Margins),
    /// A scale of one's own.
    Scaled(bool),
}

/// What a click or key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Changed,
    /// Show the list of this control.
    Open(Control),
    System,
    Cancel,
    Go,
}

/// What pages look like besides what the engine laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub gray: bool,
    pub headers: bool,
}

pub struct Preview {
    pub tab: TabId,
    pub choices: Choices,
    /// Lengths are in inches.
    inches: bool,
    printers: Vec<String>,
    /// The user chose where to print.
    chosen: bool,
    some_pages: bool,
    /// `1-3, 5`
    pages: String,
    copies: String,
    job: Option<Arc<PrintJob>>,
    /// Jobs the engine still owes for changed settings.
    pub waiting: u32,
    /// Counts what makes page pictures outdated.
    pub generation: u64,
    pictures: HashMap<usize, ImageRef>,
    asked: HashSet<usize>,
    /// How far the pages and the settings are scrolled.
    scroll: f32,
    column_scroll: f32,
    pub hover: Option<Control>,
    pub pressed: Option<Control>,
    focus: Option<Control>,
    editor: Omnibox,
}

/// Page numbers like `1-3, 5, 8-` of `total` pages, in order and once each;
/// `None`: not understood, or none of them exists.
pub fn parse_pages(text: &str, total: usize) -> Option<Vec<usize>> {
    let mut wanted = vec![false; total];
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = match part.split_once('-') {
            Some((from, to)) => (from.trim(), to.trim()),
            None => (part, part),
        };
        let from = if from.is_empty() {
            1
        } else {
            from.parse().ok()?
        };
        let to = if to.is_empty() {
            total
        } else {
            to.parse().ok()?
        };
        if from == 0 || from > to || from > total || part == "-" {
            return None;
        }
        wanted[from - 1..to.min(total)].fill(true);
    }
    let pages: Vec<usize> = (0..total).filter(|&i| wanted[i]).collect();
    (!pages.is_empty()).then_some(pages)
}

fn number(text: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    let value: f32 = text.trim().replace(',', ".").parse().ok()?;
    range.contains(&value).then_some(value)
}

impl Preview {
    pub fn new(tab: TabId, choices: Choices, inches: bool) -> Preview {
        Preview {
            tab,
            chosen: choices.printer.is_some(),
            choices,
            inches,
            printers: Vec::new(),
            some_pages: false,
            pages: String::new(),
            copies: "1".to_owned(),
            job: None,
            waiting: 0,
            generation: 0,
            pictures: HashMap::new(),
            asked: HashSet::new(),
            scroll: 0.0,
            column_scroll: 0.0,
            hover: None,
            pressed: None,
            focus: None,
            editor: Omnibox::new(),
        }
    }

    /// The printers there are; `usual`: the one Windows prefers.
    pub fn set_printers(&mut self, printers: Vec<String>, usual: Option<String>) {
        let known = |p: &String| printers.contains(p);
        if !self.chosen {
            self.choices.printer = usual.filter(known);
        } else if self.choices.printer.as_ref().is_some_and(|p| !known(p)) {
            self.choices.printer = None;
        }
        self.printers = printers;
    }

    fn margins(&self) -> Option<EdgeSizes> {
        Some(match self.choices.margins {
            Margins::Default => EdgeSizes::all(PrintSettings::DEFAULT_MARGIN),
            Margins::None => EdgeSizes::all(0.0),
            Margins::Minimum => EdgeSizes::all(MINIMUM_MARGIN),
            Margins::Custom => {
                let (unit, most) = if self.inches {
                    (INCH, 10.0)
                } else {
                    (MM, 250.0)
                };
                let mut px = [0.0; 4];
                for (px, text) in px.iter_mut().zip(&self.choices.custom) {
                    *px = number(text, 0.0..=most)? * unit;
                }
                EdgeSizes::new(px[0], px[1], px[2], px[3])
            }
        })
    }

    fn scale(&self) -> Option<f32> {
        match &self.choices.scale {
            None => Some(1.0),
            Some(text) => number(text, 10.0..=200.0).map(|p| p / 100.0),
        }
    }

    /// How the engine is to lay the document out; `None`: a number is wrong.
    pub fn settings(&self) -> Option<PrintSettings> {
        let paper = PAPERS[self.choices.paper].1;
        let paper = match self.choices.landscape {
            true => Size::new(paper.height, paper.width),
            false => paper,
        };
        let margins = self.margins()?;
        // (Something has to be left to print on.)
        let room = paper.width - margins.left - margins.right;
        if room < 48.0 || paper.height - margins.top - margins.bottom < 48.0 {
            return None;
        }
        Some(PrintSettings {
            margins,
            backgrounds: self.choices.backgrounds,
            scale: self.scale()?,
            ..PrintSettings::new(paper)
        })
    }

    pub fn look(&self) -> Look {
        Look {
            gray: self.gray(),
            headers: self.choices.headers && self.choices.margins != Margins::None,
        }
    }

    /// PDF files are always in color.
    fn gray(&self) -> bool {
        !self.choices.color && self.choices.printer.is_some()
    }

    pub fn copies(&self) -> Option<u32> {
        let copies = self.copies.trim().parse().ok()?;
        (1..=999).contains(&copies).then_some(copies)
    }

    pub fn set_job(&mut self, job: Arc<PrintJob>) {
        self.job = Some(job);
        self.outdate();
    }

    /// The pictures show something else than what is chosen now.
    pub fn outdate(&mut self) {
        self.generation += 1;
        self.pictures.clear();
        self.asked.clear();
    }

    pub fn job(&self) -> Option<&Arc<PrintJob>> {
        self.job.as_ref()
    }

    /// The pages to print of those there are; `None`: a mistake in the field.
    pub fn selected(&self) -> Option<Vec<usize>> {
        let total = self.job.as_ref()?.pages.len();
        if self.some_pages {
            parse_pages(&self.pages, total)
        } else {
            Some((0..total).collect())
        }
    }

    /// Whether it can be printed now.
    pub fn ready(&self) -> bool {
        self.waiting == 0
            && self.settings().is_some()
            && self.copies().is_some()
            && self.selected().is_some_and(|p| !p.is_empty())
    }

    pub fn set_picture(&mut self, generation: u64, page: usize, picture: ImageRef) {
        if generation == self.generation {
            self.pictures.insert(page, picture);
        }
    }

    /// The pages shown that nobody has been asked to draw yet (from now on
    /// they are), and their width.
    pub fn wanted(&mut self, layout: &Layout) -> Vec<(usize, f32)> {
        let new = |(i, _): &&(usize, Rect)| !self.asked.contains(i);
        let wanted: Vec<_> = layout
            .pages
            .iter()
            .filter(new)
            .map(|&(i, r)| (i, r.width))
            .collect();
        self.asked.extend(wanted.iter().map(|(i, _)| *i));
        // (Pages far away do not keep their pictures.)
        let near = |i: &usize| layout.pages.iter().any(|(p, _)| p.abs_diff(*i) <= 3);
        self.pictures.retain(|i, _| near(i));
        self.asked.retain(near);
        wanted
    }

    /// The rows of the column on the right: their label and controls.
    fn rows(&self) -> Vec<(&'static str, Vec<Control>)> {
        let mut rows = vec![("Destination", vec![Control::Destination])];
        rows.push(("Pages", vec![Control::Pages]));
        if self.some_pages {
            rows.push(("", vec![Control::PagesField]));
        }
        if self.choices.printer.is_some() {
            rows.push(("Copies", vec![Control::Copies]));
        }
        rows.push(("Layout", vec![Control::Layout]));
        if self.choices.printer.is_some() {
            rows.push(("Color", vec![Control::Color]));
        }
        rows.push(("Paper size", vec![Control::Paper]));
        rows.push(("Margins", vec![Control::Margins]));
        if self.choices.margins == Margins::Custom {
            let unit = |mm, inches| if self.inches { inches } else { mm };
            let top = unit("Top, bottom (mm)", "Top, bottom (in)");
            let sides = unit("Left, right (mm)", "Left, right (in)");
            rows.push((top, vec![Control::Margin(0), Control::Margin(2)]));
            rows.push((sides, vec![Control::Margin(3), Control::Margin(1)]));
        }
        rows.push(("Scale", vec![Control::Scale]));
        if self.choices.scale.is_some() {
            rows.push(("", vec![Control::ScaleField]));
        }
        if self.choices.margins != Margins::None {
            rows.push(("Options", vec![Control::Headers]));
            rows.push(("", vec![Control::Backgrounds]));
        } else {
            rows.push(("Options", vec![Control::Backgrounds]));
        }
        rows.push(("", vec![Control::System]));
        rows
    }

    /// What Tab goes through.
    pub fn controls(&self) -> Vec<Control> {
        let mut all: Vec<Control> = self.rows().into_iter().flat_map(|(_, c)| c).collect();
        all.extend([Control::Go, Control::Cancel]);
        all
    }

    fn field(&mut self, control: Control) -> Option<&mut String> {
        Some(match control {
            Control::PagesField => &mut self.pages,
            Control::Copies => &mut self.copies,
            Control::Margin(i) => &mut self.choices.custom[i],
            Control::ScaleField => self.choices.scale.as_mut()?,
            _ => return None,
        })
    }

    fn wrong(&self, control: Control) -> bool {
        match control {
            Control::PagesField => self.job.is_some() && self.selected().is_none(),
            Control::Copies => self.copies().is_none(),
            Control::Margin(_) => self.margins().is_none() || self.settings().is_none(),
            Control::ScaleField => self.scale().is_none(),
            _ => false,
        }
    }

    pub fn focus(&mut self, control: Option<Control>) {
        self.focus = control;
        let text = control.and_then(|c| self.field(c).cloned());
        match text {
            Some(text) => {
                self.editor.focus(&text);
                self.editor.select_all();
            }
            None => self.editor.blur(),
        }
    }

    /// Whether typed text goes into a field.
    pub fn editing(&self) -> bool {
        self.editor.is_focused()
    }

    /// The entries of the list of `control`, and which is chosen.
    pub fn list(&self, control: Control) -> Vec<(String, Choice, bool)> {
        let two = |a: &str, b: &str, make: fn(bool) -> Choice, second: bool| {
            vec![
                (a.to_owned(), make(false), !second),
                (b.to_owned(), make(true), second),
            ]
        };
        match control {
            Control::Destination => {
                let mut all = vec![(
                    "Save as PDF".to_owned(),
                    Choice::Printer(None),
                    self.choices.printer.is_none(),
                )];
                all.extend(self.printers.iter().map(|p| {
                    let on = self.choices.printer.as_ref() == Some(p);
                    (p.clone(), Choice::Printer(Some(p.clone())), on)
                }));
                all
            }
            Control::Pages => two("All", "Custom", Choice::Some, self.some_pages),
            Control::Layout => two(
                "Portrait",
                "Landscape",
                Choice::Landscape,
                self.choices.landscape,
            ),
            Control::Color => two(
                "Black and white",
                "Color",
                Choice::Color,
                self.choices.color,
            ),
            Control::Paper => PAPERS
                .iter()
                .enumerate()
                .map(|(i, p)| (p.0.to_owned(), Choice::Paper(i), i == self.choices.paper))
                .collect(),
            Control::Margins => Margins::ALL
                .iter()
                .map(|&m| {
                    let on = m == self.choices.margins;
                    (m.label().to_owned(), Choice::Margins(m), on)
                })
                .collect(),
            Control::Scale => {
                let own = self.choices.scale.is_some();
                two("Default", "Custom", Choice::Scaled, own)
            }
            _ => Vec::new(),
        }
    }

    pub fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Printer(printer) => {
                self.choices.printer = printer;
                self.chosen = true;
            }
            Choice::Some(on) => {
                self.some_pages = on;
                if on {
                    self.focus(Some(Control::PagesField));
                }
                self.scroll = 0.0;
            }
            Choice::Landscape(on) => self.choices.landscape = on,
            Choice::Color(on) => self.choices.color = on,
            Choice::Paper(i) => self.choices.paper = i.min(PAPERS.len() - 1),
            Choice::Margins(m) => self.choices.margins = m,
            Choice::Scaled(on) => {
                self.choices.scale = on.then(|| "100".to_owned());
                if on {
                    self.focus(Some(Control::ScaleField));
                }
            }
        }
        if self.focus.is_some_and(|c| !self.controls().contains(&c)) {
            self.focus(None);
        }
    }

    pub fn click(&mut self, control: Control) -> Outcome {
        self.focus(Some(control));
        match control {
            Control::Headers => self.choices.headers = !self.choices.headers,
            Control::Backgrounds => self.choices.backgrounds = !self.choices.backgrounds,
            Control::System => return Outcome::System,
            Control::Cancel => return Outcome::Cancel,
            Control::Go if self.ready() => return Outcome::Go,
            Control::Go => {}
            c if !self.list(c).is_empty() => return Outcome::Open(c),
            _ => {}
        }
        Outcome::Changed
    }

    /// The text of the field with the keys has changed.
    pub fn edited(&mut self) {
        let text = self.editor.text().to_owned();
        if let Some(control) = self.focus
            && let Some(field) = self.field(control)
        {
            *field = text;
        }
    }

    pub fn editor(&mut self) -> &mut Omnibox {
        &mut self.editor
    }

    /// A key that is no typed text: Tab goes on, arrows choose, Space opens or
    /// ticks, Enter prints, Escape cancels.
    pub fn key(&mut self, key: Key, shift: bool, layout: &Layout) -> Outcome {
        match key {
            Key::Named(NamedKey::Escape) => return Outcome::Cancel,
            Key::Named(NamedKey::Enter) => {
                let control = match self.focus {
                    Some(c @ (Control::Cancel | Control::System)) => c,
                    _ => Control::Go,
                };
                return self.click(control);
            }
            Key::Named(NamedKey::Tab) => {
                let all = self.controls();
                let at = self.focus.and_then(|f| all.iter().position(|c| *c == f));
                let to = match (at, shift) {
                    (None, false) => 0,
                    (None, true) => all.len() - 1,
                    (Some(at), false) => (at + 1) % all.len(),
                    (Some(at), true) => (at + all.len() - 1) % all.len(),
                };
                self.focus(Some(all[to]));
                self.reveal(layout);
                return Outcome::Changed;
            }
            _ => {}
        }
        let page = (layout.pane.height - 40.0).max(40.0);
        let by = match (key, self.focus) {
            (Key::Character(' '), Some(c)) if !self.editing() => return self.click(c),
            (Key::Named(k @ (NamedKey::ArrowDown | NamedKey::ArrowUp)), Some(c))
                if !self.list(c).is_empty() =>
            {
                let list = self.list(c);
                let at = list.iter().position(|e| e.2).unwrap_or(0);
                let to = match k {
                    NamedKey::ArrowDown => (at + 1).min(list.len() - 1),
                    _ => at.saturating_sub(1),
                };
                let had = self.focus;
                self.choose(list[to].1.clone());
                self.focus(had);
                return Outcome::Changed;
            }
            (Key::Named(NamedKey::ArrowDown), _) => 40.0,
            (Key::Named(NamedKey::ArrowUp), _) => -40.0,
            (Key::Named(NamedKey::PageDown), _) => page,
            (Key::Named(NamedKey::PageUp), _) => -page,
            _ => return Outcome::Nothing,
        };
        self.scroll_by(by, layout);
        Outcome::Changed
    }

    /// Scroll the settings so that the control with the keys shows.
    fn reveal(&mut self, layout: &Layout) {
        let Some(focus) = self.focus else { return };
        let Some((_, r)) = layout.controls.iter().find(|(c, _)| *c == focus) else {
            return;
        };
        let view = layout.column;
        if r.y < view.y {
            self.column_scroll -= view.y - r.y + 8.0;
        } else if r.max_y() > view.max_y() && !matches!(focus, Control::Go | Control::Cancel) {
            self.column_scroll += r.max_y() - view.max_y() + 8.0;
        }
        self.column_scroll = self.column_scroll.clamp(0.0, layout.column_over);
    }

    fn scroll_by(&mut self, by: f32, layout: &Layout) {
        self.scroll = (self.scroll + by).clamp(0.0, layout.pages_over);
    }

    /// The wheel moved over `p`.
    pub fn wheel(&mut self, by: f32, p: Point, layout: &Layout) {
        if layout.column.contains(p) {
            self.column_scroll = (self.column_scroll + by).clamp(0.0, layout.column_over);
        } else {
            self.scroll_by(by, layout);
        }
    }

    /// Where everything goes in `page` (window CSS px).
    pub fn layout(&self, page: Rect) -> Layout {
        let room = Rect::new(
            page.x + 16.0,
            page.y + 16.0,
            (page.width - 32.0).max(COLUMN_W),
            (page.height - 32.0).max(200.0),
        );
        let width = room.width.min(1120.0);
        let card = Rect::new(
            (room.x + (room.width - width) / 2.0).round(),
            room.y,
            width,
            room.height.min(1000.0).floor(),
        );
        let pane_w = card.width - COLUMN_W;
        let pane = match pane_w >= MIN_PANE_W {
            true => Rect::new(card.x, card.y, pane_w, card.height),
            false => Rect::new(card.x, card.y, 0.0, 0.0),
        };
        let column_x = card.max_x() - COLUMN_W + PAD;
        let inner = COLUMN_W - 2.0 * PAD;
        let title = Rect::new(column_x, card.y + PAD, inner, 24.0);
        let foot = card.max_y() - PAD - FIELD_H;
        let column = Rect::new(
            card.max_x() - COLUMN_W,
            title.max_y() + 12.0,
            COLUMN_W,
            (foot - 16.0 - title.max_y() - 12.0).max(ROW_H),
        );
        let (mut labels, mut controls) = (Vec::new(), Vec::new());
        let rows = self.rows();
        let column_over = (rows.len() as f32 * ROW_H - column.height).max(0.0);
        let mut y = column.y - self.column_scroll.min(column_over);
        for (label, row) in rows {
            let line = Rect::new(column_x, y + (ROW_H - FIELD_H) / 2.0, inner, FIELD_H);
            if !label.is_empty() {
                labels.push((
                    label,
                    Rect {
                        width: LABEL_W,
                        ..line
                    },
                ));
            }
            let area = Rect {
                x: line.x + LABEL_W,
                width: inner - LABEL_W,
                ..line
            };
            let n = row.len() as f32;
            let w = (area.width - 8.0 * (n - 1.0)) / n;
            for (i, control) in row.into_iter().enumerate() {
                let r = match control {
                    Control::System => line,
                    _ => Rect::new(area.x + i as f32 * (w + 8.0), area.y, w, FIELD_H),
                };
                controls.push((control, r));
            }
            y += ROW_H;
        }
        let go = Rect::new(card.max_x() - PAD - BUTTON_W, foot, BUTTON_W, FIELD_H);
        let cancel = Rect::new(go.x - 8.0 - BUTTON_W, foot, BUTTON_W, FIELD_H);
        controls.push((Control::Go, go));
        controls.push((Control::Cancel, cancel));

        let mut pages = Vec::new();
        let mut pages_over = 0.0;
        if let (Some(job), true) = (&self.job, pane.width > 0.0) {
            let selected = self.selected().unwrap_or_default();
            // One page fits the pane.
            let k = ((pane.width - 2.0 * PAGE_GAP) / job.paper.width)
                .min((pane.height - 2.0 * PAGE_GAP) / job.paper.height)
                .max(0.05);
            let (w, h) = (
                (job.paper.width * k).round(),
                (job.paper.height * k).round(),
            );
            let all = selected.len() as f32 * (h + PAGE_GAP) + PAGE_GAP;
            pages_over = (all - pane.height).max(0.0);
            let scroll = self.scroll.min(pages_over);
            let x = (pane.x + (pane.width - w) / 2.0).round();
            for (n, i) in selected.into_iter().enumerate() {
                let y = (pane.y + PAGE_GAP + n as f32 * (h + PAGE_GAP) - scroll).round();
                if y < pane.max_y() && y + h > pane.y {
                    pages.push((i, Rect::new(x, y, w, h)));
                }
            }
        }
        Layout {
            card,
            pane,
            title,
            column,
            labels,
            controls,
            pages,
            pages_over,
            column_over,
        }
    }

    fn shown(&self, control: Control) -> String {
        if let Some((label, ..)) = self.list(control).into_iter().find(|e| e.2) {
            return label;
        }
        match control {
            Control::PagesField => self.pages.clone(),
            Control::Copies => self.copies.clone(),
            Control::Margin(i) => self.choices.custom[i].clone(),
            Control::ScaleField => self.choices.scale.clone().unwrap_or_default(),
            Control::Headers => "Headers and footers".to_owned(),
            Control::Backgrounds => "Background graphics".to_owned(),
            Control::System => "Print using system dialog\u{2026}".to_owned(),
            Control::Cancel => "Cancel".to_owned(),
            Control::Go if self.choices.printer.is_some() => "Print".to_owned(),
            Control::Go => "Save".to_owned(),
            Control::Destination => "Save as PDF".to_owned(),
            _ => String::new(),
        }
    }

    /// What a control is for, when it does not say so itself.
    fn purpose(&self, control: Control) -> String {
        let of_margin = ["Top", "Right", "Bottom", "Left"];
        match control {
            Control::PagesField => "Pages to print".to_owned(),
            Control::Margin(i) => format!("{} margin", of_margin[i % 4]),
            Control::ScaleField => "Scale in percent".to_owned(),
            _ => {
                let rows = self.rows();
                let row = rows.iter().find(|(_, c)| c.contains(&control));
                row.map(|r| r.0.to_owned()).unwrap_or_default()
            }
        }
    }

    /// The card for assistive technology.
    pub fn parts(&self, layout: &Layout, p: &mut Parts) {
        let card = p.dialog(Part::Print, "Print", layout.card);
        let which = (Part::Print, 1);
        let at = p.add(card, which, Role::Status, self.summary(), layout.title);
        p.node(at).states.set(States::LIVE, true);
        for (i, &(control, rect)) in layout.controls.iter().enumerate() {
            let which = (Part::Print, 0x10 + i);
            let shown = self.shown(control);
            let at = match control {
                Control::Go | Control::Cancel | Control::System => {
                    p.button(card, which, shown, rect)
                }
                Control::Headers | Control::Backgrounds => {
                    let at = p.add(card, which, Role::CheckBox, shown, rect);
                    let on = match control {
                        Control::Headers => self.choices.headers,
                        _ => self.choices.backgrounds,
                    };
                    let states = &mut p.node(at).states;
                    *states = States::CLICKABLE.with(States::TOGGLES);
                    states.set(States::ON, on);
                    at
                }
                Control::PagesField
                | Control::Copies
                | Control::Margin(_)
                | Control::ScaleField => {
                    p.value_field(card, which, &self.purpose(control), &shown, rect)
                }
                _ => {
                    let at = p.add(card, which, Role::ComboBox, self.purpose(control), rect);
                    let node = p.node(at);
                    node.value = Some(shown);
                    node.states.set(States::CLICKABLE, true);
                    at
                }
            };
            if self.focus == Some(control) {
                p.focus(at);
            }
        }
    }

    /// How much will be printed.
    pub fn summary(&self) -> String {
        if self.job.as_ref().is_some_and(|j| j.pages.is_empty()) {
            return "Nothing to print".to_owned();
        }
        match self.selected().map(|p| p.len()) {
            _ if self.job.is_none() => "Preparing\u{2026}".to_owned(),
            None => "Enter pages like 1-3, 5".to_owned(),
            Some(1) => "1 page".to_owned(),
            Some(n) => format!("{n} pages"),
        }
    }
}

/// See [`Preview::layout`].
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub card: Rect,
    /// Where the pages are.
    pub pane: Rect,
    title: Rect,
    /// Where the settings scroll.
    column: Rect,
    labels: Vec<(&'static str, Rect)>,
    controls: Vec<(Control, Rect)>,
    pages: Vec<(usize, Rect)>,
    pages_over: f32,
    column_over: f32,
}

impl Layout {
    pub fn hit(&self, p: Point) -> Option<Control> {
        let (control, _) = self.controls.iter().find(|(c, r)| {
            let fixed = matches!(c, Control::Go | Control::Cancel);
            r.contains(p) && (fixed || self.column.contains(p))
        })?;
        Some(*control)
    }

    pub fn rect(&self, control: Control) -> Option<Rect> {
        self.controls
            .iter()
            .find(|(c, _)| *c == control)
            .map(|(_, r)| *r)
    }
}

fn outline(list: &mut DisplayList, rect: Rect, width: f32, color: Color) {
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(width),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(4.0),
    });
}

fn fill(list: &mut DisplayList, rect: Rect, color: Color, radius: f32) {
    list.push(DisplayItem::Rect {
        rect,
        color,
        radii: CornerRadii::uniform(radius),
    });
}

/// The preview's display list (rasterize with `scroll = card.origin()`).
pub fn build(
    preview: &Preview,
    layout: &Layout,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let mut list = DisplayList::new(layout.card.size(), theme.surface);
    let font = &fonts.omnibox;
    if layout.pane.width > 0.0 {
        list.push(DisplayItem::PushClip {
            rect: layout.pane,
            radii: CornerRadii::ZERO,
        });
        fill(&mut list, layout.pane, theme.omnibox, 0.0);
        for (i, r) in &layout.pages {
            match preview.pictures.get(i) {
                Some(picture) => list.push(DisplayItem::Image {
                    rect: *r,
                    image: picture.clone(),
                    fit: ObjectFit::Fill,
                    position: Default::default(),
                    opacity: 1.0,
                }),
                None => fill(&mut list, *r, Color::WHITE, 0.0),
            }
            outline_page(&mut list, *r, theme.surface_line);
        }
        list.push(DisplayItem::PopClip);
        let edge = Rect::new(
            layout.pane.max_x() - 1.0,
            layout.pane.y,
            1.0,
            layout.pane.height,
        );
        fill(&mut list, edge, theme.surface_line, 0.0);
    }
    let t = layout.title;
    push_text(
        &mut list,
        text,
        "Print",
        &fonts.bold,
        t.x,
        t,
        theme.surface_text,
    );
    let summary = text.shape(&preview.summary(), &fonts.small);
    let x = t.max_x() - summary.width;
    push_shaped(&mut list, &summary, &fonts.small, x, t, theme.surface_muted);

    list.push(DisplayItem::PushClip {
        rect: layout.column,
        radii: CornerRadii::ZERO,
    });
    for (label, r) in &layout.labels {
        let shaped = ellipsize(text, label, font, r.width - 8.0);
        push_shaped(&mut list, &shaped, font, r.x, *r, theme.surface_muted);
    }
    for &(control, r) in &layout.controls {
        if control == Control::Go {
            list.push(DisplayItem::PopClip);
        }
        draw_control(&mut list, preview, control, r, text, theme, fonts);
    }
    list.push(DisplayItem::Border {
        rect: layout.card,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    list
}

fn outline_page(list: &mut DisplayList, r: Rect, color: Color) {
    list.push(DisplayItem::Border {
        rect: Rect::new(r.x - 1.0, r.y - 1.0, r.width + 2.0, r.height + 2.0),
        widths: Edges::all(1.0),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
}

fn draw_control(
    list: &mut DisplayList,
    preview: &Preview,
    control: Control,
    r: Rect,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) {
    let font = &fonts.omnibox;
    let hover = preview.hover == Some(control);
    let focused = preview.focus == Some(control);
    let shown = preview.shown(control);
    let ring = |list: &mut DisplayList, r: Rect| {
        if focused {
            outline(list, r, 2.0, theme.accent);
        }
    };
    match control {
        Control::Headers | Control::Backgrounds => {
            let on = match control {
                Control::Headers => preview.choices.headers,
                _ => preview.choices.backgrounds,
            };
            let tick = Rect::new(r.x, r.y + 8.0, 16.0, 16.0);
            if on {
                fill(list, tick, theme.accent, 2.0);
                list.push(DisplayItem::Icon {
                    rect: Rect::new(tick.x + 2.0, tick.y + 2.0, 12.0, 12.0),
                    icon: Icon::Check,
                    color: theme.highlight_text,
                });
            } else {
                let color = if hover {
                    theme.surface_text
                } else {
                    theme.surface_muted
                };
                outline(list, tick, 1.0, color);
            }
            ring(list, Rect::new(tick.x - 3.0, tick.y - 3.0, 22.0, 22.0));
            let at = Rect::new(r.x + 24.0, r.y, r.width - 24.0, r.height);
            let shaped = ellipsize(text, &shown, font, at.width);
            push_shaped(list, &shaped, font, at.x, at, theme.surface_text);
        }
        Control::System => {
            let shaped = text.shape(&shown, font);
            let color = if hover || focused {
                theme.surface_text
            } else {
                theme.accent
            };
            push_shaped(list, &shaped, font, r.x, r, color);
            ring(
                list,
                Rect::new(r.x - 4.0, r.y + 2.0, shaped.width + 8.0, r.height - 4.0),
            );
        }
        Control::Go | Control::Cancel => {
            let go = control == Control::Go;
            let color = if go && preview.ready() {
                fill(list, r, theme.accent, 4.0);
                theme.highlight_text
            } else {
                if hover && !go {
                    fill(list, r, theme.button_hover, 4.0);
                }
                outline(list, r, 1.0, theme.surface_line);
                if go {
                    theme.surface_muted
                } else {
                    theme.surface_text
                }
            };
            push_centered(list, text, &shown, font, r, color);
            if focused {
                let around = Rect::new(r.x - 3.0, r.y - 3.0, r.width + 6.0, r.height + 6.0);
                outline(list, around, 2.0, theme.accent);
            }
        }
        _ if preview.list(control).is_empty() => {
            let wrong = preview.wrong(control);
            let line = if wrong {
                theme.capture
            } else {
                theme.surface_line
            };
            outline(list, r, 1.0, line);
            if focused && !wrong {
                ring(list, r);
            }
            let area = Rect::new(r.x + 8.0, r.y, r.width - 16.0, r.height);
            if focused && preview.editor.is_focused() {
                list.push(DisplayItem::PushClip {
                    rect: area,
                    radii: CornerRadii::ZERO,
                });
                let fg = theme.surface_text;
                draw_field_text(list, text, &preview.editor, area, font, true, fg, theme);
                list.push(DisplayItem::PopClip);
            } else {
                let hint = control == Control::PagesField && shown.is_empty();
                let (shown, color) = match hint {
                    true => ("1-3, 5", theme.surface_muted),
                    false => (shown.as_str(), theme.surface_text),
                };
                let shaped = ellipsize(text, shown, font, area.width);
                push_shaped(list, &shaped, font, area.x, area, color);
            }
        }
        _ => {
            if hover {
                fill(list, r, theme.button_hover, 4.0);
            }
            outline(list, r, 1.0, theme.surface_line);
            ring(list, r);
            let area = Rect::new(r.x + 8.0, r.y, r.width - 32.0, r.height);
            let shaped = ellipsize(text, &shown, font, area.width);
            push_shaped(list, &shaped, font, area.x, area, theme.surface_text);
            let c = Point::new(r.max_x() - 14.0, r.y + r.height / 2.0);
            push_chevron(list, c, false, theme.surface_muted);
        }
    }
}

/// Date and title above, address and page number below each page of `job`,
/// where the margins have room for them.
pub fn dress(
    job: &mut PrintJob,
    date: &str,
    url: &str,
    text: &dyn TextSystem,
    font: &FontDescriptor,
) {
    let total = job.pages.len();
    let note = |i: usize| {
        let number = format!("{}/{total}", i + 1);
        [date, &job.title, url, &number].map(str::to_owned)
    };
    job.notes = (0..total).map(note).collect();
    job.marks = marks(job, text, font);
}

/// [`PrintJob::marks`] for its notes.
pub fn marks(job: &PrintJob, text: &dyn TextSystem, font: &FontDescriptor) -> Vec<DisplayList> {
    let mut font = font.clone();
    font.size = 8.0 * 96.0 / 72.0;
    let (paper, area) = (job.paper, job.area);
    let (left, right) = (area.x.max(20.0), area.max_x().min(paper.width - 20.0));
    let line_h = font.size * 1.4;
    let below = paper.height - area.max_y();
    let one = |[date, title, url, number]: &[String; 4]| {
        let mut list = DisplayList::new(paper, Color::TRANSPARENT);
        let mut row = |y: f32, start: &str, end: &str| {
            let end = ellipsize(text, end, &font, (right - left) * 0.7);
            let start = ellipsize(text, start, &font, right - left - end.width - 16.0);
            let r = Rect::new(left, y, right - left, line_h);
            push_shaped(&mut list, &start, &font, left, r, Color::BLACK);
            push_shaped(&mut list, &end, &font, right - end.width, r, Color::BLACK);
        };
        if area.y >= line_h + 4.0 {
            row((area.y - line_h) / 2.0, date, title);
        }
        if below >= line_h + 4.0 {
            row(paper.height - (below + line_h) / 2.0, url, number);
        }
        list
    };
    job.notes.iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(pages: usize) -> Arc<PrintJob> {
        Arc::new(PrintJob {
            list: Arc::default(),
            paper: PrintSettings::A4,
            area: Rect::new(40.0, 40.0, 700.0, 1000.0),
            scale: 1.0,
            pages: (0..pages)
                .map(|i| (i as f32 * 1000.0, (i + 1) as f32 * 1000.0))
                .collect(),
            heads: Vec::new(),
            marks: Vec::new(),
            notes: Vec::new(),
            title: "T".into(),
            links: Vec::new(),
        })
    }

    fn preview(pages: usize) -> Preview {
        let mut p = Preview::new(TabId(1), Choices::new(false), false);
        p.set_job(job(pages));
        p
    }

    fn page() -> Rect {
        Rect::new(0.0, 76.0, 1200.0, 700.0)
    }

    #[test]
    fn page_numbers_are_understood() {
        assert_eq!(parse_pages("1-3, 5", 9), Some(vec![0, 1, 2, 4]));
        assert_eq!(parse_pages("5,2,2", 9), Some(vec![1, 4]));
        assert_eq!(parse_pages("8-", 9), Some(vec![7, 8]));
        assert_eq!(parse_pages("-2", 9), Some(vec![0, 1]));
        assert_eq!(parse_pages("8-20", 9), Some(vec![7, 8]));
        for wrong in ["", "0", "3-1", "10", "a", "1-2-3", "-", "1;2"] {
            assert_eq!(parse_pages(wrong, 9), None, "{wrong}");
        }
    }

    #[test]
    fn choices_make_the_settings() {
        let mut p = preview(2);
        assert_eq!(p.settings(), Some(PrintSettings::new(PrintSettings::A4)));
        p.choose(Choice::Landscape(true));
        p.choose(Choice::Scaled(true));
        p.editor().focus("50");
        p.edited();
        let s = p.settings().unwrap();
        assert!(s.paper.width > s.paper.height && s.scale == 0.5);
        p.choose(Choice::Margins(Margins::Custom));
        assert!((p.settings().unwrap().margins.top - 10.0 * MM).abs() < 0.01);
        p.focus(Some(Control::Margin(3)));
        p.editor().focus("290");
        p.edited();
        assert!(p.settings().is_none() && !p.ready());
        p.choose(Choice::Margins(Margins::None));
        assert!(p.ready() && !p.controls().contains(&Control::Headers));
        // The field with the keys is gone.
        assert_eq!(p.focus, None);
    }

    #[test]
    fn the_usual_printer_is_offered_until_one_is_chosen() {
        let mut p = preview(1);
        let all = || vec!["A".to_owned(), "B".to_owned()];
        assert!(!p.look().gray);
        p.set_printers(all(), Some("B".into()));
        assert_eq!(p.choices.printer.as_deref(), Some("B"));
        p.choose(Choice::Color(false));
        assert!(p.look().gray);
        p.choose(Choice::Printer(None));
        assert!(!p.look().gray, "PDFs are in color");
        p.set_printers(all(), Some("B".into()));
        assert_eq!(p.choices.printer, None);
    }

    #[test]
    fn keys_reach_everything() {
        let mut p = preview(3);
        let tab = Key::Named(NamedKey::Tab);
        for expected in p.controls() {
            let layout = p.layout(page());
            assert_eq!(p.key(tab, false, &layout), Outcome::Changed);
            assert_eq!(p.focus, Some(expected));
        }
        let layout = p.layout(page());
        p.focus(Some(Control::Layout));
        p.key(Key::Named(NamedKey::ArrowDown), false, &layout);
        assert!(p.choices.landscape);
        assert_eq!(
            p.key(Key::Character(' '), false, &layout),
            Outcome::Open(Control::Layout)
        );
        assert_eq!(
            p.key(Key::Named(NamedKey::Enter), false, &layout),
            Outcome::Go
        );
        p.waiting = 1;
        assert_ne!(
            p.key(Key::Named(NamedKey::Enter), false, &layout),
            Outcome::Go
        );
        assert_eq!(
            p.key(Key::Named(NamedKey::Escape), false, &layout),
            Outcome::Cancel
        );
    }

    #[test]
    fn everything_lies_in_the_card() {
        let mut p = preview(40);
        p.choose(Choice::Some(true));
        p.editor().focus("2-");
        p.edited();
        for size in [(1920.0, 1000.0), (1000.0, 600.0), (420.0, 400.0)] {
            let page = Rect::new(0.0, 76.0, size.0, size.1);
            let l = p.layout(page);
            assert!(l.card.max_x() <= page.max_x() && l.card.max_y() <= page.max_y());
            for (c, r) in &l.controls {
                assert!(r.x >= l.card.x && r.max_x() <= l.card.max_x(), "{c:?}");
            }
            for (_, r) in &l.pages {
                assert!(r.x >= l.pane.x && r.max_x() <= l.pane.max_x());
            }
            assert_eq!(
                l.pages.first().map(|p| p.0),
                (l.pane.width > 0.0).then_some(1)
            );
            // Buttons stay where they are, however short the window.
            assert_eq!(
                l.hit(l.rect(Control::Go).unwrap().origin()),
                Some(Control::Go)
            );
        }
        // The last page can be scrolled to; pictures are asked for once.
        let l = p.layout(page());
        assert_eq!(p.wanted(&l).len(), l.pages.len());
        assert!(p.wanted(&l).is_empty());
        p.wheel(1e9, Point::new(l.pane.x + 5.0, l.pane.y + 5.0), &l);
        let l = p.layout(page());
        assert_eq!(l.pages.last().map(|p| p.0), Some(39));
        assert!(!p.wanted(&l).is_empty());
    }
}
