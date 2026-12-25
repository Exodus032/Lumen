//! `<input type=date|month|week|time|datetime-local|color>` (phase 3): the
//! HTML value microsyntaxes (parse, sanitize, serialize), their numbers
//! (`valueAsNumber`), step ranges and validation messages, and the layout of
//! Chrome's segmented editor (fields and literals per locale, placeholders,
//! per-field ranges and steps).
//!
//! Owned by the page (semantics, keyboard editing) and read by layout
//! (rendering the editor from [`DateEdit`] or the value) and the shell
//! (pickers). Locale formats come from [`locale`]: the shell installs the
//! OS user locale's patterns at startup ([`set_locale`]), as Chrome on
//! Windows reads them (`LocaleWin`); without that the en-US formats apply.

use std::borrow::Cow;
use std::sync::{Arc, RwLock};

use crate::forms::InputType;

/// Milliseconds per day.
pub const MS_PER_DAY: f64 = 86_400_000.0;
/// The latest representable instant, 275760-09-13T00:00Z (ms).
pub const MAX_MS: f64 = 8.64e15;
/// Largest year a field accepts.
pub const MAX_YEAR: i32 = 275_760;

/// The date/time input types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateKind {
    Date,
    Month,
    Week,
    Time,
    DateTimeLocal,
}

impl DateKind {
    pub fn of(t: InputType) -> Option<DateKind> {
        Some(match t {
            InputType::Date => DateKind::Date,
            InputType::Month => DateKind::Month,
            InputType::Week => DateKind::Week,
            InputType::Time => DateKind::Time,
            InputType::DateTimeLocal => DateKind::DateTimeLocal,
            _ => return None,
        })
    }

    pub fn input_type(self) -> InputType {
        match self {
            DateKind::Date => InputType::Date,
            DateKind::Month => InputType::Month,
            DateKind::Week => InputType::Week,
            DateKind::Time => InputType::Time,
            DateKind::DateTimeLocal => InputType::DateTimeLocal,
        }
    }

    /// Has a time of day (hour/minute fields, clock icon for `Time`).
    pub fn has_time(self) -> bool {
        matches!(self, DateKind::Time | DateKind::DateTimeLocal)
    }

    /// Default step in step units (days, months, weeks or seconds).
    pub fn default_step(self) -> f64 {
        if self.has_time() { 60.0 } else { 1.0 }
    }

    /// Step scale factor: numbers per step unit (ms, or months for `Month`).
    pub fn step_scale(self) -> f64 {
        match self {
            DateKind::Date => MS_PER_DAY,
            DateKind::Month => 1.0,
            DateKind::Week => 7.0 * MS_PER_DAY,
            DateKind::Time | DateKind::DateTimeLocal => 1000.0,
        }
    }

    /// Default step base (1970-W01 starts on Monday 1969-12-29).
    pub fn default_step_base(self) -> f64 {
        if self == DateKind::Week {
            -259_200_000.0
        } else {
            0.0
        }
    }

    /// `step` attribute value `v` (positive) in numbers, as Chrome rounds
    /// it: whole days, months or weeks, or whole milliseconds; at least one.
    fn scale_step(self, v: f64) -> f64 {
        if self.has_time() {
            (v * self.step_scale()).round().max(1.0)
        } else {
            v.round().max(1.0) * self.step_scale()
        }
    }

    /// The fallback minimum used for the editor's seconds decision.
    fn minimum(self) -> f64 {
        match self {
            DateKind::Time => 0.0,
            DateKind::Month => -23_628.0,
            _ => -62_135_596_800_000.0,
        }
    }
}

/// Components of a date/time value; unused components are zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    pub year: i32,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
    /// ISO week 1–53 (`Week` only).
    pub week: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millis: u16,
}

impl Moment {
    pub fn date(year: i32, month: u8, day: u8) -> Moment {
        Moment {
            year,
            month,
            day,
            ..Moment::default()
        }
    }

    fn time_ms(&self) -> f64 {
        f64::from(self.hour) * 3_600_000.0
            + f64::from(self.minute) * 60_000.0
            + f64::from(self.second) * 1000.0
            + f64::from(self.millis)
    }

    fn days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }
}

// --- calendar ----------------------------------------------------------------

pub fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u8) -> u8 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (proleptic Gregorian calendar).
pub fn days_from_civil(y: i32, m: u8, d: u8) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of day `z` since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        (yoe + era * 400 + i64::from(m <= 2)) as i32,
        m as u8,
        d as u8,
    )
}

/// Day of the week of day `days` since 1970-01-01 (0 = Sunday).
pub fn weekday(days: i64) -> u8 {
    (days + 4).rem_euclid(7) as u8
}

/// The Monday starting ISO week 1 of year `y` (days since 1970-01-01).
pub fn week1_monday(y: i32) -> i64 {
    let jan4 = days_from_civil(y, 1, 4);
    jan4 - i64::from((weekday(jan4) + 6) % 7)
}

/// ISO weeks in year `y` (52 or 53).
pub fn weeks_in_year(y: i32) -> u8 {
    let jan1 = weekday(days_from_civil(y, 1, 1));
    if jan1 == 4 || (jan1 == 3 && is_leap(y)) {
        53
    } else {
        52
    }
}

/// ISO week-numbering year and week of day `days`.
pub fn iso_week(days: i64) -> (i32, u8) {
    let (y, ..) = civil_from_days(days);
    let wy = if days < week1_monday(y) {
        y - 1
    } else if days >= week1_monday(y + 1) {
        y + 1
    } else {
        y
    };
    (wy, ((days - week1_monday(wy)) / 7 + 1) as u8)
}

/// Today's date in UTC (a fallback where the local zone is unknown).
pub fn today_utc() -> Moment {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    Moment::date(y, m, d)
}

// --- microsyntaxes -------------------------------------------------------------

struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    /// `min..=max` ASCII digits.
    fn digits(&mut self, min: usize, max: usize) -> Option<u64> {
        let start = self.i;
        let mut v: u64 = 0;
        while self.i < self.b.len() && self.i - start < max && self.b[self.i].is_ascii_digit() {
            v = v * 10 + u64::from(self.b[self.i] - b'0');
            self.i += 1;
        }
        (self.i - start >= min).then_some(v)
    }

    fn lit(&mut self, c: u8) -> bool {
        let hit = self.b.get(self.i) == Some(&c);
        self.i += usize::from(hit);
        hit
    }

    fn year(&mut self) -> Option<i32> {
        let y = self.digits(4, 9)?;
        // More than six digits only parses when the excess are leading zeros.
        if self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        (1..=MAX_YEAR as u64).contains(&y).then_some(y as i32)
    }

    fn two(&mut self, min: u64, max: u64) -> Option<u8> {
        let v = self.digits(2, 2)?;
        (min..=max).contains(&v).then_some(v as u8)
    }

    fn date(&mut self, m: &mut Moment) -> Option<()> {
        m.year = self.year()?;
        self.lit(b'-').then_some(())?;
        m.month = self.two(1, 12)?;
        self.lit(b'-').then_some(())?;
        m.day = self.two(1, u64::from(days_in_month(m.year, m.month)))?;
        Some(())
    }

    fn time(&mut self, m: &mut Moment) -> Option<()> {
        m.hour = self.two(0, 23)?;
        self.lit(b':').then_some(())?;
        m.minute = self.two(0, 59)?;
        if self.lit(b':') {
            m.second = self.two(0, 59)?;
            if self.lit(b'.') {
                let start = self.i;
                let f = self.digits(1, 3)?;
                let n = self.i - start;
                m.millis = (f * 10u64.pow(3 - n as u32)) as u16;
            }
        }
        Some(())
    }

    fn done(&self) -> bool {
        self.i == self.b.len()
    }
}

/// Parse a value of `kind` (`None`: not a valid string, or out of range).
pub fn parse(kind: DateKind, s: &str) -> Option<Moment> {
    let mut c = Cursor {
        b: s.as_bytes(),
        i: 0,
    };
    let mut m = Moment::default();
    match kind {
        DateKind::Date => c.date(&mut m)?,
        DateKind::Month => {
            m.year = c.year()?;
            c.lit(b'-').then_some(())?;
            m.month = c.two(1, 12)?;
        }
        DateKind::Week => {
            m.year = c.year()?;
            (c.lit(b'-') && c.lit(b'W')).then_some(())?;
            m.week = c.two(1, u64::from(weeks_in_year(m.year)))?;
        }
        DateKind::Time => c.time(&mut m)?,
        DateKind::DateTimeLocal => {
            c.date(&mut m)?;
            (c.lit(b'T') || c.lit(b' ')).then_some(())?;
            c.time(&mut m)?;
        }
    }
    (c.done() && in_limits(kind, &m)).then_some(m)
}

fn in_limits(kind: DateKind, m: &Moment) -> bool {
    match kind {
        DateKind::Time => true,
        DateKind::Month => m.year >= 1 && (m.year, m.month) <= (MAX_YEAR, 9),
        _ => m.year >= 1 && to_number(kind, m) <= MAX_MS,
    }
}

/// `HH:MM`, then `:SS` when seconds or ms are set, then the ms: three
/// digits (`Time`, Chrome) or the shortest form (`datetime-local`).
fn time_string(m: &Moment, shortest: bool) -> String {
    let mut s = format!("{:02}:{:02}", m.hour, m.minute);
    if m.second != 0 || m.millis != 0 {
        s.push_str(&format!(":{:02}", m.second));
    }
    if m.millis != 0 {
        let ms = format!(".{:03}", m.millis);
        s.push_str(if shortest {
            ms.trim_end_matches('0')
        } else {
            &ms
        });
    }
    s
}

/// The canonical value string of `m`.
pub fn serialize(kind: DateKind, m: &Moment) -> String {
    match kind {
        DateKind::Date => format!("{:04}-{:02}-{:02}", m.year, m.month, m.day),
        DateKind::Month => format!("{:04}-{:02}", m.year, m.month),
        DateKind::Week => format!("{:04}-W{:02}", m.year, m.week),
        DateKind::Time => time_string(m, false),
        DateKind::DateTimeLocal => format!(
            "{:04}-{:02}-{:02}T{}",
            m.year,
            m.month,
            m.day,
            time_string(m, true)
        ),
    }
}

/// The value sanitization algorithm: invalid strings become `""`;
/// `datetime-local` values are normalized, the others kept as written.
pub fn sanitize(kind: DateKind, s: &str) -> Cow<'_, str> {
    match parse(kind, s) {
        None => Cow::Borrowed(""),
        Some(m) if kind == DateKind::DateTimeLocal => {
            let n = serialize(kind, &m);
            if n == s {
                Cow::Borrowed(s)
            } else {
                Cow::Owned(n)
            }
        }
        Some(_) => Cow::Borrowed(s),
    }
}

/// `valueAsNumber` of `m`: ms since the epoch (UTC), months since 1970-01
/// for `Month`, ms since midnight for `Time`.
pub fn to_number(kind: DateKind, m: &Moment) -> f64 {
    match kind {
        DateKind::Date => m.days() as f64 * MS_PER_DAY,
        DateKind::Month => f64::from(m.year - 1970) * 12.0 + f64::from(m.month) - 1.0,
        DateKind::Week => (week1_monday(m.year) + i64::from(m.week) * 7 - 7) as f64 * MS_PER_DAY,
        DateKind::Time => m.time_ms(),
        DateKind::DateTimeLocal => m.days() as f64 * MS_PER_DAY + m.time_ms(),
    }
}

/// The value whose number is `n` (rounded; times down, wrapping around the
/// day). `None` when not finite or out of range.
pub fn from_number(kind: DateKind, n: f64) -> Option<Moment> {
    if !n.is_finite() {
        return None;
    }
    let n = if kind == DateKind::Time {
        n.floor()
    } else {
        n.round()
    };
    // (The calendar below counts in integers.)
    if kind != DateKind::Time && n.abs() > MAX_MS {
        return None;
    }
    let time = |ms: f64| {
        let ms = ms as i64;
        Moment {
            hour: (ms / 3_600_000) as u8,
            minute: (ms / 60_000 % 60) as u8,
            second: (ms / 1000 % 60) as u8,
            millis: (ms % 1000) as u16,
            ..Moment::default()
        }
    };
    let m = match kind {
        DateKind::Date => {
            let (year, month, day) = civil_from_days((n / MS_PER_DAY).floor() as i64);
            Moment::date(year, month, day)
        }
        DateKind::Month => {
            if n.abs() > 1e9 {
                return None;
            }
            let k = n as i64;
            Moment {
                year: (1970 + k.div_euclid(12)) as i32,
                month: (k.rem_euclid(12) + 1) as u8,
                ..Moment::default()
            }
        }
        DateKind::Week => {
            let (year, week) = iso_week((n / MS_PER_DAY).floor() as i64);
            Moment {
                year,
                week,
                ..Moment::default()
            }
        }
        DateKind::Time => time(n.rem_euclid(MS_PER_DAY)),
        DateKind::DateTimeLocal => {
            let (year, month, day) = civil_from_days(n.div_euclid(MS_PER_DAY) as i64);
            Moment {
                year,
                month,
                day,
                ..time(n.rem_euclid(MS_PER_DAY))
            }
        }
    };
    in_limits(kind, &m).then_some(m)
}

/// HTML "valid floating-point number".
pub fn parse_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let int = digits(&mut i);
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac = digits(&mut i);
        if frac == 0 {
            return None;
        }
    }
    if int == 0 && frac == 0 {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return None;
        }
    }
    (i == b.len())
        .then(|| s.parse::<f64>().ok())
        .flatten()
        .filter(|v| v.is_finite())
}

// --- steps and validity --------------------------------------------------------

/// `min`/`max`/`step`/step base of a date/time input, as numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StepRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// In numbers (ms or months); `None` = `step=any`.
    pub step: Option<f64>,
    pub base: f64,
}

impl StepRange {
    /// From the attribute values. The step base is `min`, else the default
    /// value (`value` attribute), else the type's default.
    pub fn new(
        kind: DateKind,
        min: Option<&str>,
        max: Option<&str>,
        step: Option<&str>,
        value: Option<&str>,
    ) -> StepRange {
        let num = |v: Option<&str>| v.and_then(|v| parse(kind, v)).map(|m| to_number(kind, &m));
        let step = match step {
            Some(s) if s.eq_ignore_ascii_case("any") => None,
            s => Some(
                kind.scale_step(
                    s.and_then(parse_float)
                        .filter(|&v| v > 0.0)
                        .unwrap_or(kind.default_step()),
                ),
            ),
        };
        let min = num(min);
        StepRange {
            min,
            max: num(max),
            step,
            base: min
                .or_else(|| num(value))
                .unwrap_or(kind.default_step_base()),
        }
    }

    pub fn step_mismatch(&self, v: f64) -> bool {
        let Some(step) = self.step else {
            return false;
        };
        // Whole numbers (ms or months): the remainder is exact.
        (v - self.base) % step != 0.0
    }

    /// The step-aligned values just below and above `v` that lie in range.
    pub fn nearest(&self, v: f64) -> (Option<f64>, Option<f64>) {
        let Some(step) = self.step else {
            return (None, None);
        };
        let lower = v - (v - self.base).rem_euclid(step);
        let upper = lower + step;
        (
            Some(lower).filter(|&l| self.min.is_none_or(|m| l >= m)),
            Some(upper).filter(|&u| self.max.is_none_or(|m| u <= m)),
        )
    }
}

/// Range failures of value `v`: `(underflow, overflow)`. A `Time` range
/// with `max < min` wraps around midnight (both flags when outside it).
pub fn range_flags(kind: DateKind, r: &StepRange, v: f64) -> (bool, bool) {
    if let (DateKind::Time, Some(min), Some(max)) = (kind, r.min, r.max)
        && max < min
    {
        let out = v > max && v < min;
        return (out, out);
    }
    (r.min.is_some_and(|m| v < m), r.max.is_some_and(|m| v > m))
}

/// Chrome's range/step messages for `kind` (empty when valid).
pub fn validation_message(
    kind: DateKind,
    r: &StepRange,
    v: f64,
    underflow: bool,
    overflow: bool,
    step_mismatch: bool,
) -> String {
    let loc = locale();
    let show =
        |n: f64| from_number(kind, n).map_or_else(String::new, |m| display(kind, &m, &loc, r.step));
    if (underflow || overflow)
        && kind != DateKind::Time
        && let (Some(min), Some(max)) = (r.min, r.max)
        && min > max
    {
        return format!(
            "Minimum date ({}) must come before Maximum date ({}).",
            show(min),
            show(max)
        );
    }
    if underflow
        && overflow
        && let (Some(min), Some(max)) = (r.min, r.max)
    {
        return format!("Value must be between {} and {}.", show(min), show(max));
    }
    if overflow && let Some(max) = r.max {
        return format!("Value must be {} or earlier.", show(max));
    }
    if underflow && let Some(min) = r.min {
        return format!("Value must be {} or later.", show(min));
    }
    if step_mismatch {
        let (lower, upper) = r.nearest(v);
        let exists = |n: &f64| {
            from_number(kind, *n).is_some()
                && (kind != DateKind::Time || (0.0..MS_PER_DAY).contains(n))
        };
        return match (lower.filter(exists), upper.filter(exists)) {
            (Some(a), Some(b)) => format!(
                "Please enter a valid value. The two nearest valid values are {} and {}.",
                show(a),
                show(b)
            ),
            (Some(a), None) | (None, Some(a)) => format!(
                "Please enter a valid value. The nearest valid value is {}.",
                show(a)
            ),
            (None, None) => "Please enter a valid value.".to_owned(),
        };
    }
    String::new()
}

// --- locale formats -------------------------------------------------------------

/// An editor field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Year,
    /// Numeric month.
    Month,
    /// Month by full name (`MMMM`).
    MonthName,
    /// Month by abbreviated name (`MMM`).
    MonthShort,
    Day,
    Week,
    Hour24,
    Hour12,
    Minute,
    Second,
    Millis,
    AmPm,
}

impl Field {
    /// Shown by name (type-ahead on labels instead of digit entry).
    pub fn is_symbolic(self) -> bool {
        matches!(self, Field::MonthName | Field::MonthShort | Field::AmPm)
    }

    /// Hard value limits.
    pub fn limits(self) -> (i32, i32) {
        match self {
            Field::Year => (1, MAX_YEAR),
            Field::Month | Field::MonthName | Field::MonthShort | Field::Hour12 => (1, 12),
            Field::Day => (1, 31),
            Field::Week => (1, 53),
            Field::Hour24 => (0, 23),
            Field::Minute | Field::Second => (0, 59),
            Field::Millis => (0, 999),
            Field::AmPm => (0, 1),
        }
    }

    /// Accessible name (`aria-label` in Chrome).
    pub fn label(self) -> &'static str {
        match self {
            Field::Year => "Year",
            Field::Month | Field::MonthName | Field::MonthShort => "Month",
            Field::Day => "Day",
            Field::Week => "Week",
            Field::Hour24 | Field::Hour12 => "Hours",
            Field::Minute => "Minutes",
            Field::Second => "Seconds",
            Field::Millis => "Milliseconds",
            Field::AmPm => "AM/PM",
        }
    }
}

/// A piece of a format: literal text or a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Lit(Box<str>),
    Field(Field),
}

/// Date/time formats of a locale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateLocale {
    /// Short date (`date`, the date part of `datetime-local`).
    pub date: Vec<Token>,
    /// Time without seconds.
    pub short_time: Vec<Token>,
    /// Time with seconds.
    pub time: Vec<Token>,
    /// Year and month (`month`).
    pub year_month: Vec<Token>,
    pub months: [String; 12],
    pub short_months: [String; 12],
    /// AM and PM designators.
    pub am_pm: [String; 2],
    /// First day of the week, 0 = Sunday.
    pub first_weekday: u8,
    /// Shortest weekday names, Sunday first.
    pub weekdays: [String; 7],
    /// Decimal separator before milliseconds.
    pub decimal: char,
}

fn names<const N: usize>(list: &str) -> [String; N] {
    let mut it = list.split(',');
    std::array::from_fn(|_| it.next().unwrap_or("").to_owned())
}

const MONTHS: &str =
    "January,February,March,April,May,June,July,August,September,October,November,December";
const SHORT_MONTHS: &str = "Jan,Feb,Mar,Apr,May,Jun,Jul,Aug,Sep,Oct,Nov,Dec";
const WEEKDAYS: &str = "Su,Mo,Tu,We,Th,Fr,Sa";

impl DateLocale {
    /// A locale from Windows format pictures (`LOCALE_SSHORTDATE`,
    /// `LOCALE_SSHORTTIME`, `LOCALE_STIMEFORMAT`, `LOCALE_SYEARMONTH`).
    pub fn from_patterns(date: &str, short_time: &str, time: &str, year_month: &str) -> DateLocale {
        DateLocale {
            date: parse_pattern(date),
            short_time: parse_pattern(short_time),
            time: parse_pattern(time),
            year_month: parse_pattern(year_month),
            months: names(MONTHS),
            short_months: names(SHORT_MONTHS),
            am_pm: ["AM".to_owned(), "PM".to_owned()],
            first_weekday: 0,
            weekdays: names(WEEKDAYS),
            decimal: '.',
        }
    }

    pub fn en_us() -> DateLocale {
        DateLocale::from_patterns("M/d/yyyy", "h:mm tt", "h:mm:ss tt", "MMMM yyyy")
    }

    pub fn en_gb() -> DateLocale {
        DateLocale {
            first_weekday: 1,
            ..DateLocale::from_patterns("dd/MM/yyyy", "HH:mm", "HH:mm:ss", "MMMM yyyy")
        }
    }

    pub fn month_name(&self, field: Field, month: u8) -> &str {
        let list = if field == Field::MonthShort {
            &self.short_months
        } else {
            &self.months
        };
        list.get(usize::from(month.max(1) - 1))
            .map_or("", String::as_str)
    }
}

/// Tokens of a Windows date/time format picture: `d`/`dd` day, `M`/`MM`
/// month, `MMM`/`MMMM` month names, `y…` year, `H`/`h` hours, `m` minutes,
/// `s` seconds, `t` AM/PM, `'…'` quoted text; weekday names and eras are
/// dropped with their adjacent separator.
pub fn parse_pattern(p: &str) -> Vec<Token> {
    let chars: Vec<char> = p.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut lit = String::new();
    let mut drop_sep = false;
    let flush = |lit: &mut String, out: &mut Vec<Token>| {
        if !lit.is_empty() {
            out.push(Token::Lit(std::mem::take(lit).into()));
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                lit.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        let run = chars[i..].iter().take_while(|&&x| x == c).count();
        let field = match c {
            'd' if run <= 2 => Some(Field::Day),
            'd' | 'g' => None,
            'M' if run <= 2 => Some(Field::Month),
            'M' if run == 3 => Some(Field::MonthShort),
            'M' => Some(Field::MonthName),
            'y' => Some(Field::Year),
            'H' => Some(Field::Hour24),
            'h' => Some(Field::Hour12),
            'm' => Some(Field::Minute),
            's' => Some(Field::Second),
            't' => Some(Field::AmPm),
            _ => {
                if drop_sep && (c == ',' || c == ' ') {
                    i += 1;
                    continue;
                }
                lit.push(c);
                drop_sep = false;
                i += 1;
                continue;
            }
        };
        i += run;
        match field {
            Some(f) => {
                flush(&mut lit, &mut out);
                out.push(Token::Field(f));
                drop_sep = false;
            }
            // A weekday name or era: drop it and the separator after it.
            None => drop_sep = true,
        }
    }
    flush(&mut lit, &mut out);
    while matches!(out.last(), Some(Token::Lit(l)) if l.trim().is_empty()) {
        out.pop();
    }
    out
}

static LOCALE: RwLock<Option<Arc<DateLocale>>> = RwLock::new(None);

/// The process-wide editor locale (en-US until [`set_locale`]).
pub fn locale() -> Arc<DateLocale> {
    if let Some(l) = LOCALE.read().ok().and_then(|l| l.clone()) {
        return l;
    }
    let l = Arc::new(DateLocale::en_us());
    if let Ok(mut slot) = LOCALE.write() {
        return slot.get_or_insert(l).clone();
    }
    l
}

/// Install the editor locale (the shell, from the OS user locale).
pub fn set_locale(l: DateLocale) {
    if let Ok(mut slot) = LOCALE.write() {
        *slot = Some(Arc::new(l));
    }
}

// --- the segmented editor -------------------------------------------------------

/// The editor's tokens for `kind`: `seconds`/`millis` add those fields to
/// times (Chrome's `ShouldHaveSecondField`/`…MillisecondField`).
pub fn edit_tokens(kind: DateKind, loc: &DateLocale, seconds: bool, millis: bool) -> Vec<Token> {
    let time = || {
        let mut t = if seconds || millis {
            loc.time.clone()
        } else {
            loc.short_time.clone()
        };
        if millis && let Some(i) = t.iter().position(|x| *x == Token::Field(Field::Second)) {
            t.insert(i + 1, Token::Field(Field::Millis));
            t.insert(i + 1, Token::Lit(loc.decimal.to_string().into()));
        }
        t
    };
    match kind {
        DateKind::Date => loc.date.clone(),
        DateKind::Month => loc.year_month.clone(),
        DateKind::Week => vec![
            Token::Lit("Week ".into()),
            Token::Field(Field::Week),
            Token::Lit(", ".into()),
            Token::Field(Field::Year),
        ],
        DateKind::Time => time(),
        DateKind::DateTimeLocal => {
            let mut t = loc.date.clone();
            t.push(Token::Lit(" ".into()));
            t.extend(time());
            t
        }
    }
}

/// Whether the editor shows `(seconds, millis)` for value `m` and step
/// range `r` (dates: never).
pub fn time_precision(kind: DateKind, m: Option<&Moment>, r: &StepRange) -> (bool, bool) {
    if !kind.has_time() {
        return (false, false);
    }
    let step = r.step.unwrap_or(kind.default_step() * kind.step_scale());
    let min = r.min.unwrap_or(kind.minimum());
    let rem = |v: f64, d: f64| v.rem_euclid(d) != 0.0;
    let millis = m.is_some_and(|m| m.millis != 0) || rem(min, 1000.0) || rem(step, 1000.0);
    let seconds =
        millis || m.is_some_and(|m| m.second != 0) || rem(min, 60_000.0) || rem(step, 60_000.0);
    (seconds, millis)
}

/// The fields of `tokens`, in order.
pub fn fields(tokens: &[Token]) -> impl Iterator<Item = Field> + '_ {
    tokens.iter().filter_map(|t| match t {
        Token::Field(f) => Some(*f),
        Token::Lit(_) => None,
    })
}

/// A field's placeholder: Chrome's "dd"/"mm"/"yyyy" in `date` and
/// `datetime-local`, dashes elsewhere (month names: as many as the longest
/// name has letters).
pub fn placeholder(kind: DateKind, field: Field, loc: &DateLocale) -> Cow<'static, str> {
    let dated = matches!(kind, DateKind::Date | DateKind::DateTimeLocal);
    Cow::Borrowed(match field {
        Field::Day if dated => "dd",
        Field::Month if dated => "mm",
        Field::Year if dated => "yyyy",
        Field::Year => "----",
        Field::Millis => "---",
        Field::MonthName | Field::MonthShort => {
            let list = if field == Field::MonthShort {
                &loc.short_months
            } else {
                &loc.months
            };
            let n = list.iter().map(|m| m.chars().count()).max().unwrap_or(2);
            return Cow::Owned("-".repeat(n));
        }
        _ => "--",
    })
}

/// The text of field value `v`: zero-padded digits (two, three for ms,
/// at least four for years) or the name.
pub fn field_text(field: Field, v: i32, loc: &DateLocale) -> String {
    match field {
        Field::Year => format!("{v:04}"),
        Field::Millis => format!("{v:03}"),
        Field::MonthName | Field::MonthShort => loc.month_name(field, v as u8).to_owned(),
        Field::AmPm => loc.am_pm[usize::from(v == 1)].clone(),
        _ => format!("{v:02}"),
    }
}

/// A field's arrow-key range and step (Chrome's `DateTimeEditBuilder`):
/// `min..=max` narrowed by the `min`/`max` attributes where all more
/// significant fields agree, the step from the `step` attribute when it
/// divides the field's period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRange {
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub base: i32,
}

/// Ranges of the fields of `tokens`, in field order.
pub fn field_ranges(kind: DateKind, tokens: &[Token], r: &StepRange) -> Vec<FieldRange> {
    let lo = r.min.and_then(|n| from_number(kind, n));
    let hi = r.max.and_then(|n| from_number(kind, n));
    let both = lo.zip(hi).filter(|_| r.min <= r.max);
    let step_ms = r.step.filter(|_| kind.has_time());
    let field_step = |unit: f64, size: f64| -> (i32, i32) {
        let Some(mut s) = step_ms else { return (1, 0) };
        if s.rem_euclid(size) == 0.0 {
            s = size;
        }
        if size.rem_euclid(s) == 0.0 && s.rem_euclid(unit) == 0.0 {
            let base = (r.base / unit).floor().rem_euclid(size / unit);
            ((s / unit) as i32, base as i32)
        } else {
            (1, 0)
        }
    };
    fields(tokens)
        .map(|f| {
            let (mut min, mut max) = f.limits();
            let (mut step, mut base) = (1, 0);
            let same_date = both.is_some_and(|(a, b)| {
                kind == DateKind::Time || (a.year, a.month, a.day) == (b.year, b.month, b.day)
            });
            match f {
                Field::Year => {
                    if let Some(a) = lo {
                        min = a.year.max(1);
                    }
                    if let Some(b) = hi {
                        max = b.year.min(MAX_YEAR);
                    }
                }
                Field::Month | Field::MonthName | Field::MonthShort => {
                    if let Some((a, b)) = both.filter(|(a, b)| a.year == b.year) {
                        (min, max) = (i32::from(a.month), i32::from(b.month));
                    }
                }
                Field::Day => {
                    if let Some((a, b)) =
                        both.filter(|(a, b)| (a.year, a.month) == (b.year, b.month))
                    {
                        (min, max) = (i32::from(a.day), i32::from(b.day));
                    }
                }
                Field::Week => {
                    if let Some((a, b)) = both.filter(|(a, b)| a.year == b.year) {
                        (min, max) = (i32::from(a.week), i32::from(b.week));
                    }
                }
                Field::Hour24 | Field::Hour12 | Field::AmPm => {
                    (step, base) = field_step(3_600_000.0, MS_PER_DAY);
                    if f == Field::Hour24
                        && let Some((a, b)) = both.filter(|(a, b)| same_date && a.hour <= b.hour)
                    {
                        (min, max) = (i32::from(a.hour), i32::from(b.hour));
                    }
                    match f {
                        Field::Hour12 => (step, base) = field_step(3_600_000.0, MS_PER_DAY / 2.0),
                        Field::AmPm => (step, base) = (1, 0),
                        _ => {}
                    }
                }
                Field::Minute => {
                    (step, base) = field_step(60_000.0, 3_600_000.0);
                    if let Some((a, b)) = both.filter(|(a, b)| same_date && a.hour == b.hour) {
                        (min, max) = (i32::from(a.minute), i32::from(b.minute));
                    }
                }
                Field::Second => (step, base) = field_step(1000.0, 60_000.0),
                Field::Millis => (step, base) = field_step(1.0, 1000.0),
            }
            if min > max {
                (min, max) = f.limits();
            }
            FieldRange {
                min,
                max,
                step,
                base,
            }
        })
        .collect()
}

/// The editor's field values for `m` (in field order).
pub fn decompose(tokens: &[Token], m: &Moment) -> Vec<Option<i32>> {
    fields(tokens)
        .map(|f| {
            Some(match f {
                Field::Year => m.year,
                Field::Month | Field::MonthName | Field::MonthShort => i32::from(m.month),
                Field::Day => i32::from(m.day),
                Field::Week => i32::from(m.week),
                Field::Hour24 => i32::from(m.hour),
                Field::Hour12 => i32::from((m.hour + 11) % 12 + 1),
                Field::AmPm => i32::from(m.hour >= 12),
                Field::Minute => i32::from(m.minute),
                Field::Second => i32::from(m.second),
                Field::Millis => i32::from(m.millis),
            })
        })
        .collect()
}

/// The value the editor's fields describe: `None` while a field is empty
/// (seconds and ms may be: they count as zero, as in Chrome) or the
/// combination is no valid value (31 February, week 53 of a 52-week year,
/// past the maximum).
pub fn compose(kind: DateKind, tokens: &[Token], values: &[Option<i32>]) -> Option<Moment> {
    let mut m = Moment::default();
    let (mut h12, mut pm) = (None, None);
    for (f, v) in fields(tokens).zip(values) {
        let v = match (f, *v) {
            (Field::Second | Field::Millis, None) => 0,
            (_, v) => v?,
        };
        let u = |v: i32| u8::try_from(v).ok();
        match f {
            Field::Year => m.year = v,
            Field::Month | Field::MonthName | Field::MonthShort => m.month = u(v)?,
            Field::Day => m.day = u(v)?,
            Field::Week => m.week = u(v)?,
            Field::Hour24 => m.hour = u(v)?,
            Field::Hour12 => h12 = Some(u(v)?),
            Field::AmPm => pm = Some(v == 1),
            Field::Minute => m.minute = u(v)?,
            Field::Second => m.second = u(v)?,
            Field::Millis => m.millis = u16::try_from(v).ok()?,
        }
    }
    if let Some(h) = h12 {
        m.hour = h % 12 + if pm? { 12 } else { 0 };
    }
    if kind == DateKind::Time {
        return (m.hour < 24 && m.minute < 60 && m.second < 60 && m.millis < 1000).then_some(m);
    }
    parse(kind, &serialize(kind, &m))
}

/// The value string Chrome stores for edited fields (`""` while
/// incomplete): times keep the `:00` and `.000` of filled seconds and ms
/// fields.
pub fn edited_value(kind: DateKind, tokens: &[Token], values: &[Option<i32>]) -> String {
    let Some(m) = compose(kind, tokens, values) else {
        return String::new();
    };
    let mut s = serialize(kind, &m);
    if kind == DateKind::Time && m.millis == 0 {
        let filled = |field: Field| {
            fields(tokens)
                .zip(values)
                .any(|(f, v)| f == field && v.is_some())
        };
        let millis = filled(Field::Millis);
        if m.second == 0 && (millis || filled(Field::Second)) {
            s.push_str(":00");
        }
        if millis {
            s.push_str(".000");
        }
    }
    s
}

/// `m` as validation messages show it: ms when set, seconds also when
/// `step` is no whole number of minutes.
pub fn display(kind: DateKind, m: &Moment, loc: &DateLocale, step: Option<f64>) -> String {
    let stepped = step.is_some_and(|s| s % 60_000.0 != 0.0);
    let seconds = m.second != 0 || m.millis != 0 || stepped;
    let tokens = edit_tokens(kind, loc, seconds, m.millis != 0);
    let values = decompose(&tokens, m);
    let mut values = values.into_iter();
    let mut out = String::new();
    for t in &tokens {
        match t {
            Token::Lit(l) => out.push_str(l),
            Token::Field(f) => {
                out.push_str(&field_text(*f, values.next().flatten().unwrap_or(0), loc));
            }
        }
    }
    out
}

/// Per-control editor state, in [`crate::forms::ControlState::date_edit`]:
/// field values the user typed (possibly incomplete, so the value is `""`)
/// and the focused segment. Created when the user edits; `values` is
/// emptied when script sets the value (the fields then follow the value
/// again, the segment stays focused).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DateEdit {
    /// One per editor field, in order; `None` shows the placeholder.
    /// Empty: the fields follow the value.
    pub values: Vec<Option<i32>>,
    /// The editor's precision when it was built (fields stay while the
    /// user edits).
    pub seconds: bool,
    pub millis: bool,
    /// Focused segment: a field index, or `values.len()` for the picker
    /// indicator.
    pub focus: u8,
}

/// A control's editor: its tokens, field ranges and current fields.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorState {
    pub kind: DateKind,
    pub tokens: Vec<Token>,
    pub ranges: Vec<FieldRange>,
    pub range: StepRange,
    /// The parsed value.
    pub value: Option<Moment>,
    pub edit: DateEdit,
}

/// The editor of a control of `kind` with (unsanitized) value `raw`, its
/// `min`/`max`/`step`/`value` attributes and the stored editor state:
/// the stored fields while they still describe the value (a script or
/// attribute change makes the fields follow the value again).
pub fn editor_state(
    kind: DateKind,
    raw: &str,
    attrs: [Option<&str>; 4],
    stored: Option<&DateEdit>,
    loc: &DateLocale,
) -> EditorState {
    let [min, max, step, default] = attrs;
    let range = StepRange::new(kind, min, max, step, default);
    let value = parse(kind, raw);
    let live = stored.and_then(|s| {
        let tokens = edit_tokens(kind, loc, s.seconds, s.millis);
        (s.values.len() == fields(&tokens).count() && compose(kind, &tokens, &s.values) == value)
            .then(|| (tokens, s.clone()))
    });
    let (tokens, edit) = live.unwrap_or_else(|| {
        let (seconds, millis) = time_precision(kind, value.as_ref(), &range);
        let tokens = edit_tokens(kind, loc, seconds, millis);
        let count = fields(&tokens).count();
        let edit = DateEdit {
            values: value.map_or_else(|| vec![None; count], |m| decompose(&tokens, &m)),
            seconds,
            millis,
            focus: stored.map_or(0, |s| s.focus.min(count as u8)),
        };
        (tokens, edit)
    });
    let ranges = field_ranges(kind, &tokens, &range);
    EditorState {
        kind,
        tokens,
        ranges,
        range,
        value,
        edit,
    }
}

/// One rendered piece of an editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The field index (`None`: literal text).
    pub field: Option<usize>,
    pub text: String,
    /// The field is empty and shows its placeholder.
    pub placeholder: bool,
}

/// The editor's text, piece by piece.
pub fn segments(
    kind: DateKind,
    tokens: &[Token],
    values: &[Option<i32>],
    loc: &DateLocale,
) -> Vec<Segment> {
    let mut i = 0;
    tokens
        .iter()
        .map(|t| match t {
            Token::Lit(l) => Segment {
                field: None,
                text: l.to_string(),
                placeholder: false,
            },
            Token::Field(f) => {
                let v = values.get(i).copied().flatten();
                i += 1;
                Segment {
                    field: Some(i - 1),
                    text: v.map_or_else(
                        || placeholder(kind, *f, loc).into_owned(),
                        |v| field_text(*f, v, loc),
                    ),
                    placeholder: v.is_none(),
                }
            }
        })
        .collect()
}

/// Inline padding of each field (Chrome's `::-webkit-datetime-edit-*-field`
/// `padding: 1px`).
pub const FIELD_PADDING: f32 = 1.0;

/// The picker indicator of `kind` at `font_size`: `(glyph side, padding,
/// margin-inline-start)` (Chrome: a 1em calendar with 2 px padding, a
/// 1.05em clock with 3 px padding 8 px after the fields).
pub fn indicator_metrics(kind: DateKind, font_size: f32) -> (f32, f32, f32) {
    if kind == DateKind::Time {
        (font_size * 1.05, 3.0, 8.0)
    } else {
        (font_size, 2.0, 0.0)
    }
}

/// The widest text a field may show (Chrome's `MaximumWidth` candidates:
/// placeholder, the range maximum, every name for symbolic fields).
pub fn field_width_candidates(
    kind: DateKind,
    field: Field,
    range: &FieldRange,
    loc: &DateLocale,
) -> Vec<String> {
    let mut out = vec![placeholder(kind, field, loc).into_owned()];
    match field {
        Field::MonthName | Field::MonthShort => {
            out.extend((1..=12).map(|m| loc.month_name(field, m).to_owned()));
        }
        Field::AmPm => out.extend(loc.am_pm.iter().cloned()),
        _ => out.push(field_text(field, range.max, loc)),
    }
    out
}

// --- colors ---------------------------------------------------------------------

/// `<input type=color>` value sanitization: a CSS color (hex or keyword)
/// becomes lowercase `#rrggbb`, anything else `#000000`.
pub fn sanitize_color(s: &str) -> String {
    let (r, g, b) = parse_color(s).unwrap_or((0, 0, 0));
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// An `rgb()`/`rgba()`/`hsl()`/`hsla()` color with plain numbers and
/// percentages (alpha ignored).
fn parse_color_function(s: &str) -> Option<(u8, u8, u8)> {
    let (name, args) = s.strip_suffix(')')?.split_once('(')?;
    let hsl = name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla");
    if !hsl && !name.eq_ignore_ascii_case("rgb") && !name.eq_ignore_ascii_case("rgba") {
        return None;
    }
    let mut parts = args
        .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
        .filter(|p| !p.is_empty());
    // A percentage counts as that part of `full`.
    let mut next = |full: f64| -> Option<f64> {
        let p = parts.next()?;
        match p.strip_suffix('%') {
            Some(n) => Some(n.parse::<f64>().ok()? / 100.0 * full),
            None => p.trim_end_matches("deg").parse().ok(),
        }
    };
    let byte = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    let color = if hsl {
        let (h, s, l) = (next(360.0)?, next(100.0)?, next(100.0)?);
        let (s, l) = ((s / 100.0).clamp(0.0, 1.0), (l / 100.0).clamp(0.0, 1.0));
        let f = |n: f64| {
            let k = (n + h / 30.0).rem_euclid(12.0);
            byte(255.0 * (l - s * l.min(1.0 - l) * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)))
        };
        (f(0.0), f(8.0), f(4.0))
    } else {
        (byte(next(255.0)?), byte(next(255.0)?), byte(next(255.0)?))
    };
    // At most an alpha follows.
    (parts.count() <= 1).then_some(color)
}

/// A hex color (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`; alpha ignored), an
/// `rgb()`/`hsl()` function (both with white space around allowed) or a CSS
/// color keyword.
pub fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let keyword = s;
    let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let d = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).ok();
        return match hex.len() {
            3 | 4 => Some((d(0, 1)? * 17, d(1, 1)? * 17, d(2, 1)? * 17)),
            6 | 8 => Some((d(0, 2)?, d(2, 2)?, d(4, 2)?)),
            _ => None,
        };
    }
    if s.ends_with(')') {
        return parse_color_function(s);
    }
    let s = keyword;
    if s.eq_ignore_ascii_case("transparent") {
        return Some((0, 0, 0));
    }
    NAMED_COLORS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(s))
        .map(|&(_, v)| ((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// CSS color keywords.
const NAMED_COLORS: [(&str, u32); 148] = [
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_parse_and_serialize_like_chrome() {
        let d = parse(DateKind::Date, "2026-12-20").unwrap();
        assert_eq!(to_number(DateKind::Date, &d), 1_797_724_800_000.0);
        assert!(parse(DateKind::Date, "2026-02-30").is_none());
        assert!(parse(DateKind::Date, "0000-01-01").is_none());
        assert!(parse(DateKind::Date, "275760-09-14").is_none());
        assert!(parse(DateKind::Date, "20261-01-01").is_some());
        assert_eq!(
            to_number(
                DateKind::Date,
                &parse(DateKind::Date, "275760-09-13").unwrap()
            ),
            MAX_MS
        );
        assert_eq!(
            to_number(DateKind::Month, &parse(DateKind::Month, "0001-01").unwrap()),
            -23_628.0
        );
        assert!(parse(DateKind::Month, "275760-10").is_none());
        let w = parse(DateKind::Week, "2026-W51").unwrap();
        assert_eq!(to_number(DateKind::Week, &w), 1_797_206_400_000.0);
        assert!(parse(DateKind::Week, "2026-W53").is_some());
        assert!(parse(DateKind::Week, "2026-w01").is_none());
        assert!(parse(DateKind::Week, "275760-W38").is_none());
        assert_eq!(sanitize(DateKind::Time, "13:45:30.2"), "13:45:30.2");
        assert_eq!(sanitize(DateKind::Time, "13:45:30.2501"), "");
        assert_eq!(sanitize(DateKind::Time, "24:00"), "");
        assert_eq!(
            sanitize(DateKind::DateTimeLocal, "2026-12-20 13:45:00.000"),
            "2026-12-20T13:45"
        );
        assert_eq!(
            sanitize(DateKind::DateTimeLocal, "2026-12-20T13:45:30.100"),
            "2026-12-20T13:45:30.1"
        );
        assert_eq!(sanitize(DateKind::DateTimeLocal, "2026-12-20t13:45"), "");
        let t = from_number(DateKind::Time, 3_723_100.0).unwrap();
        assert_eq!(serialize(DateKind::Time, &t), "01:02:03.100");
        for far in [1e300, -1e300, MAX_MS * 1.1] {
            assert_eq!(from_number(DateKind::Date, far), None);
            assert_eq!(from_number(DateKind::DateTimeLocal, far), None);
        }
        let t = from_number(DateKind::Time, -1000.0).unwrap();
        assert_eq!(serialize(DateKind::Time, &t), "23:59:59");
        let m = from_number(DateKind::Month, 12.7).unwrap();
        assert_eq!(serialize(DateKind::Month, &m), "1971-02");
        let w = from_number(DateKind::Week, 0.0).unwrap();
        assert_eq!(serialize(DateKind::Week, &w), "1970-W01");
        let d = from_number(DateKind::Date, -43_200_000.0).unwrap();
        assert_eq!(serialize(DateKind::Date, &d), "1969-12-31");
    }

    #[test]
    fn colors_sanitize_to_lowercase_hex() {
        assert_eq!(sanitize_color("#FF8800"), "#ff8800");
        assert_eq!(sanitize_color("red"), "#ff0000");
        assert_eq!(sanitize_color("#abc"), "#aabbcc");
        assert_eq!(sanitize_color(" #aabbcc"), "#aabbcc");
        assert_eq!(sanitize_color("red "), "#000000");
        assert_eq!(sanitize_color("rgb(1, 2, 3)"), "#010203");
        assert_eq!(sanitize_color("rgba(100% 0 0 / .5)"), "#ff0000");
        assert_eq!(sanitize_color("hsl(120 100% 50%)"), "#00ff00");
        assert_eq!(sanitize_color("rgb(1, 2)"), "#000000");
        assert_eq!(sanitize_color("#12345g"), "#000000");
        assert_eq!(sanitize_color(""), "#000000");
    }

    #[test]
    fn steps_and_messages_match_chrome() {
        set_locale(DateLocale::en_gb());
        let r = StepRange::new(DateKind::Date, None, None, Some("1.5"), None);
        assert_eq!(r.step, Some(2.0 * MS_PER_DAY));
        let r = StepRange::new(DateKind::Date, None, None, Some("0.4"), None);
        assert_eq!(r.step, Some(MS_PER_DAY));
        let r = StepRange::new(
            DateKind::Date,
            Some("2026-01-01"),
            Some("2026-01-10"),
            Some("7"),
            None,
        );
        let v = to_number(DateKind::Date, &Moment::date(2026, 1, 9));
        assert!(r.step_mismatch(v));
        assert_eq!(
            validation_message(DateKind::Date, &r, v, false, false, true),
            "Please enter a valid value. The nearest valid value is 08/01/2026."
        );
        let r = StepRange::new(DateKind::Time, Some("22:00"), Some("02:00"), None, None);
        let noon = 12.0 * 3_600_000.0;
        assert_eq!(range_flags(DateKind::Time, &r, noon), (true, true));
        assert_eq!(
            validation_message(DateKind::Time, &r, noon, true, true, false),
            "Value must be between 22:00 and 02:00."
        );
        let r = StepRange::new(DateKind::Week, None, Some("2026-W10"), None, None);
        assert_eq!(
            validation_message(DateKind::Week, &r, 0.0, false, true, false),
            "Value must be Week 10, 2026 or earlier."
        );
        let r = StepRange::new(DateKind::Time, Some("10:00:30"), None, None, None);
        assert_eq!(
            validation_message(DateKind::Time, &r, 0.0, true, false, false),
            "Value must be 10:00:30 or later."
        );
    }

    #[test]
    fn windows_patterns_become_editor_tokens() {
        let gb = DateLocale::en_gb();
        assert_eq!(
            edit_tokens(DateKind::Date, &gb, false, false),
            vec![
                Token::Field(Field::Day),
                Token::Lit("/".into()),
                Token::Field(Field::Month),
                Token::Lit("/".into()),
                Token::Field(Field::Year),
            ]
        );
        let us = DateLocale::en_us();
        let t: Vec<Field> = fields(&edit_tokens(DateKind::Time, &us, true, true)).collect();
        assert_eq!(
            t,
            [
                Field::Hour12,
                Field::Minute,
                Field::Second,
                Field::Millis,
                Field::AmPm
            ]
        );
        assert_eq!(
            parse_pattern("dddd, d MMMM yyyy"),
            vec![
                Token::Field(Field::Day),
                Token::Lit(" ".into()),
                Token::Field(Field::MonthName),
                Token::Lit(" ".into()),
                Token::Field(Field::Year),
            ]
        );
        // Field ranges narrow where min and max agree (Chrome: hours 9–17,
        // minutes stepping by 15 for step=900).
        let r = StepRange::new(
            DateKind::Time,
            Some("09:00"),
            Some("17:00"),
            Some("900"),
            None,
        );
        let ranges = field_ranges(DateKind::Time, &gb.short_time, &r);
        assert_eq!((ranges[0].min, ranges[0].max), (9, 17));
        assert_eq!((ranges[1].min, ranges[1].max, ranges[1].step), (0, 59, 15));
        let tokens = edit_tokens(DateKind::Date, &gb, false, false);
        assert!(compose(DateKind::Date, &tokens, &[Some(30), Some(2), Some(2026)]).is_none());
        assert_eq!(
            compose(DateKind::Date, &tokens, &[Some(20), Some(12), Some(2026)]),
            Some(Moment::date(2026, 12, 20))
        );
    }
}
