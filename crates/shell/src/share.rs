//! Sharing the screen, shell side: the picker a page's `getDisplayMedia()`
//! opens (window-free model, layout and drawing) and the texts of the bar
//! shown while something is shared. `app_share` connects them to windows,
//! tabs and [`lumen_media::capture::display`].
//!
//! The page has no say in what is on offer beyond the hints of
//! [`Options`](lumen_common::display_capture::Options). Nothing is chosen
//! beforehand, "Share" works only after a choice, and for half a second
//! after the picker appeared it takes no answer: a click or key meant for
//! the page must not share anything.

use std::time::{Duration, Instant};

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, Icon};
use lumen_common::display_capture::{Request, Surface};
use lumen_common::image::ImageRef;
use lumen_common::msg::{Key, NamedKey, TabId};
use lumen_common::permissions::display_origin;
use lumen_common::style::{BorderStyle, LengthPercentage, ObjectFit};
use lumen_common::text::TextSystem;
use lumen_common::{Edges, Point, Rect};
use lumen_media::capture::display::Target;

use crate::chrome::{Fonts, ellipsize, push_centered, push_shaped, push_text};
use crate::theme::Theme;

/// No answer is taken before the user can have seen the picker.
pub const TOO_SOON: Duration = Duration::from_millis(500);

const PAD: f32 = 24.0;
const GAP: f32 = 16.0;
const CELL_W: f32 = 192.0;
const CELL_H: f32 = 144.0;
const CELL_PAD: f32 = 8.0;
const LABEL_H: f32 = 20.0;
const BUTTON_H: f32 = 32.0;
const ROWS: usize = 2;
const COLUMNS: usize = 3;
/// Size previews are taken at: twice the cell's, for scaled displays.
pub const PREVIEW: (u32, u32) = (352, 200);

/// What an entry stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Tab(TabId),
    Target(Target),
}

impl Source {
    pub fn surface(&self) -> Surface {
        match self {
            Source::Tab(_) => Surface::Browser,
            Source::Target(t) => t.surface,
        }
    }

    fn same(&self, other: &Source) -> bool {
        match (self, other) {
            (Source::Tab(a), Source::Tab(b)) => a == b,
            (Source::Target(a), Source::Target(b)) => (a.surface, a.id) == (b.surface, b.id),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub source: Source,
    pub title: String,
    pub preview: Option<ImageRef>,
}

/// What is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Pane(Surface),
    Entry(usize),
    Audio,
    Cancel,
    Share,
    /// The rest of the picker.
    Card,
}

/// What a click or key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Changed,
    Cancel,
    Share,
}

/// One open picker.
#[derive(Debug)]
pub struct Picker {
    /// Unique in the process.
    pub id: u64,
    /// The tab whose page asked.
    pub tab: TabId,
    pub request: Request,
    entries: Vec<Entry>,
    /// The system was asked what there is.
    listed: bool,
    pane: Surface,
    chosen: Option<Source>,
    audio: bool,
    /// Whether the system's sound can be had.
    sound: bool,
    /// First row shown.
    row: usize,
    pub hover: Option<Hit>,
    pub pressed: Option<Hit>,
    /// Since when the user sees it.
    shown: Option<Instant>,
    /// Goes with the picker: whoever makes previews looks at it.
    pub alive: std::sync::Arc<()>,
}

impl Picker {
    pub fn new(id: u64, tab: TabId, request: Request, sound: bool) -> Picker {
        let mut picker = Picker {
            id,
            tab,
            request,
            entries: Vec::new(),
            listed: false,
            pane: Surface::Browser,
            chosen: None,
            audio: false,
            sound,
            row: 0,
            hover: None,
            pressed: None,
            shown: None,
            alive: std::sync::Arc::new(()),
        };
        let prefer = picker.request.options.prefer;
        if let Some(pane) = prefer.filter(|p| picker.panes().contains(p)) {
            picker.pane = pane;
        }
        picker
    }

    pub fn panes(&self) -> &'static [Surface] {
        let options = &self.request.options;
        if options.this_tab {
            &[Surface::Browser]
        } else if options.monitors {
            &[Surface::Browser, Surface::Window, Surface::Monitor]
        } else {
            &[Surface::Browser, Surface::Window]
        }
    }

    /// Whether `tab` is on offer.
    pub fn offers_tab(&self, tab: TabId) -> bool {
        let options = &self.request.options;
        let own = tab == self.tab;
        if options.this_tab {
            own
        } else {
            !own || options.offer_self
        }
    }

    /// Whether screens and windows have to be listed.
    pub fn lists_targets(&self) -> bool {
        self.panes().len() > 1
    }

    /// Replace the entries that are tabs, or those that are not. Previews
    /// and the choice stay with what is still there.
    pub fn offer(&mut self, tabs: bool, now: Vec<(Source, String)>) {
        self.listed |= !tabs;
        let is_tab = |s: &Source| matches!(s, Source::Tab(_));
        let mut old = Vec::new();
        for entry in std::mem::take(&mut self.entries) {
            if is_tab(&entry.source) == tabs {
                old.push(entry);
            } else {
                self.entries.push(entry);
            }
        }
        for (source, title) in now {
            let known = old.iter_mut().find(|e| e.source.same(&source));
            let preview = known.and_then(|e| e.preview.take());
            self.entries.push(Entry {
                source,
                title,
                preview,
            });
        }
        let entries = &self.entries;
        if (self.chosen.as_ref()).is_some_and(|c| !entries.iter().any(|e| e.source.same(c))) {
            self.chosen = None;
        }
    }

    pub fn set_preview(&mut self, source: &Source, image: ImageRef) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.source.same(source)) {
            e.preview = Some(image);
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entries of the pane shown.
    fn here(&self) -> Vec<usize> {
        let all = self.entries.iter().enumerate();
        all.filter(|(_, e)| e.source.surface() == self.pane)
            .map(|(i, _)| i)
            .collect()
    }

    /// The user sees it from now on (again).
    pub fn seen(&mut self, now: Instant) {
        self.shown.get_or_insert(now);
    }

    pub fn unseen(&mut self) {
        self.shown = None;
        self.pressed = None;
    }

    fn too_soon(&self, now: Instant) -> bool {
        self.shown.is_none_or(|at| now - at < TOO_SOON)
    }

    fn offers_audio(&self) -> bool {
        self.sound && self.pane == Surface::Monitor && self.request.options.system_audio
    }

    /// What was chosen, its title and whether with the system's sound.
    pub fn choice(&self) -> Option<(&Source, &str, bool)> {
        let chosen = self.chosen.as_ref()?;
        let entry = self.entries.iter().find(|e| e.source.same(chosen))?;
        let audio = self.audio && self.offers_audio();
        Some((&entry.source, &entry.title, audio))
    }

    fn show_pane(&mut self, pane: Surface) {
        if self.pane != pane {
            self.pane = pane;
            self.row = 0;
            // (A choice nobody sees is no choice.)
            self.chosen = None;
        }
    }

    pub fn click(&mut self, hit: Hit, now: Instant) -> Outcome {
        if self.too_soon(now) {
            return Outcome::Nothing;
        }
        match hit {
            Hit::Pane(pane) => self.show_pane(pane),
            Hit::Entry(i) => {
                let Some(entry) = self.entries.get(i) else {
                    return Outcome::Nothing;
                };
                self.chosen = Some(entry.source.clone());
            }
            Hit::Audio => self.audio = !self.audio,
            Hit::Cancel => return Outcome::Cancel,
            Hit::Share if self.choice().is_some() => return Outcome::Share,
            Hit::Share | Hit::Card => return Outcome::Nothing,
        }
        Outcome::Changed
    }

    /// A key while the picker is shown: Tab changes the pane, arrows
    /// choose, Space turns the sound on, Enter shares, Escape cancels.
    pub fn key(&mut self, key: Key, shift: bool, columns: usize, now: Instant) -> Outcome {
        if self.too_soon(now) {
            return Outcome::Nothing;
        }
        let step: isize = match key {
            Key::Named(NamedKey::Escape) => return Outcome::Cancel,
            Key::Named(NamedKey::Enter) => return self.click(Hit::Share, now),
            Key::Named(NamedKey::Tab) => {
                let panes = self.panes();
                let at = panes.iter().position(|p| *p == self.pane).unwrap_or(0);
                let by = if shift { panes.len() - 1 } else { 1 };
                self.show_pane(panes[(at + by) % panes.len()]);
                return Outcome::Changed;
            }
            Key::Character(' ') if self.offers_audio() => return self.click(Hit::Audio, now),
            Key::Named(NamedKey::ArrowRight) => 1,
            Key::Named(NamedKey::ArrowLeft) => -1,
            Key::Named(NamedKey::ArrowDown) => columns as isize,
            Key::Named(NamedKey::ArrowUp) => -(columns as isize),
            _ => return Outcome::Nothing,
        };
        let here = self.here();
        let chosen = self.chosen.as_ref();
        let at = chosen.and_then(|c| here.iter().position(|&i| self.entries[i].source.same(c)));
        let to = match at {
            None => 0,
            Some(at) => at.saturating_add_signed(step),
        };
        let Some(&i) = here.get(to.min(here.len().saturating_sub(1))) else {
            return Outcome::Nothing;
        };
        self.chosen = Some(self.entries[i].source.clone());
        let row = to.min(here.len() - 1) / columns.max(1);
        self.row = self.row.clamp(row.saturating_sub(ROWS - 1), row);
        Outcome::Changed
    }

    /// Scroll the entries by rows; whether they moved.
    pub fn scroll(&mut self, rows: isize, layout: &Layout) -> bool {
        let last = self.here().len().div_ceil(layout.columns);
        let last = last.saturating_sub(layout.rows);
        let to = self.row.saturating_add_signed(rows).min(last);
        std::mem::replace(&mut self.row, to) != to
    }

    /// Where everything goes, in the middle of `page` (window CSS px).
    pub fn layout(&self, page: Rect) -> Layout {
        let fits = |room: f32, cell: f32, most: usize| {
            (((room + GAP) / (cell + GAP)) as usize).clamp(1, most)
        };
        let columns = fits(page.width - 2.0 * PAD - 16.0, CELL_W, COLUMNS);
        let head = PAD + 24.0 + 4.0 + 20.0 + GAP + BUTTON_H + GAP;
        let foot = GAP + BUTTON_H + PAD;
        let rows = fits(page.height - head - foot - 16.0, CELL_H, ROWS);
        let span = |n: usize, cell: f32| n as f32 * (cell + GAP) - GAP;
        let grid_w = span(columns, CELL_W);
        let grid_h = span(rows, CELL_H);
        let w = grid_w + 2.0 * PAD;
        let h = head + grid_h + foot;
        let snap = |v: f32| (v / 4.0).round() * 4.0;
        let x = page.x + snap(((page.width - w) / 2.0).max(0.0));
        let y = page.y + snap(((page.height - h) / 2.0).max(0.0));
        let inner = x + PAD;
        let mut panes = Vec::new();
        if self.panes().len() > 1 {
            let mut at = inner;
            for &pane in self.panes() {
                let width = if pane == Surface::Monitor {
                    120.0
                } else {
                    88.0
                };
                panes.push((pane, Rect::new(at, y + 88.0, width, BUTTON_H)));
                at += width;
            }
        }
        let top = y + head;
        let cells = self
            .here()
            .into_iter()
            .skip(self.row * columns)
            .take(rows * columns)
            .enumerate()
            .map(|(n, i)| {
                let (column, row) = (n % columns, n / columns);
                let cx = inner + column as f32 * (CELL_W + GAP);
                let cy = top + row as f32 * (CELL_H + GAP);
                (i, Rect::new(cx, cy, CELL_W, CELL_H))
            })
            .collect();
        let buttons = top + grid_h + GAP;
        let right = x + w - PAD;
        let share = Rect::new(right - 88.0, buttons, 88.0, BUTTON_H);
        let cancel = Rect::new(share.x - 8.0 - 88.0, buttons, 88.0, BUTTON_H);
        let audio = self
            .offers_audio()
            .then(|| Rect::new(inner, buttons, cancel.x - GAP - inner, BUTTON_H));
        Layout {
            card: Rect::new(x, y, w, h),
            title: Rect::new(inner, y + PAD, grid_w, 24.0),
            note: Rect::new(inner, y + PAD + 28.0, grid_w, 20.0),
            panes,
            grid: Rect::new(inner, top, grid_w, grid_h),
            cells,
            columns,
            rows,
            audio,
            cancel,
            share,
        }
    }

    fn title(&self) -> &'static str {
        if self.request.options.this_tab {
            "Share this tab"
        } else {
            "Choose what to share"
        }
    }

    fn empty(&self) -> &'static str {
        match self.pane {
            Surface::Browser => "No other tabs are open",
            _ if !self.listed => "",
            Surface::Window => "No windows are open",
            Surface::Monitor => "No screen was found",
        }
    }
}

/// See [`Picker::layout`].
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub card: Rect,
    title: Rect,
    note: Rect,
    panes: Vec<(Surface, Rect)>,
    grid: Rect,
    /// Entries by index.
    cells: Vec<(usize, Rect)>,
    pub columns: usize,
    rows: usize,
    audio: Option<Rect>,
    cancel: Rect,
    share: Rect,
}

impl Layout {
    pub fn hit(&self, p: Point) -> Option<Hit> {
        if !self.card.contains(p) {
            return None;
        }
        if let Some((pane, _)) = self.panes.iter().find(|(_, r)| r.contains(p)) {
            return Some(Hit::Pane(*pane));
        }
        if let Some((i, _)) = self.cells.iter().find(|(_, r)| r.contains(p)) {
            return Some(Hit::Entry(*i));
        }
        Some(if self.audio.is_some_and(|r| r.contains(p)) {
            Hit::Audio
        } else if self.cancel.contains(p) {
            Hit::Cancel
        } else if self.share.contains(p) {
            Hit::Share
        } else {
            Hit::Card
        })
    }
}

fn pane_label(pane: Surface) -> &'static str {
    match pane {
        Surface::Browser => "Tabs",
        Surface::Window => "Windows",
        Surface::Monitor => "Entire screen",
    }
}

fn outline(list: &mut DisplayList, rect: Rect, width: f32, color: lumen_common::style::Color) {
    list.push(DisplayItem::Border {
        rect,
        widths: Edges::all(width),
        colors: Edges::all(color),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::uniform(4.0),
    });
}

/// The picker's display list (rasterize with `scroll = card.origin()`).
pub fn build(
    picker: &Picker,
    layout: &Layout,
    text: &dyn TextSystem,
    theme: &Theme,
    fonts: &Fonts,
) -> DisplayList {
    let mut list = DisplayList::new(layout.card.size(), theme.surface);
    list.push(DisplayItem::Border {
        rect: layout.card,
        widths: Edges::all(1.0),
        colors: Edges::all(theme.surface_line),
        styles: Edges::all(BorderStyle::Solid),
        radii: CornerRadii::ZERO,
    });
    let hover = |hit: Hit| picker.hover == Some(hit);
    let fill = |list: &mut DisplayList, rect, color| {
        list.push(DisplayItem::Rect {
            rect,
            color,
            radii: CornerRadii::uniform(4.0),
        });
    };
    let t = layout.title;
    push_text(
        &mut list,
        text,
        picker.title(),
        &fonts.bold,
        t.x,
        t,
        theme.surface_text,
    );
    let site = display_origin(&picker.request.origin);
    let line = |list: &mut DisplayList, s: &str, r: Rect, color| {
        let shaped = ellipsize(text, s, &fonts.omnibox, r.width);
        push_shaped(list, &shaped, &fonts.omnibox, r.x, r, color);
    };
    let note = format!("{site} will see everything you share");
    line(&mut list, &note, layout.note, theme.surface_muted);
    for &(pane, r) in &layout.panes {
        let shown = pane == picker.pane;
        if hover(Hit::Pane(pane)) && !shown {
            fill(&mut list, r, theme.button_hover);
        }
        let color = if shown {
            theme.surface_text
        } else {
            theme.surface_muted
        };
        push_centered(&mut list, text, pane_label(pane), &fonts.omnibox, r, color);
        list.push(DisplayItem::Rect {
            rect: Rect::new(r.x, r.max_y() - 2.0, r.width, 2.0),
            color: if shown {
                theme.accent
            } else {
                theme.surface_line
            },
            radii: CornerRadii::ZERO,
        });
    }
    if layout.cells.is_empty() {
        let text_at = layout.grid;
        push_centered(
            &mut list,
            text,
            picker.empty(),
            &fonts.omnibox,
            text_at,
            theme.surface_muted,
        );
    }
    for &(i, cell) in &layout.cells {
        let entry = &picker.entries[i];
        let chosen = picker
            .chosen
            .as_ref()
            .is_some_and(|c| c.same(&entry.source));
        if hover(Hit::Entry(i)) {
            fill(&mut list, cell, theme.button_hover);
        }
        let picture = Rect::new(
            cell.x + CELL_PAD,
            cell.y + CELL_PAD,
            cell.width - 2.0 * CELL_PAD,
            cell.height - LABEL_H - 3.0 * CELL_PAD,
        );
        fill(&mut list, picture, theme.omnibox);
        if let Some(image) = &entry.preview {
            list.push(DisplayItem::Image {
                rect: picture,
                image: image.clone(),
                fit: ObjectFit::Contain,
                position: (
                    LengthPercentage::Percent(0.5),
                    LengthPercentage::Percent(0.5),
                ),
                opacity: 1.0,
            });
        }
        let label = Rect::new(
            picture.x,
            picture.max_y() + CELL_PAD,
            picture.width,
            LABEL_H,
        );
        line(&mut list, &entry.title, label, theme.surface_text);
        if chosen {
            outline(&mut list, cell, 2.0, theme.accent);
        }
    }
    if let Some(r) = layout.audio {
        let tick = Rect::new(r.x, r.y + 8.0, 16.0, 16.0);
        if picker.audio {
            fill(&mut list, tick, theme.accent);
            list.push(DisplayItem::Icon {
                rect: Rect::new(tick.x + 3.0, tick.y + 3.0, 10.0, 10.0),
                icon: Icon::Check,
                color: theme.highlight_text,
            });
        } else {
            let color = if hover(Hit::Audio) {
                theme.surface_text
            } else {
                theme.surface_muted
            };
            outline(&mut list, tick, 1.0, color);
        }
        let label = Rect::new(r.x + 24.0, r.y, r.width - 24.0, r.height);
        line(
            &mut list,
            "Also share the sound of other programs",
            label,
            theme.surface_text,
        );
    }
    if hover(Hit::Cancel) {
        fill(&mut list, layout.cancel, theme.button_hover);
    }
    outline(&mut list, layout.cancel, 1.0, theme.surface_line);
    push_centered(
        &mut list,
        text,
        "Cancel",
        &fonts.omnibox,
        layout.cancel,
        theme.surface_text,
    );
    let label = if picker.choice().is_some() {
        fill(&mut list, layout.share, theme.accent);
        theme.highlight_text
    } else {
        outline(&mut list, layout.share, 1.0, theme.surface_line);
        theme.surface_muted
    };
    push_centered(
        &mut list,
        text,
        "Share",
        &fonts.omnibox,
        layout.share,
        label,
    );
    list
}

/// The line of the bar about one share. `own`: the shared tab is the one that
/// shares it.
pub fn describe(origin: &str, surface: Surface, title: &str, own: bool) -> String {
    let site = display_origin(origin);
    match surface {
        Surface::Monitor => format!("{site} is sharing your screen"),
        Surface::Window => format!("{site} is sharing the window “{title}”"),
        Surface::Browser if own => format!("{site} is sharing its own tab"),
        Surface::Browser => format!("{site} is sharing the tab “{title}”"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::display_capture::{Answer, Options};

    const PAGE: Rect = Rect {
        x: 0.0,
        y: 76.0,
        width: 1280.0,
        height: 724.0,
    };

    fn picker(options: Options) -> Picker {
        let request = Request {
            origin: "https://meet.test".into(),
            options,
            answer: Answer::new(|_| {}),
        };
        let mut p = Picker::new(1, TabId(1), request, true);
        let tabs = [2, 3].map(|i| (Source::Tab(TabId(i)), format!("Tab {i}")));
        p.offer(true, tabs.to_vec());
        p.offer(
            false,
            vec![target(Surface::Window, 7), target(Surface::Monitor, 1)],
        );
        p
    }

    fn target(surface: Surface, id: isize) -> (Source, String) {
        let title = format!("{} {id}", surface.as_str());
        let target = Target {
            surface,
            id,
            title: title.clone(),
        };
        (Source::Target(target), title)
    }

    fn all() -> Options {
        Options {
            audio: true,
            system_audio: true,
            monitors: true,
            ..Options::default()
        }
    }

    #[test]
    fn nothing_is_shared_without_a_choice_or_right_after_it_opened() {
        let mut p = picker(all());
        let opened = Instant::now();
        let later = opened + TOO_SOON;
        assert!(p.choice().is_none(), "nothing is chosen beforehand");
        assert_eq!(p.click(Hit::Entry(0), later), Outcome::Nothing, "not seen");
        p.seen(opened);
        p.seen(later);
        let early = later - Duration::from_millis(1);
        for hit in [Hit::Entry(0), Hit::Share, Hit::Cancel] {
            assert_eq!(p.click(hit, early), Outcome::Nothing);
        }
        let enter = Key::Named(NamedKey::Enter);
        assert_eq!(p.key(enter, false, 3, early), Outcome::Nothing);
        assert_eq!(p.click(Hit::Share, later), Outcome::Nothing, "no choice");
        assert_eq!(p.click(Hit::Entry(1), later), Outcome::Changed);
        assert_eq!(p.choice().unwrap().1, "Tab 3");
        // Shown again after another tab was in front: from the start.
        p.unseen();
        p.seen(later);
        assert_eq!(p.click(Hit::Share, later), Outcome::Nothing);
        assert_eq!(p.click(Hit::Share, later + TOO_SOON), Outcome::Share);
    }

    #[test]
    fn a_choice_ends_with_its_pane_and_with_what_was_chosen() {
        let mut p = picker(all());
        let now = Instant::now() + TOO_SOON;
        p.seen(now - TOO_SOON);
        p.click(Hit::Pane(Surface::Monitor), now);
        let layout = p.layout(PAGE);
        assert!(layout.audio.is_some());
        assert_eq!(
            p.click(Hit::Entry(layout.cells[0].0), now),
            Outcome::Changed
        );
        p.click(Hit::Audio, now);
        assert!(p.choice().unwrap().2, "with sound");
        p.click(Hit::Pane(Surface::Window), now);
        assert!(p.choice().is_none() && p.layout(PAGE).audio.is_none());
        assert_eq!(
            p.key(Key::Named(NamedKey::ArrowDown), false, 3, now),
            Outcome::Changed
        );
        assert_eq!(p.choice().map(|c| (c.1, c.2)), Some(("window 7", false)));
        p.offer(false, vec![target(Surface::Window, 8)]);
        assert!(p.choice().is_none(), "the window closed");
    }

    #[test]
    fn the_page_shapes_what_is_offered() {
        assert_eq!(picker(all()).pane, Surface::Browser);
        let p = picker(Options {
            prefer: Some(Surface::Monitor),
            monitors: false,
            ..all()
        });
        assert_eq!((p.pane, p.panes().len()), (Surface::Browser, 2));
        assert!(!p.offers_tab(TabId(1)) && p.offers_tab(TabId(2)));
        let p = picker(Options {
            prefer: Some(Surface::Window),
            offer_self: true,
            ..all()
        });
        assert!(p.pane == Surface::Window && p.offers_tab(TabId(1)));
        let p = picker(Options {
            this_tab: true,
            ..all()
        });
        assert!(p.offers_tab(TabId(1)) && !p.offers_tab(TabId(2)));
        assert!(!p.lists_targets() && p.layout(PAGE).panes.is_empty());
    }

    #[test]
    fn every_part_lies_in_the_card_on_the_grid() {
        let mut p = picker(all());
        let many = (0..20).map(|i| target(Surface::Window, i)).collect();
        p.offer(false, many);
        p.show_pane(Surface::Window);
        for page in [PAGE, Rect::new(0.0, 76.0, 500.0, 420.0)] {
            let l = p.layout(page);
            let rects = l.cells.iter().map(|c| c.1);
            for r in rects.chain([l.title, l.note, l.cancel, l.share]) {
                let inside = r.x >= l.card.x
                    && r.y >= l.card.y
                    && r.max_x() <= l.card.max_x()
                    && r.max_y() <= l.card.max_y();
                assert!(inside, "{r:?} in {:?}", l.card);
                assert_eq!((r.x % 4.0, r.y % 4.0), (0.0, 0.0), "{r:?}");
            }
            assert_eq!(
                l.hit(Point::new(l.share.x + 1.0, l.share.y + 1.0)),
                Some(Hit::Share)
            );
            assert_eq!(l.hit(Point::new(l.card.x - 1.0, l.card.y)), None);
            let first = l.cells[0].0;
            assert!(p.scroll(1, &l));
            assert_eq!(p.layout(page).cells[0].0, first + l.columns);
            assert!(p.scroll(100, &l) && !p.scroll(1, &l));
            assert!(!p.layout(page).cells.is_empty());
            p.row = 0;
        }
    }

    #[test]
    fn the_bar_says_who_sees_what() {
        let origin = "https://meet.test";
        assert_eq!(
            describe(origin, Surface::Monitor, "Screen 1", false),
            "meet.test is sharing your screen"
        );
        assert_eq!(
            describe(origin, Surface::Browser, "Docs", false),
            "meet.test is sharing the tab “Docs”"
        );
    }
}
