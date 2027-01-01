//! CSS Grid values: track lists with line names and `repeat()`,
//! `grid-template-areas`, line placements (`grid-row-start: name 2`), and
//! the per-container line-name table used to resolve named lines and areas
//! to line numbers (layout only ever sees numbers).

use std::sync::Arc;

use cssparser::{Parser, Token};
use lumen_common::style::GridLine;

use crate::values::{LP_NONNEG, LenSpec, PResult, fail, ident_lower, parse_integer, parse_length};

/// A specified track size.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TrackSpec {
    Auto,
    Len(LenSpec),
    Fr(f32),
    MinContent,
    MaxContent,
    MinMax(Box<TrackSpec>, Box<TrackSpec>),
    FitContent(LenSpec),
}

/// One entry of a track list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TrackItem {
    Track(TrackSpec),
    /// `repeat(auto-fill | auto-fit, …)` (`fit` = auto-fit).
    AutoRepeat {
        fit: bool,
        tracks: Vec<TrackSpec>,
    },
}

/// `grid-template-rows/columns`: tracks (integer repeats expanded) plus
/// line names as `(name, 1-based line)`. Names inside an auto repeat are
/// numbered as if it repeated once.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TrackList {
    pub items: Vec<TrackItem>,
    pub names: Vec<(Arc<str>, i16)>,
}

/// Upper bound on expanded tracks (guards `repeat(10000, …)`).
const MAX_TRACKS: usize = 1000;

fn line_names(input: &mut Parser<'_>) -> PResult<Vec<Arc<str>>> {
    input.expect_square_bracket_block()?;
    input.parse_nested_block(|i| {
        let mut out = Vec::new();
        while !i.is_exhausted() {
            let name = i.expect_ident()?;
            if matches!(&*name.to_ascii_lowercase(), "span" | "auto") {
                return fail();
            }
            out.push(Arc::from(name.as_ref()));
        }
        Ok(out)
    })
}

fn track_breadth(input: &mut Parser<'_>) -> PResult<TrackSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return Ok(match id.as_str() {
            "auto" => TrackSpec::Auto,
            "min-content" => TrackSpec::MinContent,
            "max-content" => TrackSpec::MaxContent,
            _ => return fail(),
        });
    }
    let state = input.state();
    if let Ok(Token::Dimension { value, unit, .. }) = input.next().cloned()
        && unit.eq_ignore_ascii_case("fr")
        && value >= 0.0
    {
        return Ok(TrackSpec::Fr(value));
    }
    input.reset(&state);
    Ok(TrackSpec::Len(parse_length(input, LP_NONNEG)?))
}

pub(crate) fn track_size(input: &mut Parser<'_>) -> PResult<TrackSpec> {
    if let Ok(t) = input.try_parse(track_breadth) {
        return Ok(t);
    }
    let name = input.expect_function()?.to_ascii_lowercase();
    match name.as_str() {
        "minmax" => input.parse_nested_block(|i| {
            let a = track_breadth(i)?;
            if matches!(a, TrackSpec::Fr(_)) {
                return fail();
            }
            i.expect_comma()?;
            let b = track_breadth(i)?;
            Ok(TrackSpec::MinMax(Box::new(a), Box::new(b)))
        }),
        "fit-content" => {
            input.parse_nested_block(|i| Ok(TrackSpec::FitContent(parse_length(i, LP_NONNEG)?)))
        }
        _ => fail(),
    }
}

enum Repeat {
    Count(usize),
    Auto { fit: bool },
}

/// The pattern inside `repeat()`: count, tracks and names (offsets from the
/// repeat's first line).
type RepeatPattern = (Repeat, Vec<TrackSpec>, Vec<(Arc<str>, usize)>);

fn repeat(input: &mut Parser<'_>) -> PResult<RepeatPattern> {
    input.expect_function_matching("repeat")?;
    input.parse_nested_block(|i| {
        let count = if let Ok(n) = i.try_parse(parse_integer) {
            if n < 1 {
                return fail();
            }
            Repeat::Count(n as usize)
        } else {
            match &*ident_lower(i)? {
                "auto-fill" => Repeat::Auto { fit: false },
                "auto-fit" => Repeat::Auto { fit: true },
                _ => return fail(),
            }
        };
        i.expect_comma()?;
        let mut tracks = Vec::new();
        let mut names = Vec::new();
        loop {
            if let Ok(n) = i.try_parse(line_names) {
                names.extend(n.into_iter().map(|n| (n, tracks.len())));
            }
            match i.try_parse(track_size) {
                Ok(t) => tracks.push(t),
                Err(_) => break,
            }
        }
        if tracks.is_empty() {
            return fail();
        }
        Ok((count, tracks, names))
    })
}

/// `none | <track-list>` (with `[names]` and `repeat()`).
pub(crate) fn track_list(input: &mut Parser<'_>) -> PResult<TrackList> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(TrackList::default());
    }
    let mut list = TrackList::default();
    let mut line: usize = 1;
    let mut auto_seen = false;
    let line_no = |l: usize| l.min(i16::MAX as usize) as i16;
    loop {
        if let Ok(n) = input.try_parse(line_names) {
            list.names.extend(n.into_iter().map(|n| (n, line_no(line))));
        }
        if let Ok(t) = input.try_parse(track_size) {
            list.items.push(TrackItem::Track(t));
            line += 1;
            continue;
        }
        let Ok((count, tracks, names)) = input.try_parse(repeat) else {
            break;
        };
        match count {
            Repeat::Count(n) => {
                for _ in 0..n {
                    if list.items.len() + tracks.len() > MAX_TRACKS {
                        break;
                    }
                    for (name, off) in &names {
                        list.names.push((name.clone(), line_no(line + off)));
                    }
                    list.items
                        .extend(tracks.iter().cloned().map(TrackItem::Track));
                    line += tracks.len();
                }
            }
            Repeat::Auto { fit } => {
                if auto_seen {
                    return fail();
                }
                auto_seen = true;
                for (name, off) in names {
                    list.names.push((name, line_no(line + off)));
                }
                line += tracks.len();
                list.items.push(TrackItem::AutoRepeat { fit, tracks });
            }
        }
    }
    if list.items.is_empty() {
        return fail();
    }
    Ok(list)
}

/// `grid-template-areas`: named rectangles as `(name, [row_start,
/// row_end, col_start, col_end])` lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GridAreas {
    pub areas: Vec<(Arc<str>, [i16; 4])>,
    /// The rows with one space between their cells (as Chrome's
    /// `getComputedStyle` has them).
    pub rows: Arc<[Arc<str>]>,
}

/// Cells of one area row string; `None` = a null cell (`.`).
fn area_row(s: &str) -> Option<Vec<Option<&str>>> {
    let mut cells = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    let name_char = |c: char| c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii();
    while i < s.len() {
        let c = s[i..].chars().next()?;
        if c.is_whitespace() {
            i += c.len_utf8();
        } else if c == '.' {
            while i < s.len() && bytes[i] == b'.' {
                i += 1;
            }
            cells.push(None);
        } else if name_char(c) {
            let start = i;
            while let Some(c) = s[i..].chars().next()
                && name_char(c)
            {
                i += c.len_utf8();
            }
            cells.push(Some(&s[start..i]));
        } else {
            return None;
        }
    }
    Some(cells)
}

/// Build areas from row strings; `None` if not rectangular.
pub(crate) fn build_areas(rows: &[String]) -> Option<GridAreas> {
    let grid: Vec<Vec<Option<&str>>> = rows.iter().map(|r| area_row(r)).collect::<Option<_>>()?;
    let width = grid.first()?.len();
    if width == 0 || grid.iter().any(|r| r.len() != width) {
        return None;
    }
    let mut areas: Vec<(Arc<str>, [i16; 4])> = Vec::new();
    for (r, row) in grid.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let Some(name) = cell else { continue };
            if areas.iter().any(|(n, _)| &**n == *name) {
                continue;
            }
            // The first occurrence is the top-left corner: extend right/down.
            let mut c2 = c;
            while c2 + 1 < width && row[c2 + 1] == Some(name) {
                c2 += 1;
            }
            let mut r2 = r;
            while r2 + 1 < grid.len() && grid[r2 + 1][c] == Some(name) {
                r2 += 1;
            }
            let count = grid.iter().flatten().filter(|x| **x == Some(*name)).count();
            if count != (r2 - r + 1) * (c2 - c + 1)
                || (r..=r2).any(|y| (c..=c2).any(|x| grid[y][x] != Some(name)))
            {
                return None;
            }
            let l = |v: usize| (v + 1).min(i16::MAX as usize) as i16;
            areas.push((Arc::from(*name), [l(r), l(r2 + 1), l(c), l(c2 + 1)]));
        }
    }
    Some(GridAreas {
        areas,
        rows: grid
            .iter()
            .map(|row| {
                let cells: Vec<&str> = row.iter().map(|c| c.unwrap_or(".")).collect();
                Arc::from(cells.join(" "))
            })
            .collect(),
    })
}

/// `none | <string>+`.
pub(crate) fn parse_areas(input: &mut Parser<'_>) -> PResult<Option<Arc<GridAreas>>> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(None);
    }
    let mut rows = Vec::new();
    while let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        rows.push(s.to_string());
    }
    if rows.is_empty() {
        return fail();
    }
    build_areas(&rows)
        .map(|a| Some(Arc::new(a)))
        .map_or_else(fail, Ok)
}

/// `grid-template: <rows-with-area-strings> [/ <columns>]?`: rows, areas,
/// columns. Each string may be preceded/followed by line names and followed
/// by a row size.
pub(crate) fn template_with_areas(
    input: &mut Parser<'_>,
) -> PResult<(TrackList, Arc<GridAreas>, TrackList)> {
    let mut rows = TrackList::default();
    let mut strings = Vec::new();
    let mut line: i16 = 1;
    loop {
        let before = input.try_parse(line_names).unwrap_or_default();
        let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) else {
            if !before.is_empty() {
                return fail();
            }
            break;
        };
        rows.names.extend(before.into_iter().map(|n| (n, line)));
        strings.push(s.to_string());
        let size = input.try_parse(track_size).unwrap_or(TrackSpec::Auto);
        rows.items.push(TrackItem::Track(size));
        line = line.saturating_add(1);
        if let Ok(after) = input.try_parse(line_names) {
            rows.names.extend(after.into_iter().map(|n| (n, line)));
        }
    }
    if strings.is_empty() {
        return fail();
    }
    let areas = build_areas(&strings).map_or_else(fail, Ok)?;
    let cols = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        let cols = track_list(input)?;
        if cols
            .items
            .iter()
            .any(|t| matches!(t, TrackItem::AutoRepeat { .. }))
        {
            return fail();
        }
        cols
    } else {
        TrackList::default()
    };
    Ok((rows, Arc::new(areas), cols))
}

/// Specified `grid-row-start` etc.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum GridLineSpec {
    Auto,
    Line(i16),
    Span {
        n: u16,
        /// The `<custom-ident>` of `span <name>` (`None` for `span 2`).
        name: Option<Arc<str>>,
    },
    /// `<custom-ident>` (`nth: None`) or `<integer> <custom-ident>`.
    Named {
        name: Arc<str>,
        nth: Option<i16>,
    },
}

impl GridLineSpec {
    /// A lone `<custom-ident>` (copied into omitted shorthand parts).
    pub fn is_lone_ident(&self) -> bool {
        matches!(self, GridLineSpec::Named { nth: None, .. })
    }
}

pub(crate) fn grid_line(input: &mut Parser<'_>) -> PResult<GridLineSpec> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(GridLineSpec::Auto);
    }
    let mut span = false;
    let mut num: Option<i32> = None;
    let mut name: Option<Arc<str>> = None;
    for _ in 0..3 {
        if !span && input.try_parse(|i| i.expect_ident_matching("span")).is_ok() {
            span = true;
        } else if num.is_none()
            && let Ok(n) = input.try_parse(parse_integer)
        {
            num = Some(n);
        } else if name.is_none()
            && let Ok(id) = input.try_parse(|i| -> PResult<Arc<str>> {
                let id = i.expect_ident()?.clone();
                if matches!(&*id.to_ascii_lowercase(), "span" | "auto") {
                    fail()
                } else {
                    Ok(Arc::from(id.as_ref()))
                }
            })
        {
            name = Some(id);
        } else {
            break;
        }
    }
    let clamp = |n: i32| n.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    match (span, num, name) {
        (true, Some(n), name) if n > 0 => Ok(GridLineSpec::Span {
            n: n.min(u16::MAX as i32) as u16,
            name,
        }),
        // `span <name>` needs placement to resolve: approximated as `span 1`.
        (true, None, Some(name)) => Ok(GridLineSpec::Span {
            n: 1,
            name: Some(name),
        }),
        (false, Some(n), None) if n != 0 => Ok(GridLineSpec::Line(clamp(n))),
        (false, Some(n), Some(name)) if n != 0 => Ok(GridLineSpec::Named {
            name,
            nth: Some(clamp(n)),
        }),
        (false, None, Some(name)) => Ok(GridLineSpec::Named { name, nth: None }),
        _ => fail(),
    }
}

/// Line names of a grid container (explicit names plus the implicit
/// `<area>-start`/`<area>-end` names of its template areas).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GridNames {
    pub rows: Vec<(Arc<str>, i16)>,
    pub cols: Vec<(Arc<str>, i16)>,
    /// A subgrid whose place in the parent, and so which of its lines it has,
    /// only the layout finds: other names say nothing.
    pub open_rows: bool,
    pub open_cols: bool,
    /// How many tracks a subgrid has of its parent's (rows, columns), as far
    /// as its place says.
    pub spans: (Option<u16>, Option<u16>),
}

impl GridNames {
    /// Add the lines a subgrid at `place` has of its parent's: `parent` and
    /// the number of tracks it states (none if it is a subgrid itself).
    pub fn inherit(
        own: Option<GridNames>,
        parent: Option<&GridNames>,
        place: (GridLine, GridLine),
        tracks: usize,
        row: bool,
    ) -> Option<GridNames> {
        let of_parent = parent.and_then(|g| if row { g.spans.0 } else { g.spans.1 });
        let open = parent.is_some_and(|g| if row { g.open_rows } else { g.open_cols });
        let count = of_parent.map_or(tracks as i16, |n| n as i16) + 1;
        let line = |l: i16| if l < 0 { count + 1 + l } else { l };
        let span = match place {
            _ if open => None,
            (GridLine::Line(a), GridLine::Line(b)) => {
                let (a, b) = (line(a), line(b));
                Some((a.min(b), a.max(b)))
            }
            (GridLine::Line(a), GridLine::Span(n)) => Some((line(a), line(a) + n as i16)),
            (GridLine::Span(n), GridLine::Line(b)) => Some((line(b) - n as i16, line(b))),
            (GridLine::Line(a), GridLine::Auto) => Some((line(a), line(a) + 1)),
            (GridLine::Auto, GridLine::Line(b)) => Some((line(b) - 1, line(b))),
            _ => None,
        };
        let mut names = own.unwrap_or_default();
        match span {
            Some((first, last)) => {
                let tracks = u16::try_from(last - first).ok();
                *(if row {
                    &mut names.spans.0
                } else {
                    &mut names.spans.1
                }) = tracks;
                let of = parent.map_or(&[][..], |g| if row { &g.rows } else { &g.cols });
                let of = of.iter().filter(|(_, l)| (first..=last).contains(l));
                let list = if row {
                    &mut names.rows
                } else {
                    &mut names.cols
                };
                list.extend(of.map(|(name, l)| (name.clone(), l - first + 1)));
                list.sort_by_key(|(_, l)| *l);
            }
            None if row => names.open_rows = true,
            None => names.open_cols = true,
        }
        (names != GridNames::default()).then_some(names)
    }

    pub fn build(
        rows: Option<&TrackList>,
        cols: Option<&TrackList>,
        areas: Option<&GridAreas>,
    ) -> Option<GridNames> {
        let mut g = GridNames::default();
        if let Some(r) = rows {
            g.rows.extend(r.names.iter().cloned());
        }
        if let Some(c) = cols {
            g.cols.extend(c.names.iter().cloned());
        }
        if let Some(a) = areas {
            for (name, [rs, re, cs, ce]) in &a.areas {
                let start: Arc<str> = Arc::from(format!("{name}-start"));
                let end: Arc<str> = Arc::from(format!("{name}-end"));
                g.rows.push((start.clone(), *rs));
                g.rows.push((end.clone(), *re));
                g.cols.push((start, *cs));
                g.cols.push((end, *ce));
            }
        }
        if g.rows.is_empty() && g.cols.is_empty() {
            return None;
        }
        g.rows.sort_by_key(|(_, l)| *l);
        g.cols.sort_by_key(|(_, l)| *l);
        Some(g)
    }

    /// Resolve a placement against the container's names; unknown names
    /// refer to implicit lines.
    pub fn resolve(
        names: Option<&GridNames>,
        spec: &GridLineSpec,
        row: bool,
        start: bool,
    ) -> GridLine {
        let named = |name: &str, nth: i16| -> GridLine {
            let list = names.map_or(&[][..], |g| if row { &g.rows } else { &g.cols });
            let lines: Vec<i16> = list
                .iter()
                .filter(|(n, _)| &**n == name)
                .map(|(_, l)| *l)
                .collect();
            let idx = if nth > 0 {
                (nth as usize).checked_sub(1)
            } else {
                lines.len().checked_sub(nth.unsigned_abs() as usize)
            };
            // (All implicit lines have the name; they count on.)
            let known = (lines.len().min(i16::MAX as usize) as i16) * nth.signum();
            let open = names.is_some_and(|g| if row { g.open_rows } else { g.open_cols });
            match idx.and_then(|i| lines.get(i)) {
                Some(&l) => GridLine::Line(l),
                None if open => GridLine::Auto,
                None => GridLine::Implicit(nth - known),
            }
        };
        match spec {
            GridLineSpec::Auto => GridLine::Auto,
            GridLineSpec::Line(n) => GridLine::Line(*n),
            GridLineSpec::Span { n, .. } => GridLine::Span(*n),
            GridLineSpec::Named { name, nth: Some(n) } => named(name, *n),
            GridLineSpec::Named { name, nth: None } => {
                let suffix = if start { "-start" } else { "-end" };
                match named(&format!("{name}{suffix}"), 1) {
                    GridLine::Implicit(_) | GridLine::Auto => named(name, 1),
                    found => found,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(s: &str) -> TrackList {
        Parser::new(s).parse_entirely(track_list).expect(s)
    }

    #[test]
    fn track_lists_with_names() {
        let l = list("[a] 100px [b c] repeat(2, [r] 1fr) [d]");
        assert_eq!(l.items.len(), 3);
        let names: Vec<(&str, i16)> = l.names.iter().map(|(n, l)| (&**n, *l)).collect();
        assert_eq!(
            names,
            [("a", 1), ("b", 2), ("c", 2), ("r", 2), ("r", 3), ("d", 4)]
        );
        let l = list("100px repeat(auto-fill, minmax(100px, 1fr)) 50px");
        assert!(
            matches!(&l.items[1], TrackItem::AutoRepeat { fit: false, tracks } if tracks.len() == 1)
        );
        assert!(
            Parser::new("repeat(auto-fit, 1fr) repeat(auto-fill, 1fr)")
                .parse_entirely(track_list)
                .is_err()
        );
        assert!(matches!(
            list("fit-content(200px)").items[0],
            TrackItem::Track(TrackSpec::FitContent(_))
        ));
    }

    #[test]
    fn areas() {
        let a = build_areas(&["a a b".into(), "c c b".into(), ". . b".into()]).unwrap();
        assert_eq!(a.areas[0], (Arc::from("a"), [1, 2, 1, 3]));
        assert_eq!(a.areas[1], (Arc::from("b"), [1, 4, 3, 4]));
        assert!(build_areas(&["a b a".into()]).is_none(), "not rectangular");
        assert!(build_areas(&["a b".into(), "a".into()]).is_none(), "ragged");
        let names = GridNames::build(None, None, Some(&a));
        let line = |s: &str, row, start| {
            let spec = Parser::new(s).parse_entirely(grid_line).unwrap();
            GridNames::resolve(names.as_ref(), &spec, row, start)
        };
        assert_eq!(line("b", false, true), GridLine::Line(3));
        assert_eq!(line("b", true, false), GridLine::Line(4));
        assert_eq!(line("zzz", true, true), GridLine::Implicit(1));
        assert_eq!(line("2 b-start", true, true), GridLine::Implicit(1));
        assert_eq!(line("-3 b-start", true, true), GridLine::Implicit(-2));
    }
}
