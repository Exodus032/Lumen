//! Date/time/color pickers (Chrome's calendar, month grid, time lists and
//! color chooser popups), window-free: model, geometry, keys, pointer and
//! drawing. The page asks with `EngineEvent::Picker(Some)`; `app_picker`
//! keeps the open picker and answers `EngineCommand::PickerReply`.
//!
//! Commits follow Chrome's popup scripts (`calendar_picker.js`,
//! `time_picker.js`, …): a clicked calendar day, month or week closes the
//! picker with that value; navigation keys, the month arrows, time cells,
//! `datetime-local` days and color edits apply live (the page fires
//! `input`/`change` per value) and Enter or a click outside closes. Escape
//! first takes back what was applied, then closes. An empty control starts
//! at the valid day nearest to today and the current time.

use std::sync::Arc;

use lumen_common::datetime::{self, DateKind, DateLocale, Field, Moment, StepRange};
use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, ImageTiling};
use lumen_common::msg::{Key, Modifiers, NamedKey, PickerRequest};
use lumen_common::style::{
    BorderStyle, Color, ColorScheme, ColorStop, FontWeight, Gradient, GradientKind, GradientLayer,
    LayerGeometry, LinearDirection,
};
use lumen_common::text::TextSystem;
use lumen_common::{Edges, Point, Rect};

use crate::chrome::{push_centered, push_text, ui_font};

const PAD: f32 = 8.0;
const HEADER_H: f32 = 36.0;
const WEEKDAY_H: f32 = 24.0;
const CELL_W: f32 = 32.0;
const CELL_H: f32 = 28.0;
const FOOTER_H: f32 = 36.0;
/// The month grid: four months a row, as Chrome's (Up/Down move a row).
const MONTH_COLS: u8 = 4;
const MONTH_CELL: (f32, f32) = (54.0, 40.0);
const TIME_COL_W: f32 = 48.0;
const TIME_ROWS: usize = 7;
const WELL: (f32, f32) = (224.0, 128.0);
const HUE_H: f32 = 12.0;
const PREVIEW: f32 = 24.0;
const SWATCH: f32 = 20.0;
/// Chrome-like preset colors under the custom picker.
const SWATCHES: [&str; 10] = [
    "#000000", "#ffffff", "#ea4335", "#fbbc04", "#34a853", "#4285f4", "#a142f4", "#f439a0",
    "#ff6d01", "#46bdc6",
];

/// What an input event asks of the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum PickerInput {
    Ignored,
    /// Redraw.
    Changed,
    /// Answer the page (and close when `close`).
    Reply {
        value: Option<String>,
        close: bool,
    },
}

/// One column of a time list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TimeCol {
    field: Field,
    /// Values shown, `first..=last` by `step`.
    first: u16,
    last: u16,
    step: u16,
    /// Current value.
    value: u16,
    /// The value at opening, shown in place of the nearest listed one when
    /// the list lacks it.
    exact: (usize, u16),
    /// First visible row.
    top: usize,
}

impl TimeCol {
    fn count(&self) -> usize {
        usize::from((self.last - self.first) / self.step) + 1
    }

    fn at(&self, row: usize) -> u16 {
        if row == self.exact.0 {
            self.exact.1
        } else {
            self.first + row as u16 * self.step
        }
    }

    fn index(&self) -> usize {
        (0..self.count())
            .find(|&i| self.at(i) == self.value)
            .unwrap_or(0)
    }

    fn scroll_to_value(&mut self) {
        let max_top = self.count().saturating_sub(TIME_ROWS);
        self.top = self.index().saturating_sub(TIME_ROWS / 2).min(max_top);
    }
}

/// What a point of the picker is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Prev,
    Next,
    /// A calendar day (days since 1970-01-01).
    Day(i64),
    /// A month of the shown year (1–12).
    Month(u8),
    Clear,
    Today,
    /// Column and row of a time list.
    Cell(usize, usize),
    /// Saturation/value well (fractions).
    Well(f32, f32),
    Hue(f32),
    Swatch(usize),
}

/// A color drag in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Well,
    Hue,
}

/// An open picker.
#[derive(Clone, Debug)]
pub struct Picker {
    req: PickerRequest,
    kind: Option<DateKind>,
    loc: Arc<DateLocale>,
    range: StepRange,
    today: i64,
    /// Calendar month shown.
    view: (i32, u8),
    /// The selected day (weeks: its Monday, months: day 1), days since
    /// 1970-01-01; `None` when `min`/`max`/`step` allow none.
    selected: Option<i64>,
    /// The selected day and time at opening, and the value then.
    initial: (Option<i64>, Moment, String),
    cols: Vec<TimeCol>,
    active_col: usize,
    /// Keys go to the time lists (`datetime-local`).
    in_time: bool,
    hsv: (f32, f32, f32),
    hover: Option<Hit>,
    drag: Option<Drag>,
}

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h.rem_euclid(360.0) / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let u = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (u(r), u(g), u(b))
}

fn hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

impl Picker {
    /// A picker for `req`; `now` is the local time (seconds since
    /// 1970-01-01T00:00).
    pub fn new(req: PickerRequest, now: i64) -> Picker {
        let today = now.div_euclid(86_400);
        let kind = DateKind::of(req.input);
        let loc = datetime::locale();
        let k = kind.unwrap_or(DateKind::Date);
        let num = |s: &str| datetime::parse(k, s).map(|m| datetime::to_number(k, &m));
        let range = StepRange {
            min: num(&req.min),
            max: num(&req.max),
            step: req.step,
            base: req.step_base,
        };
        let value = kind.and_then(|k| datetime::parse(k, &req.value));
        let value_day = value.and_then(|m| match kind? {
            DateKind::Date | DateKind::DateTimeLocal => {
                Some(datetime::days_from_civil(m.year, m.month, m.day))
            }
            DateKind::Week => Some(datetime::week1_monday(m.year) + i64::from(m.week) * 7 - 7),
            DateKind::Month => Some(datetime::days_from_civil(m.year, m.month, 1)),
            DateKind::Time => None,
        });
        let (y, mo, _) = datetime::civil_from_days(value_day.unwrap_or(today));
        let mut p = Picker {
            cols: Vec::new(),
            active_col: usize::from(req.focus),
            in_time: kind == Some(DateKind::Time),
            hsv: datetime::parse_color(&req.value)
                .map_or((0.0, 0.0, 0.0), |(r, g, b)| rgb_to_hsv(r, g, b)),
            hover: None,
            drag: None,
            view: (y, mo),
            selected: None,
            initial: (None, Moment::default(), req.value.clone()),
            today,
            range,
            loc,
            kind,
            req,
        };
        if kind.is_some_and(DateKind::has_time) {
            let start = value.unwrap_or_else(|| {
                let s = now.rem_euclid(86_400);
                Moment {
                    hour: (s / 3600) as u8,
                    minute: (s / 60 % 60) as u8,
                    ..Moment::default()
                }
            });
            p.cols = p.time_columns(value.as_ref(), &start);
            if kind == Some(DateKind::DateTimeLocal) {
                // The first three fields are the date's.
                p.in_time = p.active_col >= 3;
                p.active_col = p.active_col.saturating_sub(3);
            }
            p.active_col = p.active_col.min(p.cols.len().saturating_sub(1));
        }
        if !matches!(kind, None | Some(DateKind::Time)) {
            let day = p.range_start(value_day.unwrap_or(today));
            if let Some(d) = p.valid_after(day).or_else(|| p.valid_before(day)) {
                p.select(d);
            }
        }
        p.initial.0 = p.selected;
        p.initial.1 = p.time_of_cols();
        p
    }

    pub fn request(&self) -> &PickerRequest {
        &self.req
    }

    /// The time lists: hours (12-hour plus AM/PM where the locale's time
    /// has them), minutes, seconds and milliseconds when the step or value
    /// has them; the values each editor field steps through, `start`'s
    /// selected.
    fn time_columns(&self, value: Option<&Moment>, start: &Moment) -> Vec<TimeCol> {
        let k = self.kind.unwrap_or(DateKind::Time);
        let (seconds, millis) = datetime::time_precision(k, value, &self.range);
        let tokens = datetime::edit_tokens(k, &self.loc, seconds, millis);
        datetime::fields(&tokens)
            .zip(datetime::field_ranges(k, &tokens, &self.range))
            .zip(datetime::decompose(&tokens, start))
            .filter(|((f, _), _)| {
                matches!(
                    f,
                    Field::Hour24
                        | Field::Hour12
                        | Field::Minute
                        | Field::Second
                        | Field::Millis
                        | Field::AmPm
                )
            })
            .map(|((field, r), v)| {
                let (min, last) = field.limits();
                let mut step = r.step.max(1);
                if field == Field::Millis && step < 100 {
                    // Chrome lists coarse milliseconds only.
                    step = [100, 125, 200, 250, 500]
                        .into_iter()
                        .find(|c| c % step == 0)
                        .unwrap_or(100);
                }
                let first = min + (r.base - min).rem_euclid(step);
                let last = last - (last - first) % step;
                let v = v.unwrap_or(first);
                let row = ((f64::from(v - first) / f64::from(step)).round())
                    .clamp(0.0, f64::from((last - first) / step));
                let mut c = TimeCol {
                    field,
                    first: first as u16,
                    last: last as u16,
                    step: step as u16,
                    value: v as u16,
                    exact: (row as usize, v as u16),
                    top: 0,
                };
                c.scroll_to_value();
                c
            })
            .collect()
    }

    // --- values ---------------------------------------------------------------

    /// The selectable days, weeks or months as numbers: `(kind, range)`
    /// (`datetime-local`: whole days that overlap `min`–`max`).
    fn units(&self) -> (DateKind, StepRange) {
        let k = match self.kind {
            Some(DateKind::DateTimeLocal) | None => DateKind::Date,
            Some(k) => k,
        };
        let mut r = self.range;
        if self.kind == Some(DateKind::DateTimeLocal) {
            let day = |n: f64| (n / datetime::MS_PER_DAY).floor() * datetime::MS_PER_DAY;
            r = StepRange {
                min: r.min.map(day),
                max: r.max.map(day),
                step: None,
                base: 0.0,
            };
        }
        if r.step.is_none() {
            r.step = Some(k.default_step() * k.step_scale());
            r.base = k.default_step_base();
        }
        (k, r)
    }

    /// The number of the day, week or month containing `day`.
    fn number(&self, day: i64) -> f64 {
        let (year, month, d) = datetime::civil_from_days(day);
        let (k, _) = self.units();
        let m = match k {
            DateKind::Week => {
                let (year, week) = datetime::iso_week(day);
                Moment {
                    year,
                    week,
                    ..Moment::default()
                }
            }
            _ => Moment::date(year, month, d),
        };
        datetime::to_number(k, &m)
    }

    /// The first day of the value with number `n`, if there is one.
    fn day_of(&self, n: f64) -> Option<i64> {
        let (k, _) = self.units();
        let m = datetime::from_number(k, n)?;
        Some(match k {
            DateKind::Week => datetime::week1_monday(m.year) + i64::from(m.week) * 7 - 7,
            DateKind::Month => datetime::days_from_civil(m.year, m.month, 1),
            _ => datetime::days_from_civil(m.year, m.month, m.day),
        })
    }

    /// The first day of the day, week or month containing `day`.
    fn range_start(&self, day: i64) -> i64 {
        self.day_of(self.number(day)).unwrap_or(day)
    }

    /// The last selectable value at or before `day`'s.
    fn valid_before(&self, day: i64) -> Option<i64> {
        let (_, r) = self.units();
        let n = self.number(day);
        let n = r.max.map_or(n, |m| n.min(m));
        let n = n - (n - r.base).rem_euclid(r.step?);
        self.day_of(n).filter(|_| r.min.is_none_or(|m| n >= m))
    }

    /// The first selectable value at or after `day`'s.
    fn valid_after(&self, day: i64) -> Option<i64> {
        let (_, r) = self.units();
        let n = self.number(day);
        let n = r.min.map_or(n, |m| n.max(m));
        let n = n + (r.base - n).rem_euclid(r.step?);
        self.day_of(n).filter(|_| r.max.is_none_or(|m| n <= m))
    }

    /// Whether `day`'s value may be picked (in range, on step).
    fn day_allowed(&self, day: i64) -> bool {
        self.valid_before(day) == Some(self.range_start(day))
    }

    fn time_of_cols(&self) -> Moment {
        let mut m = Moment::default();
        let mut h12 = None;
        let mut pm = false;
        for c in &self.cols {
            match c.field {
                Field::Hour24 => m.hour = c.value as u8,
                Field::Hour12 => h12 = Some(c.value as u8),
                Field::AmPm => pm = c.value == 1,
                Field::Minute => m.minute = c.value as u8,
                Field::Second => m.second = c.value as u8,
                _ => m.millis = c.value,
            }
        }
        if let Some(h) = h12 {
            m.hour = h % 12 + if pm { 12 } else { 0 };
        }
        m
    }

    /// The value the time lists (and chosen day) describe.
    fn time_value(&self) -> Option<String> {
        let t = self.time_of_cols();
        match self.kind? {
            DateKind::Time => Some(datetime::serialize(DateKind::Time, &t)),
            DateKind::DateTimeLocal => {
                let (year, month, day) = datetime::civil_from_days(self.selected?);
                Some(datetime::serialize(
                    DateKind::DateTimeLocal,
                    &Moment {
                        year,
                        month,
                        day,
                        ..t
                    },
                ))
            }
            _ => None,
        }
    }

    fn day_value(&self, day: i64) -> Option<String> {
        let (year, month, d) = datetime::civil_from_days(day);
        Some(match self.kind? {
            DateKind::Date => datetime::serialize(DateKind::Date, &Moment::date(year, month, d)),
            DateKind::Week => {
                let (y, w) = datetime::iso_week(day);
                datetime::serialize(
                    DateKind::Week,
                    &Moment {
                        year: y,
                        week: w,
                        ..Moment::default()
                    },
                )
            }
            DateKind::Month => datetime::serialize(
                DateKind::Month,
                &Moment {
                    year,
                    month,
                    ..Moment::default()
                },
            ),
            _ => return None,
        })
    }

    fn color_value(&self) -> String {
        let (r, g, b) = hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2);
        hex(r, g, b)
    }

    /// Pick `value` (automation `picker-pick`): the reply for a valid value.
    pub fn pick(&self, value: &str) -> Option<PickerInput> {
        let value = match self.kind {
            Some(k) => {
                let s = datetime::sanitize(k, value);
                if s.is_empty() && !value.is_empty() {
                    return None;
                }
                s.into_owned()
            }
            None => {
                datetime::parse_color(value)?;
                datetime::sanitize_color(value)
            }
        };
        Some(PickerInput::Reply {
            value: Some(value),
            close: true,
        })
    }

    /// The value the picker describes now.
    fn current(&self) -> Option<String> {
        match self.kind {
            None => Some(self.color_value()),
            Some(DateKind::Time | DateKind::DateTimeLocal) => self.time_value(),
            Some(_) => self.day_value(self.selected?),
        }
    }

    /// Apply the current value to the page, staying open.
    fn live(&self) -> PickerInput {
        match self.current() {
            Some(v) => PickerInput::Reply {
                value: Some(v),
                close: false,
            },
            None => PickerInput::Changed,
        }
    }

    // --- input ----------------------------------------------------------------

    /// Select `day` (a valid value's first day) and show its month.
    fn select(&mut self, day: i64) {
        self.selected = Some(day);
        let (y, m, _) = datetime::civil_from_days(day);
        self.view = (y, m);
    }

    /// Show the month `months` away and move the selection into it: the
    /// same day of the month (week: the same week of it), else the nearest
    /// valid value, preferring one inside the month, then the direction of
    /// travel's.
    fn shift_month(&mut self, months: i32) {
        let (y, m) = self.view;
        let k = y * 12 + i32::from(m) - 1 + months;
        let (ny, nm) = (k.div_euclid(12), (k.rem_euclid(12) + 1) as u8);
        if !(1..=datetime::MAX_YEAR).contains(&ny) {
            return;
        }
        self.view = (ny, nm);
        let Some(old) = self.selected else { return };
        let first = datetime::days_from_civil(ny, nm, 1);
        let last = first + i64::from(datetime::days_in_month(ny, nm)) - 1;
        let (_, _, d) = datetime::civil_from_days(old);
        let target = if self.kind == Some(DateKind::Week) {
            // The Nth Monday of the month.
            let monday = first + (8 - i64::from(datetime::weekday(first))) % 7;
            let nth = monday + i64::from((d - 1) / 7) * 7;
            if nth > last { nth - 7 } else { nth }
        } else {
            first + i64::from(d.min(datetime::days_in_month(ny, nm))) - 1
        };
        let span = if self.kind == Some(DateKind::Week) {
            6
        } else {
            0
        };
        let overlaps = |day: i64| day <= last && day + span >= first;
        let pick = match (self.valid_before(target), self.valid_after(target)) {
            (Some(b), Some(a)) => {
                let (ahead, behind) = if target > old { (a, b) } else { (b, a) };
                if !overlaps(behind) {
                    ahead
                } else if !overlaps(ahead) {
                    behind
                } else if a - target < target - b {
                    a
                } else {
                    b
                }
            }
            (b, a) => b.or(a).unwrap_or(old),
        };
        // With nothing valid that way the month shows, the selection stays.
        if pick != old {
            self.select(pick);
        }
    }

    /// The day or month a navigation key moves to.
    fn key_target(&self, k: NamedKey) -> Option<i64> {
        let day = self.selected?;
        let (y, m, _) = datetime::civil_from_days(day);
        let months = |n: i32| {
            let k = y * 12 + i32::from(m) - 1 + n;
            let y = k.div_euclid(12);
            (1..=datetime::MAX_YEAR)
                .contains(&y)
                .then(|| datetime::days_from_civil(y, (k.rem_euclid(12) + 1) as u8, 1))
        };
        // The last day of the month of `day`.
        let month_end = |day: i64| {
            let (y, m, _) = datetime::civil_from_days(day);
            datetime::days_from_civil(y, m, datetime::days_in_month(y, m))
        };
        let back = matches!(
            k,
            NamedKey::ArrowLeft | NamedKey::ArrowUp | NamedKey::PageUp | NamedKey::Home
        );
        let row = i32::from(MONTH_COLS);
        let target = match (self.kind?, k) {
            (DateKind::Month, NamedKey::ArrowLeft) => months(-1)?,
            (DateKind::Month, NamedKey::ArrowRight) => months(1)?,
            (DateKind::Month, NamedKey::ArrowUp) => months(-row)?,
            (DateKind::Month, NamedKey::ArrowDown) => months(row)?,
            (DateKind::Month, NamedKey::PageUp) => months(-12)?,
            (DateKind::Month, NamedKey::PageDown) => months(12)?,
            (DateKind::Month, NamedKey::Home) if m == 1 => months(-12)?,
            (DateKind::Month, NamedKey::Home) => months(1 - i32::from(m))?,
            (DateKind::Month, NamedKey::End) if m == 12 => months(12)?,
            (DateKind::Month, NamedKey::End) => months(12 - i32::from(m))?,
            (DateKind::Week, NamedKey::ArrowLeft | NamedKey::ArrowUp) => day - 7,
            (DateKind::Week, NamedKey::ArrowRight | NamedKey::ArrowDown) => day + 7,
            (_, NamedKey::ArrowLeft) => day - 1,
            (_, NamedKey::ArrowRight) => day + 1,
            (_, NamedKey::ArrowUp) => day - 7,
            (_, NamedKey::ArrowDown) => day + 7,
            // The first day of the month (from there: of the previous one).
            (_, NamedKey::Home) => {
                let (y, m, _) = datetime::civil_from_days(day - 1);
                datetime::days_from_civil(y, m, 1)
            }
            (DateKind::Week, NamedKey::End) => month_end(day + 7),
            (_, NamedKey::End) => month_end(day + 1),
            _ => return None,
        };
        if back {
            self.valid_before(target)
        } else {
            self.valid_after(target)
        }
    }

    /// Escape: close when nothing changed since opening, else take the
    /// changes back and stay open.
    fn escape(&mut self) -> PickerInput {
        let unchanged = match self.kind {
            None => self.color_value() == self.initial.2,
            Some(_) => self.selected == self.initial.0 && self.time_of_cols() == self.initial.1,
        };
        if unchanged {
            return PickerInput::Reply {
                value: None,
                close: true,
            };
        }
        if self.kind.is_none() {
            let (r, g, b) = datetime::parse_color(&self.initial.2).unwrap_or((0, 0, 0));
            self.hsv = rgb_to_hsv(r, g, b);
        }
        if let Some(day) = self.initial.0 {
            self.select(day);
        }
        for c in &mut self.cols {
            c.value = c.exact.1;
            c.scroll_to_value();
        }
        PickerInput::Reply {
            value: Some(self.initial.2.clone()),
            close: false,
        }
    }

    /// A key while the picker is open.
    pub fn key(&mut self, key: &Key, _m: Modifiers) -> PickerInput {
        let Key::Named(k) = *key else {
            return PickerInput::Ignored;
        };
        match k {
            NamedKey::Escape => return self.escape(),
            NamedKey::Enter => {
                return PickerInput::Reply {
                    value: self.current(),
                    close: true,
                };
            }
            NamedKey::Tab if self.kind == Some(DateKind::DateTimeLocal) => {
                self.in_time = !self.in_time;
                return PickerInput::Changed;
            }
            _ if self.in_time => return self.time_key(k),
            NamedKey::PageUp | NamedKey::PageDown if self.kind != Some(DateKind::Month) => {
                if self.selected.is_none() {
                    return PickerInput::Ignored;
                }
                self.shift_month(if k == NamedKey::PageUp { -1 } else { 1 });
            }
            _ => match self.key_target(k) {
                Some(day) => self.select(day),
                None => return PickerInput::Ignored,
            },
        }
        self.live()
    }

    fn time_key(&mut self, k: NamedKey) -> PickerInput {
        let Some(c) = self.cols.get_mut(self.active_col) else {
            return PickerInput::Ignored;
        };
        let count = c.count();
        let i = c.index();
        let i = match k {
            NamedKey::ArrowLeft => {
                self.active_col = self.active_col.saturating_sub(1);
                return PickerInput::Changed;
            }
            NamedKey::ArrowRight => {
                self.active_col = (self.active_col + 1).min(self.cols.len() - 1);
                return PickerInput::Changed;
            }
            NamedKey::ArrowUp => (i + count - 1) % count,
            NamedKey::ArrowDown => (i + 1) % count,
            NamedKey::Home => 0,
            NamedKey::End => count - 1,
            _ => return PickerInput::Ignored,
        };
        c.value = c.at(i);
        c.scroll_to_value();
        self.live()
    }

    /// The pointer moved to `p` (window CSS px; `None`: left the picker).
    pub fn hover(&mut self, g: &PickerGeometry, p: Option<Point>) -> PickerInput {
        if let (Some(drag), Some(p)) = (self.drag, p) {
            return self.drag_to(g, drag, p);
        }
        let hit = p.and_then(|p| self.hit(g, p));
        if hit == self.hover {
            return PickerInput::Ignored;
        }
        self.hover = hit;
        PickerInput::Changed
    }

    fn drag_to(&mut self, g: &PickerGeometry, drag: Drag, p: Point) -> PickerInput {
        let (well, hue) = color_rects(g.rect);
        match drag {
            Drag::Well => {
                self.hsv.1 = ((p.x - well.x) / well.width).clamp(0.0, 1.0);
                self.hsv.2 = 1.0 - ((p.y - well.y) / well.height).clamp(0.0, 1.0);
            }
            Drag::Hue => self.hsv.0 = ((p.x - hue.x) / hue.width).clamp(0.0, 1.0) * 359.0,
        }
        PickerInput::Reply {
            value: Some(self.color_value()),
            close: false,
        }
    }

    /// A primary press at `p` inside the picker.
    pub fn press(&mut self, g: &PickerGeometry, p: Point) -> PickerInput {
        match self.hit(g, p) {
            Some(Hit::Well(..)) => {
                self.drag = Some(Drag::Well);
                self.drag_to(g, Drag::Well, p)
            }
            Some(Hit::Hue(_)) => {
                self.drag = Some(Drag::Hue);
                self.drag_to(g, Drag::Hue, p)
            }
            _ => PickerInput::Ignored,
        }
    }

    /// A primary release at `p` inside the picker (a click).
    pub fn release(&mut self, g: &PickerGeometry, p: Point) -> PickerInput {
        if self.drag.take().is_some() {
            return PickerInput::Ignored;
        }
        let Some(hit) = self.hit(g, p) else {
            return PickerInput::Ignored;
        };
        match hit {
            Hit::Prev | Hit::Next => {
                let d = if hit == Hit::Prev { -1 } else { 1 };
                // Years page through the month grid; the selection stays.
                if self.kind == Some(DateKind::Month) {
                    self.view.0 = (self.view.0 + d).clamp(1, datetime::MAX_YEAR);
                    return PickerInput::Changed;
                }
                self.shift_month(d);
                self.live()
            }
            Hit::Day(day) if self.day_allowed(day) => self.commit_day(day),
            Hit::Month(m) => {
                let day = datetime::days_from_civil(self.view.0, m, 1);
                if !self.day_allowed(day) {
                    return PickerInput::Ignored;
                }
                self.commit_day(day)
            }
            Hit::Clear => PickerInput::Reply {
                value: Some(String::new()),
                close: true,
            },
            Hit::Today if self.day_allowed(self.today) => {
                self.commit_day(self.range_start(self.today))
            }
            Hit::Cell(col, row) => {
                self.in_time = true;
                self.active_col = col;
                let c = &mut self.cols[col];
                c.value = c.at(row);
                PickerInput::Reply {
                    value: self.time_value(),
                    close: false,
                }
            }
            Hit::Swatch(i) => {
                if let Some((r, g, b)) = datetime::parse_color(SWATCHES[i]) {
                    self.hsv = rgb_to_hsv(r, g, b);
                }
                PickerInput::Reply {
                    value: Some(self.color_value()),
                    close: false,
                }
            }
            _ => PickerInput::Ignored,
        }
    }

    /// A clicked day, week or month: `datetime-local` stays open for the
    /// time, the others close.
    fn commit_day(&mut self, day: i64) -> PickerInput {
        self.select(day);
        PickerInput::Reply {
            value: self.current(),
            close: self.kind != Some(DateKind::DateTimeLocal),
        }
    }

    /// Wheel over the picker: time lists scroll by rows.
    pub fn scroll(&mut self, g: &PickerGeometry, p: Point, rows: isize) -> PickerInput {
        let Some(Hit::Cell(col, _)) = self.hit(g, p) else {
            return PickerInput::Ignored;
        };
        let c = &mut self.cols[col];
        let max_top = c.count().saturating_sub(TIME_ROWS) as isize;
        let top = (c.top as isize + rows).clamp(0, max_top) as usize;
        if top == c.top {
            return PickerInput::Ignored;
        }
        c.top = top;
        PickerInput::Changed
    }

    // --- geometry ---------------------------------------------------------------

    fn calendar_size(&self) -> (f32, f32) {
        let week_col = if self.kind == Some(DateKind::Week) {
            CELL_W
        } else {
            0.0
        };
        (
            7.0 * CELL_W + week_col + 2.0 * PAD,
            HEADER_H + WEEKDAY_H + 6.0 * CELL_H + FOOTER_H + 2.0 * PAD,
        )
    }

    fn time_size(&self) -> (f32, f32) {
        (
            self.cols.len() as f32 * TIME_COL_W + 2.0 * PAD,
            TIME_ROWS as f32 * CELL_H + 2.0 * PAD,
        )
    }

    fn size(&self) -> (f32, f32) {
        match self.kind {
            None => (
                WELL.0 + 2.0 * PAD,
                WELL.1 + HUE_H + PREVIEW + SWATCH + 5.0 * PAD,
            ),
            Some(DateKind::Month) => (
                f32::from(MONTH_COLS) * MONTH_CELL.0 + 2.0 * PAD,
                HEADER_H + 3.0 * MONTH_CELL.1 + FOOTER_H + 2.0 * PAD,
            ),
            Some(DateKind::Time) => self.time_size(),
            Some(DateKind::DateTimeLocal) => {
                let (cw, ch) = self.calendar_size();
                let (tw, th) = self.time_size();
                (cw + tw - PAD, ch.max(th))
            }
            Some(_) => self.calendar_size(),
        }
    }

    /// Placement below the control's border box `anchor` (window px),
    /// above when it does not fit below, kept inside `window`.
    pub fn place(&self, anchor: Rect, window: Rect) -> PickerGeometry {
        let (w, h) = self.size();
        let below = anchor.max_y();
        let y = if below + h > window.max_y() && anchor.y - h >= window.y {
            anchor.y - h
        } else {
            below
        };
        let x = anchor.x.min(window.max_x() - w).max(window.x);
        PickerGeometry {
            rect: Rect::new(x, y, w, h),
        }
    }

    /// The first day shown in the calendar grid (weeks start on the
    /// locale's first weekday; Monday for ISO weeks).
    fn grid_start(&self) -> i64 {
        let (y, m) = self.view;
        let first = datetime::days_from_civil(y, m, 1);
        let start_wd = if self.kind == Some(DateKind::Week) {
            1
        } else {
            self.loc.first_weekday
        };
        first - i64::from((datetime::weekday(first) + 7 - start_wd) % 7)
    }

    fn hit(&self, g: &PickerGeometry, p: Point) -> Option<Hit> {
        let r = g.rect;
        if !r.contains(p) {
            return None;
        }
        let (x, y) = (p.x - r.x, p.y - r.y);
        if self.kind.is_none() {
            let (well, hue) = color_rects(r);
            if well.contains(p) {
                return Some(Hit::Well(0.0, 0.0));
            }
            if hue.inflate(&Edges::all(2.0)).contains(p) {
                return Some(Hit::Hue(0.0));
            }
            return swatch_rects(r)
                .iter()
                .position(|s| s.contains(p))
                .map(Hit::Swatch);
        }
        // Time lists (right part of datetime-local).
        if !self.cols.is_empty() {
            let left = match self.kind {
                Some(DateKind::DateTimeLocal) => self.calendar_size().0 - PAD,
                _ => 0.0,
            };
            let lx = x - left - PAD;
            let ly = y - PAD;
            if lx >= 0.0 && ly >= 0.0 {
                let col = (lx / TIME_COL_W) as usize;
                let row = (ly / CELL_H) as usize;
                if let Some(c) = self.cols.get(col)
                    && row < TIME_ROWS
                    && c.top + row < c.count()
                {
                    return Some(Hit::Cell(col, c.top + row));
                }
            }
            if self.kind == Some(DateKind::Time) {
                return None;
            }
        }
        let (cw, _) = match self.kind {
            Some(DateKind::Month) => self.size(),
            _ => self.calendar_size(),
        };
        if y < PAD + HEADER_H {
            if x >= cw - PAD - 2.0 * CELL_W && x < cw - PAD - CELL_W {
                return Some(Hit::Prev);
            }
            if x >= cw - PAD - CELL_W && x < cw - PAD {
                return Some(Hit::Next);
            }
            return None;
        }
        let footer_y = r.height - PAD - FOOTER_H;
        if y >= footer_y && x < cw {
            return Some(if x < cw / 2.0 { Hit::Clear } else { Hit::Today });
        }
        if self.kind == Some(DateKind::Month) {
            let col = ((x - PAD) / MONTH_CELL.0).floor();
            let row = ((y - PAD - HEADER_H) / MONTH_CELL.1).floor();
            if (0.0..f32::from(MONTH_COLS)).contains(&col) && (0.0..3.0).contains(&row) {
                return Some(Hit::Month(row as u8 * MONTH_COLS + col as u8 + 1));
            }
            return None;
        }
        let week_col = if self.kind == Some(DateKind::Week) {
            CELL_W
        } else {
            0.0
        };
        let col = ((x - PAD - week_col) / CELL_W).floor();
        let row = ((y - PAD - HEADER_H - WEEKDAY_H) / CELL_H).floor();
        if self.kind == Some(DateKind::Week)
            && (0.0..6.0).contains(&row)
            && x >= PAD
            && x < cw - PAD
        {
            // Anywhere on a week row picks its Monday.
            return Some(Hit::Day(self.grid_start() + row as i64 * 7));
        }
        if (0.0..7.0).contains(&col) && (0.0..6.0).contains(&row) {
            return Some(Hit::Day(self.grid_start() + (row * 7.0 + col) as i64));
        }
        None
    }

    // --- drawing --------------------------------------------------------------------

    /// Draw the picker at `g` (window CSS px).
    pub fn build(
        &self,
        g: &PickerGeometry,
        text: &dyn TextSystem,
        scheme: ColorScheme,
    ) -> DisplayList {
        let c = Colors::new(scheme);
        let r = g.rect;
        let mut list = DisplayList::new(r.size(), c.bg);
        list.push(DisplayItem::Rect {
            rect: r,
            color: c.bg,
            radii: CornerRadii::ZERO,
        });
        list.push(DisplayItem::Border {
            rect: r,
            widths: Edges::all(1.0),
            colors: Edges::all(c.frame),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::ZERO,
        });
        match self.kind {
            None => self.draw_color(&mut list, r, text, &c),
            Some(DateKind::Time) => self.draw_time(&mut list, r, text, &c),
            Some(DateKind::Month) => self.draw_months(&mut list, r, text, &c),
            Some(_) => {
                self.draw_calendar(&mut list, r, text, &c);
                if self.kind == Some(DateKind::DateTimeLocal) {
                    let left = self.calendar_size().0 - PAD;
                    let sep = Rect::new(r.x + left, r.y + PAD, 1.0, r.height - 2.0 * PAD);
                    list.push(DisplayItem::Rect {
                        rect: sep,
                        color: c.line,
                        radii: CornerRadii::ZERO,
                    });
                    self.draw_time(
                        &mut list,
                        Rect::new(r.x + left, r.y, r.width - left, r.height),
                        text,
                        &c,
                    );
                }
            }
        }
        list
    }

    fn header(
        &self,
        list: &mut DisplayList,
        r: Rect,
        width: f32,
        label: &str,
        text: &dyn TextSystem,
        c: &Colors,
    ) {
        let bold = ui_font(13.0, FontWeight::BOLD);
        let bounds = Rect::new(r.x + PAD + 4.0, r.y + PAD, width, HEADER_H);
        push_text(list, text, label, &bold, bounds.x, bounds, c.text);
        // Up/down arrows: previous/next month (year for the month grid).
        for (i, hit) in [Hit::Prev, Hit::Next].into_iter().enumerate() {
            let cell = Rect::new(
                r.x + width + PAD - (2 - i) as f32 * CELL_W,
                r.y + PAD + (HEADER_H - CELL_H) / 2.0,
                CELL_W,
                CELL_H,
            );
            if self.hover == Some(hit) {
                list.push(DisplayItem::Rect {
                    rect: cell,
                    color: c.hover,
                    radii: CornerRadii::uniform(2.0),
                });
            }
            let glyph = Rect::new(cell.x + 11.0, cell.y + 9.0, 10.0, 10.0);
            push_chevron(list, glyph, i == 0, c.text);
        }
    }

    fn footer(
        &self,
        list: &mut DisplayList,
        r: Rect,
        width: f32,
        today_label: &str,
        text: &dyn TextSystem,
        c: &Colors,
    ) {
        let font = ui_font(13.0, FontWeight::NORMAL);
        let y = r.y + r.height - PAD - FOOTER_H;
        for (i, (label, hit)) in [("Clear", Hit::Clear), (today_label, Hit::Today)]
            .into_iter()
            .enumerate()
        {
            let b = Rect::new(
                r.x + PAD + i as f32 * width / 2.0,
                y + 4.0,
                width / 2.0,
                FOOTER_H - 8.0,
            );
            if self.hover == Some(hit) {
                list.push(DisplayItem::Rect {
                    rect: b,
                    color: c.hover,
                    radii: CornerRadii::uniform(2.0),
                });
            }
            push_centered(list, text, label, &font, b, c.accent);
        }
    }

    fn draw_calendar(&self, list: &mut DisplayList, r: Rect, text: &dyn TextSystem, c: &Colors) {
        let week = self.kind == Some(DateKind::Week);
        let week_col = if week { CELL_W } else { 0.0 };
        let width = 7.0 * CELL_W + week_col;
        let (y, m) = self.view;
        let label = format!("{} {y:04}", self.loc.months[usize::from(m - 1)]);
        self.header(list, r, width, &label, text, c);
        let font = ui_font(12.0, FontWeight::NORMAL);
        let top = r.y + PAD + HEADER_H;
        let start_wd = if week { 1 } else { self.loc.first_weekday };
        if week {
            let b = Rect::new(r.x + PAD, top, CELL_W, WEEKDAY_H);
            push_centered(list, text, "Wk", &font, b, c.muted);
        }
        for i in 0..7u8 {
            let wd = usize::from((start_wd + i) % 7);
            let b = Rect::new(
                r.x + PAD + week_col + f32::from(i) * CELL_W,
                top,
                CELL_W,
                WEEKDAY_H,
            );
            push_centered(list, text, &self.loc.weekdays[wd], &font, b, c.muted);
        }
        let start = self.grid_start();
        for row in 0..6i64 {
            let ry = top + WEEKDAY_H + row as f32 * CELL_H;
            let row_start = start + row * 7;
            if week {
                let (_, w) = datetime::iso_week(row_start);
                let selected = self.selected == Some(row_start);
                if selected || self.hover == Some(Hit::Day(row_start)) {
                    let band = Rect::new(r.x + PAD, ry + 1.0, width, CELL_H - 2.0);
                    let color = if selected { c.accent } else { c.hover };
                    list.push(DisplayItem::Rect {
                        rect: band,
                        color,
                        radii: CornerRadii::uniform(2.0),
                    });
                }
                let b = Rect::new(r.x + PAD, ry, CELL_W, CELL_H);
                let color = if selected { c.on_accent } else { c.muted };
                push_centered(list, text, &w.to_string(), &font, b, color);
            }
            for col in 0..7i64 {
                let day = row_start + col;
                let (_, dm, dd) = datetime::civil_from_days(day);
                let cell = Rect::new(
                    r.x + PAD + week_col + col as f32 * CELL_W,
                    ry,
                    CELL_W,
                    CELL_H,
                );
                let inner = Rect::new(cell.x + 2.0, cell.y + 1.0, CELL_W - 4.0, CELL_H - 2.0);
                let selected = self.selected == Some(day) && !week;
                let week_selected = week && self.selected == Some(row_start);
                if selected {
                    list.push(DisplayItem::Rect {
                        rect: inner,
                        color: c.accent,
                        radii: CornerRadii::uniform(2.0),
                    });
                } else if !week && self.hover == Some(Hit::Day(day)) {
                    list.push(DisplayItem::Rect {
                        rect: inner,
                        color: c.hover,
                        radii: CornerRadii::uniform(2.0),
                    });
                }
                if day == self.today {
                    list.push(DisplayItem::Border {
                        rect: inner,
                        widths: Edges::all(1.0),
                        colors: Edges::all(if selected { c.on_accent } else { c.text }),
                        styles: Edges::all(BorderStyle::Solid),
                        radii: CornerRadii::uniform(2.0),
                    });
                }
                let color = if selected || week_selected {
                    c.on_accent
                } else if dm != self.view.1 || !self.day_allowed(day) {
                    c.muted
                } else {
                    c.text
                };
                push_centered(list, text, &dd.to_string(), &font, cell, color);
            }
        }
        let today_label = if week { "This week" } else { "Today" };
        self.footer(list, r, width, today_label, text, c);
    }

    fn draw_months(&self, list: &mut DisplayList, r: Rect, text: &dyn TextSystem, c: &Colors) {
        let width = f32::from(MONTH_COLS) * MONTH_CELL.0;
        let year = self.view.0;
        self.header(list, r, width, &format!("{year:04}"), text, c);
        let font = ui_font(13.0, FontWeight::NORMAL);
        let (ty, tm, _) = datetime::civil_from_days(self.today);
        for i in 0..12u8 {
            let (col, row) = (f32::from(i % MONTH_COLS), f32::from(i / MONTH_COLS));
            let cell = Rect::new(
                r.x + PAD + col * MONTH_CELL.0,
                r.y + PAD + HEADER_H + row * MONTH_CELL.1,
                MONTH_CELL.0,
                MONTH_CELL.1,
            );
            let inner = Rect::new(
                cell.x + 2.0,
                cell.y + 2.0,
                cell.width - 4.0,
                cell.height - 4.0,
            );
            let month = i + 1;
            let day = datetime::days_from_civil(year, month, 1);
            let selected = self.selected == Some(day);
            if selected {
                list.push(DisplayItem::Rect {
                    rect: inner,
                    color: c.accent,
                    radii: CornerRadii::uniform(2.0),
                });
            } else if self.hover == Some(Hit::Month(month)) {
                list.push(DisplayItem::Rect {
                    rect: inner,
                    color: c.hover,
                    radii: CornerRadii::uniform(2.0),
                });
            }
            if (ty, tm) == (year, month) {
                list.push(DisplayItem::Border {
                    rect: inner,
                    widths: Edges::all(1.0),
                    colors: Edges::all(if selected { c.on_accent } else { c.text }),
                    styles: Edges::all(BorderStyle::Solid),
                    radii: CornerRadii::uniform(2.0),
                });
            }
            let color = if selected {
                c.on_accent
            } else if self.day_allowed(day) {
                c.text
            } else {
                c.muted
            };
            push_centered(
                list,
                text,
                &self.loc.short_months[usize::from(i)],
                &font,
                cell,
                color,
            );
        }
        self.footer(list, r, width, "This month", text, c);
    }

    fn draw_time(&self, list: &mut DisplayList, r: Rect, text: &dyn TextSystem, c: &Colors) {
        let font = ui_font(13.0, FontWeight::NORMAL);
        for (ci, col) in self.cols.iter().enumerate() {
            let x = r.x + PAD + ci as f32 * TIME_COL_W;
            for row in 0..TIME_ROWS {
                let i = col.top + row;
                if i >= col.count() {
                    break;
                }
                let v = col.at(i);
                let cell = Rect::new(
                    x + 2.0,
                    r.y + PAD + row as f32 * CELL_H + 1.0,
                    TIME_COL_W - 4.0,
                    CELL_H - 2.0,
                );
                let selected = v == col.value;
                if selected {
                    let active = self.in_time && self.active_col == ci;
                    list.push(DisplayItem::Rect {
                        rect: cell,
                        color: if active { c.accent } else { c.selected_soft },
                        radii: CornerRadii::uniform(2.0),
                    });
                } else if self.hover == Some(Hit::Cell(ci, i)) {
                    list.push(DisplayItem::Rect {
                        rect: cell,
                        color: c.hover,
                        radii: CornerRadii::uniform(2.0),
                    });
                }
                let label = datetime::field_text(col.field, i32::from(v), &self.loc);
                let color = if selected && self.in_time && self.active_col == ci {
                    c.on_accent
                } else {
                    c.text
                };
                push_centered(list, text, &label, &font, cell, color);
            }
        }
    }

    fn draw_color(&self, list: &mut DisplayList, r: Rect, text: &dyn TextSystem, c: &Colors) {
        let (well, hue) = color_rects(r);
        // Saturation/value well: the hue under white from the left and black
        // from the bottom.
        let (hr, hg, hb) = hsv_to_rgb(self.hsv.0, 1.0, 1.0);
        push_gradient(list, well, 90.0, &[Color::WHITE, Color::rgb(hr, hg, hb)]);
        push_gradient(list, well, 0.0, &[Color::BLACK, Color::TRANSPARENT]);
        let knob = Point::new(
            well.x + self.hsv.1 * well.width,
            well.y + (1.0 - self.hsv.2) * well.height,
        );
        list.push(DisplayItem::Border {
            rect: Rect::new(knob.x - 5.0, knob.y - 5.0, 10.0, 10.0),
            widths: Edges::all(2.0),
            colors: Edges::all(Color::WHITE),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(5.0),
        });
        // Hue bar.
        let hues: [Color; 7] = std::array::from_fn(|i| {
            let (r, g, b) = hsv_to_rgb(i as f32 * 60.0, 1.0, 1.0);
            Color::rgb(r, g, b)
        });
        push_gradient(list, hue, 90.0, &hues);
        let hx = hue.x + self.hsv.0 / 359.0 * hue.width;
        list.push(DisplayItem::Border {
            rect: Rect::new(hx - 4.0, hue.y - 2.0, 8.0, hue.height + 4.0),
            widths: Edges::all(2.0),
            colors: Edges::all(c.text),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(2.0),
        });
        // Preview and hex value.
        let py = hue.max_y() + PAD;
        let (pr, pg, pb) = hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2);
        let preview = Rect::new(r.x + PAD, py, PREVIEW, PREVIEW);
        list.push(DisplayItem::Rect {
            rect: preview,
            color: Color::rgb(pr, pg, pb),
            radii: CornerRadii::uniform(PREVIEW / 2.0),
        });
        let font = ui_font(13.0, FontWeight::NORMAL);
        let label = Rect::new(preview.max_x() + PAD, py, WELL.0 - PREVIEW - PAD, PREVIEW);
        push_text(
            list,
            text,
            &hex(pr, pg, pb).to_uppercase(),
            &font,
            label.x,
            label,
            c.text,
        );
        for (i, s) in swatch_rects(r).iter().enumerate() {
            if let Some((sr, sg, sb)) = datetime::parse_color(SWATCHES[i]) {
                list.push(DisplayItem::Rect {
                    rect: *s,
                    color: Color::rgb(sr, sg, sb),
                    radii: CornerRadii::uniform(2.0),
                });
                list.push(DisplayItem::Border {
                    rect: *s,
                    widths: Edges::all(1.0),
                    colors: Edges::all(if self.hover == Some(Hit::Swatch(i)) {
                        c.text
                    } else {
                        c.line
                    }),
                    styles: Edges::all(BorderStyle::Solid),
                    radii: CornerRadii::uniform(2.0),
                });
            }
        }
    }

    /// One-line description for automation (`lumen-picker: …`).
    pub fn summary(&self) -> String {
        format!("{} {}", self.req.input.as_str(), self.req.value)
    }
}

/// The well and hue bar of the color picker at `r`.
fn color_rects(r: Rect) -> (Rect, Rect) {
    let well = Rect::new(r.x + PAD, r.y + PAD, WELL.0, WELL.1);
    let hue = Rect::new(r.x + PAD, well.max_y() + PAD, WELL.0, HUE_H);
    (well, hue)
}

fn swatch_rects(r: Rect) -> Vec<Rect> {
    let (_, hue) = color_rects(r);
    let y = hue.max_y() + PAD + PREVIEW + PAD;
    let gap = (WELL.0 - SWATCH * SWATCHES.len() as f32) / (SWATCHES.len() - 1) as f32;
    (0..SWATCHES.len())
        .map(|i| Rect::new(r.x + PAD + i as f32 * (SWATCH + gap), y, SWATCH, SWATCH))
        .collect()
}

/// A chevron pointing up or down.
fn push_chevron(list: &mut DisplayList, r: Rect, up: bool, color: Color) {
    // Built from short rects: one per pixel column of a 45° stroke.
    let n = (r.width / 2.0).floor() as i32;
    for i in 0..n {
        let dx = i as f32;
        let dy = if up { dx } else { -dx };
        let cy = r.y + r.height / 2.0 + if up { -r.height / 4.0 } else { r.height / 4.0 };
        for x in [r.x + r.width / 2.0 - dx - 1.0, r.x + r.width / 2.0 + dx] {
            list.push(DisplayItem::Rect {
                rect: Rect::new(x, cy + dy - 1.0, 1.0, 2.0),
                color,
                radii: CornerRadii::ZERO,
            });
        }
    }
}

/// `rect` filled with an evenly spaced linear gradient at `angle` (CSS
/// degrees).
fn push_gradient(list: &mut DisplayList, rect: Rect, angle: f32, colors: &[Color]) {
    let stops = colors
        .iter()
        .map(|&color| ColorStop {
            color,
            position: None,
        })
        .collect();
    list.push(DisplayItem::Gradient {
        tiling: ImageTiling {
            area: rect,
            tile: rect,
            repeat_x: false,
            repeat_y: false,
        },
        layer: Arc::new(GradientLayer {
            gradient: Gradient {
                kind: GradientKind::Linear(LinearDirection::Angle(angle)),
                stops,
                repeating: false,
                hints: Vec::new(),
                interpolation: None,
            },
            geometry: LayerGeometry::default(),
            urls_above: 0,
        }),
        opacity: 1.0,
    });
}

/// Where a picker is drawn (window CSS px).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickerGeometry {
    pub rect: Rect,
}

/// Chrome's picker palette (`calendar_picker.css`, light/dark).
struct Colors {
    bg: Color,
    frame: Color,
    line: Color,
    text: Color,
    muted: Color,
    hover: Color,
    accent: Color,
    on_accent: Color,
    selected_soft: Color,
}

impl Colors {
    fn new(scheme: ColorScheme) -> Colors {
        match scheme {
            ColorScheme::Light => Colors {
                bg: Color::WHITE,
                frame: Color::rgb(0x76, 0x76, 0x76),
                line: Color::rgb(0xCE, 0xCE, 0xCE),
                text: Color::rgb(0x10, 0x10, 0x10),
                muted: Color::rgb(0x8E, 0x8E, 0x8E),
                hover: Color::rgb(0xE5, 0xE5, 0xE5),
                accent: Color::rgb(0x00, 0x75, 0xFF),
                on_accent: Color::WHITE,
                selected_soft: Color::rgb(0xCE, 0xE3, 0xFF),
            },
            ColorScheme::Dark => Colors {
                bg: Color::rgb(0x3B, 0x3B, 0x3B),
                frame: Color::rgb(0x85, 0x85, 0x85),
                line: Color::rgb(0x55, 0x55, 0x55),
                text: Color::WHITE,
                muted: Color::rgb(0x9A, 0x9A, 0x9A),
                hover: Color::rgb(0x54, 0x54, 0x54),
                accent: Color::rgb(0x99, 0xC8, 0xFF),
                on_accent: Color::BLACK,
                selected_soft: Color::rgb(0x2B, 0x4A, 0x70),
            },
        }
    }
}

/// The OS user locale's date/time formats (Chrome's `LocaleWin`), for
/// [`datetime::set_locale`] at startup.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn os_date_locale() -> Option<DateLocale> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocaleInfoEx(name: *const u16, lctype: u32, data: *mut u16, len: i32) -> i32;
    }
    let info = |lctype: u32| -> Option<String> {
        let mut buf = [0u16; 128];
        // SAFETY: a null name is LOCALE_NAME_USER_DEFAULT; `buf` is writable
        // for its length.
        let n = unsafe {
            GetLocaleInfoEx(std::ptr::null(), lctype, buf.as_mut_ptr(), buf.len() as i32)
        };
        (n > 1).then(|| String::from_utf16_lossy(&buf[..(n - 1) as usize]))
    };
    const SSHORTDATE: u32 = 0x1F;
    const SSHORTTIME: u32 = 0x79;
    const STIMEFORMAT: u32 = 0x1003;
    const SYEARMONTH: u32 = 0x1006;
    const SMONTHNAME1: u32 = 0x38;
    const SABBREVMONTHNAME1: u32 = 0x44;
    const S1159: u32 = 0x28;
    const S2359: u32 = 0x29;
    const IFIRSTDAYOFWEEK: u32 = 0x100C;
    const SSHORTESTDAYNAME1: u32 = 0x60;
    const SDECIMAL: u32 = 0x0E;
    let mut loc = DateLocale::from_patterns(
        &info(SSHORTDATE)?,
        &info(SSHORTTIME)?,
        &info(STIMEFORMAT)?,
        &info(SYEARMONTH).unwrap_or_else(|| "MMMM yyyy".to_owned()),
    );
    for i in 0..12u32 {
        if let Some(m) = info(SMONTHNAME1 + i) {
            loc.months[i as usize] = m;
        }
        if let Some(m) = info(SABBREVMONTHNAME1 + i) {
            loc.short_months[i as usize] = m;
        }
    }
    if let (Some(am), Some(pm)) = (info(S1159), info(S2359))
        && !am.is_empty()
        && !pm.is_empty()
    {
        loc.am_pm = [am, pm];
    }
    // Windows: 0 = Monday … 6 = Sunday; day names 1 = Monday.
    if let Some(first) = info(IFIRSTDAYOFWEEK).and_then(|s| s.trim().parse::<u8>().ok()) {
        loc.first_weekday = (first + 1) % 7;
    }
    for i in 0..7u32 {
        if let Some(d) = info(SSHORTESTDAYNAME1 + i) {
            loc.weekdays[((i + 1) % 7) as usize] = d;
        }
    }
    if let Some(c) = info(SDECIMAL).and_then(|s| s.chars().next()) {
        loc.decimal = c;
    }
    Some(loc)
}

#[cfg(not(windows))]
pub fn os_date_locale() -> Option<DateLocale> {
    None
}

#[cfg(test)]
mod tests {
    use lumen_common::forms::InputType;

    use super::*;

    fn req(input: InputType, value: &str) -> PickerRequest {
        PickerRequest {
            input,
            anchor: Rect::new(10.0, 10.0, 116.0, 21.0),
            value: value.to_owned(),
            min: String::new(),
            max: String::new(),
            step: Some(if input == InputType::Time {
                60_000.0
            } else {
                datetime::MS_PER_DAY
            }),
            step_base: 0.0,
            color_scheme: ColorScheme::Light,
            focus: 0,
        }
    }

    fn press_key(p: &mut Picker, k: NamedKey) -> PickerInput {
        p.key(&Key::Named(k), Modifiers::default())
    }

    fn reply(value: &str, close: bool) -> PickerInput {
        PickerInput::Reply {
            value: Some(value.into()),
            close,
        }
    }

    /// Local time of day `y-m-d` at `h:mi` for [`Picker::new`].
    fn at(y: i32, m: u8, d: u8, h: i64, mi: i64) -> i64 {
        datetime::days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60
    }

    #[test]
    fn calendar_keys_and_clicks_pick_days() {
        datetime::set_locale(DateLocale::en_gb());
        let now = at(2026, 12, 21, 9, 30);
        let mut p = Picker::new(req(InputType::Date, "2026-12-20"), now);
        // Monday-first grid: 1 December 2026 is a Tuesday.
        assert_eq!(datetime::civil_from_days(p.grid_start()), (2026, 11, 30));
        // Navigation applies live; Enter commits and closes.
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("2026-12-27", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::End), reply("2026-12-31", false));
        assert_eq!(press_key(&mut p, NamedKey::End), reply("2027-01-31", false));
        assert_eq!(
            press_key(&mut p, NamedKey::PageDown),
            reply("2027-02-28", false),
            "clipped to the month"
        );
        assert_eq!(
            press_key(&mut p, NamedKey::Home),
            reply("2027-02-01", false)
        );
        assert_eq!(
            press_key(&mut p, NamedKey::Home),
            reply("2027-01-01", false)
        );
        assert_eq!(
            press_key(&mut p, NamedKey::Enter),
            reply("2027-01-01", true)
        );
        // Escape takes the changes back, then closes.
        assert_eq!(
            press_key(&mut p, NamedKey::Escape),
            reply("2026-12-20", false)
        );
        assert_eq!(
            press_key(&mut p, NamedKey::Escape),
            PickerInput::Reply {
                value: None,
                close: true
            }
        );
        let g = p.place(
            Rect::new(10.0, 10.0, 116.0, 21.0),
            Rect::new(0.0, 0.0, 800.0, 600.0),
        );
        // Second row, third column: Wednesday 9 December.
        let at = Point::new(
            g.rect.x + PAD + 2.5 * CELL_W,
            g.rect.y + PAD + HEADER_H + WEEKDAY_H + 1.5 * CELL_H,
        );
        assert_eq!(p.release(&g, at), reply("2026-12-09", true));
        assert_eq!(p.pick("2026-02-30"), None);
    }

    /// An empty control starts at the valid day nearest to today, and keys
    /// skip days `min`/`max`/`step` exclude.
    #[test]
    fn calendars_offer_valid_days_only() {
        datetime::set_locale(DateLocale::en_gb());
        let now = at(2026, 12, 21, 9, 30);
        let base = datetime::to_number(DateKind::Date, &Moment::date(2026, 12, 1));
        let mut r = req(InputType::Date, "");
        r.min = "2026-12-01".into();
        r.max = "2026-12-24".into();
        r.step = Some(5.0 * datetime::MS_PER_DAY);
        r.step_base = base;
        let mut p = Picker::new(r.clone(), now);
        assert_eq!(p.selected, Some(datetime::days_from_civil(2026, 12, 21)));
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowRight),
            PickerInput::Ignored
        );
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowLeft),
            reply("2026-12-16", false)
        );
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowUp),
            reply("2026-12-06", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::Escape), reply("", false));
        // Nothing to pick: Enter closes without a value.
        r.max = "2026-11-01".into();
        let mut p = Picker::new(r, now);
        assert_eq!(
            press_key(&mut p, NamedKey::Enter),
            PickerInput::Reply {
                value: None,
                close: true
            }
        );
    }

    #[test]
    fn month_week_and_datetime_keys() {
        datetime::set_locale(DateLocale::en_gb());
        let now = at(2026, 12, 21, 9, 30);
        let mut r = req(InputType::Month, "2026-04");
        r.step = Some(1.0);
        let mut p = Picker::new(r, now);
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("2026-08", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::End), reply("2026-12", false));
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowRight),
            reply("2027-01", false)
        );
        let mut r = req(InputType::Week, "2026-W53");
        r.step = Some(7.0 * datetime::MS_PER_DAY);
        r.step_base = DateKind::Week.default_step_base();
        let mut p = Picker::new(r, now);
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("2027-W01", false)
        );
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowLeft),
            reply("2026-W53", false)
        );
        let mut r = req(InputType::DateTimeLocal, "");
        r.step = Some(60_000.0);
        r.focus = 4;
        let mut p = Picker::new(r, now);
        // The minute field had focus: its list takes the keys.
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("2026-12-21T09:31", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::Tab), PickerInput::Changed);
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowRight),
            reply("2026-12-22T09:31", false)
        );
    }

    #[test]
    fn time_lists_apply_live() {
        datetime::set_locale(DateLocale::en_gb());
        let mut p = Picker::new(req(InputType::Time, "13:45"), 0);
        assert_eq!(p.cols.len(), 2);
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("14:45", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::End), reply("23:45", false));
        // Empty: the current time; quarter hours from the step, the odd
        // minute at opening kept in place of the nearest one.
        let mut r = req(InputType::Time, "");
        r.step = Some(900_000.0);
        r.focus = 1;
        let mut p = Picker::new(r, at(2026, 12, 21, 9, 31));
        assert_eq!(
            press_key(&mut p, NamedKey::ArrowDown),
            reply("09:45", false)
        );
        assert_eq!(press_key(&mut p, NamedKey::ArrowUp), reply("09:31", false));
        assert_eq!(press_key(&mut p, NamedKey::ArrowUp), reply("09:15", false));
        assert_eq!(press_key(&mut p, NamedKey::Escape), reply("", false));
    }
}
