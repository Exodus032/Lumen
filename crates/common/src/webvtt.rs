//! WebVTT (<https://w3c.github.io/webvtt/>): the file parser, and the tags
//! inside a cue's text. Regions are skipped, as in Chrome.

use crate::Url;
use crate::dom::{Document, HtmlParser};

/// A parsed file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct File {
    pub cues: Vec<Cue>,
    /// The `STYLE` blocks.
    pub styles: Vec<String>,
}

/// The alignments of a cue's line and position (`Auto`: only the position).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Anchor {
    #[default]
    Auto,
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    Start,
    #[default]
    Center,
    End,
    Left,
    Right,
}

/// The writing direction of a cue: `vertical:rl` is `GrowingLeft`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Vertical {
    #[default]
    Horizontal,
    GrowingLeft,
    GrowingRight,
}

/// Where a cue is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub vertical: Vertical,
    /// `line` counts lines, not percent.
    pub snap: bool,
    /// `None`: `auto`.
    pub line: Option<f64>,
    pub line_align: Anchor,
    /// Percent; `None`: `auto`.
    pub position: Option<f64>,
    pub position_align: Anchor,
    pub size: f64,
    pub align: Align,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            vertical: Vertical::Horizontal,
            snap: true,
            line: None,
            line_align: Anchor::Start,
            position: None,
            position_align: Anchor::Auto,
            size: 100.0,
            align: Align::Center,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub id: String,
    /// Seconds.
    pub start: f64,
    pub end: f64,
    pub settings: Settings,
    pub text: String,
}

/// The cues a video shows ([`crate::script::ScriptHost::media_cues_changed`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub cues: Vec<ShownCue>,
    /// The `STYLE` blocks of their files.
    pub styles: Vec<String>,
    /// The time of the video.
    pub now: f64,
    /// A caption track is showing, with or without a cue right now.
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShownCue {
    pub settings: Settings,
    pub text: String,
    /// How many showing tracks come before its own.
    pub track: u32,
}

const ARROW: &str = "-->";

/// The lines of a text, which end in CRLF, LF or CR.
struct Lines<'a> {
    rest: Option<&'a str>,
}

impl<'a> Lines<'a> {
    fn peek(&self) -> Option<(&'a str, Option<&'a str>)> {
        let rest = self.rest?;
        let Some(end) = rest.find(['\n', '\r']) else {
            return Some((rest, None));
        };
        let after = &rest[end..];
        let after = after.strip_prefix("\r\n").unwrap_or(&after[1..]);
        Some((&rest[..end], Some(after)))
    }
}

/// `None`: not a WebVTT file.
pub fn parse(text: &str) -> Option<File> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let clean;
    let text = if text.contains('\0') {
        clean = text.replace('\0', "\u{fffd}");
        &clean
    } else {
        text
    };
    let mut lines = Lines { rest: Some(text) };
    let (first, rest) = lines.peek()?;
    let title = first.strip_prefix("WEBVTT")?;
    if !title.is_empty() && !title.starts_with([' ', '\t']) {
        return None;
    }
    lines.rest = rest;
    let mut file = File::default();
    // The header ends at an empty line, or where a cue starts.
    while let Some((line, rest)) = lines.peek() {
        if line.contains(ARROW) {
            break;
        }
        lines.rest = rest;
        if line.is_empty() {
            break;
        }
    }
    while lines.rest.is_some() {
        block(&mut lines, &mut file);
    }
    // (Stable: cues of the same time stay in order.)
    file.cues
        .sort_by(|a, b| a.start.total_cmp(&b.start).then(b.end.total_cmp(&a.end)));
    Some(file)
}

/// One block: up to an empty line, or the timings of the next cue.
fn block(lines: &mut Lines<'_>, file: &mut File) {
    let mut buffer = String::new();
    let mut cue: Option<Cue> = None;
    let (mut arrow, mut style) = (false, false);
    let mut count = 0;
    while let Some((line, rest)) = lines.peek() {
        count += 1;
        if line.contains(ARROW) {
            if arrow || count > 2 {
                break;
            }
            arrow = true;
            cue = timings(line).map(|(start, end, settings)| Cue {
                id: std::mem::take(&mut buffer),
                start,
                end,
                settings,
                text: String::new(),
            });
            buffer.clear();
        } else if line.is_empty() {
            lines.rest = rest;
            break;
        } else {
            if count == 2
                && file.cues.is_empty()
                && cue.is_none()
                && buffer
                    .strip_prefix("STYLE")
                    .is_some_and(|r| r.trim_matches([' ', '\t', '\u{c}']).is_empty())
            {
                style = true;
                buffer.clear();
            }
            if !buffer.is_empty() {
                buffer.push('\n');
            }
            buffer.push_str(line);
        }
        lines.rest = rest;
    }
    if let Some(mut cue) = cue {
        cue.text = buffer;
        file.cues.push(cue);
    } else if style {
        file.styles.push(buffer);
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{c}' | '\n' | '\r')
}

fn timings(line: &str) -> Option<(f64, f64, Settings)> {
    let (start, rest) = timestamp(line.trim_start_matches(is_space))?;
    let rest = rest.trim_start_matches(is_space).strip_prefix(ARROW)?;
    let (end, rest) = timestamp(rest.trim_start_matches(is_space))?;
    Some((start, end, settings(rest)))
}

/// `[h…h:]mm:ss.ttt` at the start of `text`, and what follows.
fn timestamp(text: &str) -> Option<(f64, &str)> {
    // A run of digits.
    fn number(text: &str) -> Option<(&str, &str)> {
        let end = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        (end > 0).then(|| text.split_at(end))
    }
    let two = |text| {
        let (digits, rest) = number(text)?;
        (digits.len() == 2).then_some((digits.parse::<f64>().ok()?, rest))
    };
    let (first, rest) = number(text)?;
    let (second, rest) = two(rest.strip_prefix(':')?)?;
    let (hours, minutes, seconds, rest) = if let Some(rest) = rest.strip_prefix(':') {
        let (third, rest) = two(rest)?;
        (first.parse::<f64>().ok()?, second, third, rest)
    } else {
        if first.len() != 2 {
            return None;
        }
        (0.0, first.parse::<f64>().ok()?, second, rest)
    };
    let (millis, rest) = number(rest.strip_prefix('.')?)?;
    if millis.len() != 3 || minutes > 59.0 || seconds > 59.0 {
        return None;
    }
    let millis = millis.parse::<f64>().ok()?;
    let time = hours * 3600.0 + minutes * 60.0 + seconds + millis / 1000.0;
    time.is_finite().then_some((time, rest))
}

/// A number with nothing but digits around at most one dot.
fn plain_number(text: &str) -> Option<f64> {
    let mut parts = text.splitn(2, '.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (parts.all(digits))
        .then(|| text.parse::<f64>().ok())
        .flatten()
        .filter(|n| n.is_finite())
}

fn percentage(text: &str) -> Option<f64> {
    plain_number(text.strip_suffix('%')?).filter(|n| *n <= 100.0)
}

fn settings(text: &str) -> Settings {
    let mut out = Settings::default();
    for setting in text.split(is_space) {
        let Some((name, value)) = setting.split_once(':') else {
            continue;
        };
        apply(&mut out, name, value);
    }
    out
}

/// One setting; `None`: it does not count.
fn apply(out: &mut Settings, name: &str, value: &str) -> Option<()> {
    // `number[,alignment]`.
    let (number, anchor) = match value.split_once(',') {
        Some((number, anchor)) => (number, Some(anchor)),
        None => (value, None),
    };
    match name {
        "vertical" => {
            out.vertical = match value {
                "rl" => Vertical::GrowingLeft,
                "lr" => Vertical::GrowingRight,
                _ => return None,
            }
        }
        "line" => {
            let anchor = match anchor {
                None => None,
                Some("start") => Some(Anchor::Start),
                Some("center") => Some(Anchor::Center),
                Some("end") => Some(Anchor::End),
                Some(_) => return None,
            };
            let (line, snap) = if number.ends_with('%') {
                (percentage(number)?, false)
            } else if let Some(number) = number.strip_prefix('-') {
                (-plain_number(number)?, true)
            } else {
                (plain_number(number)?, true)
            };
            // (Without a sign: `-0`.)
            (out.line, out.snap) = (Some(line + 0.0), snap);
            if let Some(anchor) = anchor {
                out.line_align = anchor;
            }
        }
        "position" => {
            let anchor = match anchor {
                None => None,
                Some("line-left") => Some(Anchor::Start),
                Some("center") => Some(Anchor::Center),
                Some("line-right") => Some(Anchor::End),
                Some(_) => return None,
            };
            out.position = Some(percentage(number)?);
            if let Some(anchor) = anchor {
                out.position_align = anchor;
            }
        }
        "size" => out.size = percentage(value)?,
        "align" => {
            out.align = match value {
                "start" => Align::Start,
                "center" => Align::Center,
                "end" => Align::End,
                "left" => Align::Left,
                "right" => Align::Right,
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(())
}

/// An element of a cue's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Class,
    Italic,
    Bold,
    Underline,
    Ruby,
    RubyText,
    Voice,
    Language,
}

impl Tag {
    /// The name `::cue()` selects it by.
    pub fn name(self) -> &'static str {
        match self {
            Tag::Class => "c",
            Tag::Italic => "i",
            Tag::Bold => "b",
            Tag::Underline => "u",
            Tag::Ruby => "ruby",
            Tag::RubyText => "rt",
            Tag::Voice => "v",
            Tag::Language => "lang",
        }
    }

    fn from_name(name: &str) -> Option<Tag> {
        Some(match name {
            "c" => Tag::Class,
            "i" => Tag::Italic,
            "b" => Tag::Bold,
            "u" => Tag::Underline,
            "ruby" => Tag::Ruby,
            "rt" => Tag::RubyText,
            "v" => Tag::Voice,
            "lang" => Tag::Language,
            _ => return None,
        })
    }
}

/// A cue's text as a walk over its tree: every `Open` has its `Close`.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// (With its character references.)
    Text(String),
    /// What follows is said from here on (seconds).
    Time(f64),
    Open {
        tag: Tag,
        classes: Vec<String>,
        /// The voice, or the language (with its character references).
        value: Option<String>,
    },
    Close,
}

/// Elements deeper than this stay out of the tree.
const MAX_DEPTH: usize = 128;

/// `html` knows the character references.
pub fn cue_nodes(text: &str, html: &dyn HtmlParser) -> Vec<Node> {
    let mut out = tokens(text);
    if text.contains('&') {
        for node in &mut out {
            if let Node::Text(text)
            | Node::Open {
                value: Some(text), ..
            } = node
                && text.contains('&')
            {
                *text = with_references(text, html);
            }
        }
    }
    out
}

/// `text` (without tags) with its character references replaced.
fn with_references(text: &str, html: &dyn HtmlParser) -> String {
    let Ok(blank) = Url::parse("about:blank") else {
        return text.to_owned();
    };
    let mut doc = Document::new(blank);
    let context = doc.create_element("textarea", Vec::new());
    let nodes = html.parse_fragment(&mut doc, context, text);
    nodes.iter().filter_map(|&n| doc.text(n)).collect()
}

fn tokens(text: &str) -> Vec<Node> {
    let mut out = Vec::new();
    let mut open: Vec<Tag> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(inside) = rest.strip_prefix('<') else {
            let end = rest.find('<').unwrap_or(rest.len());
            out.push(Node::Text(rest[..end].to_owned()));
            rest = &rest[end..];
            continue;
        };
        let (token, after) = inside.split_once('>').unwrap_or((inside, ""));
        rest = after;
        if let Some(name) = token.strip_prefix('/') {
            close(name.trim_end_matches(is_space), &mut open, &mut out);
        } else if token.starts_with(|c: char| c.is_ascii_digit()) {
            if let Some((time, "")) = timestamp(token) {
                out.push(Node::Time(time));
            }
        } else if open.len() < MAX_DEPTH {
            start(token, &mut open, &mut out);
        }
    }
    out.extend(open.iter().map(|_| Node::Close));
    out
}

fn start(token: &str, open: &mut Vec<Tag>, out: &mut Vec<Node>) {
    let (name, value) = token.split_once(is_space).unwrap_or((token, ""));
    let mut names = name.split('.');
    let Some(tag) = names.next().and_then(Tag::from_name) else {
        return;
    };
    if tag == Tag::RubyText && open.last() != Some(&Tag::Ruby) {
        return;
    }
    open.push(tag);
    out.push(Node::Open {
        tag,
        classes: names.filter(|n| !n.is_empty()).map(str::to_owned).collect(),
        value: matches!(tag, Tag::Voice | Tag::Language).then(|| value.to_owned()),
    });
}

fn close(name: &str, open: &mut Vec<Tag>, out: &mut Vec<Node>) {
    let Some(tag) = Tag::from_name(name) else {
        return;
    };
    let levels = match open.as_slice() {
        [.., last] if *last == tag => 1,
        // (`</ruby>` also ends an open `<rt>`.)
        [.., Tag::Ruby, Tag::RubyText] if tag == Tag::Ruby => 2,
        _ => return,
    };
    for _ in 0..levels {
        open.pop();
        out.push(Node::Close);
    }
}
