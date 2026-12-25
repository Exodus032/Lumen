//! The WebVTT parser against what Chromium 149 reads from the same files.
//!
//! `fixtures/webvtt.txt`: a line per file (name, number of cues or `error`,
//! text), then one per cue as a page sees it, separated by tabs.

use lumen_common::webvtt::{self, Align, Anchor, Vertical};

fn text(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('0') => '\0',
                Some('b') => '\u{feff}',
                _ => '\\',
            },
            c => c,
        });
    }
    out
}

/// `None`: `auto`.
fn number(field: &str) -> Option<f64> {
    (field != "auto").then(|| field.parse().expect("a number"))
}

fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() < 1e-6,
        _ => a == b,
    }
}

#[test]
fn files_read_like_in_chromium() {
    let mut lines = include_str!("fixtures/webvtt.txt").lines().peekable();
    let mut files = 0;
    while let Some(line) = lines.next() {
        let file: Vec<&str> = line.split('\t').collect();
        let [_, name, count, source] = file[..] else {
            panic!("{line}");
        };
        files += 1;
        let cues = webvtt::parse(&text(source)).map(|f| f.cues);
        if count == "error" {
            assert_eq!(cues, None, "{name}");
            continue;
        }
        let cues = cues.unwrap_or_else(|| panic!("{name} is a WebVTT file"));
        assert_eq!(cues.len().to_string(), count, "{name}: {cues:#?}");
        for cue in cues {
            let line = lines.next().expect("a cue");
            let f: Vec<&str> = line.split('\t').collect();
            let s = cue.settings;
            let vertical = match s.vertical {
                Vertical::Horizontal => "",
                Vertical::GrowingLeft => "rl",
                Vertical::GrowingRight => "lr",
            };
            let align = match s.align {
                Align::Start => "start",
                Align::Center => "center",
                Align::End => "end",
                Align::Left => "left",
                Align::Right => "right",
            };
            let good = cue.id == text(f[1])
                && same(Some(cue.start), number(f[2]))
                && same(Some(cue.end), number(f[3]))
                && vertical == f[4]
                && s.snap.to_string() == f[5]
                && same(s.line, number(f[6]))
                && same(s.position, number(f[7]))
                && same(Some(s.size), number(f[8]))
                && align == f[9]
                && cue.text == text(f[10]);
            assert!(good, "{name}: {cue:?} is not {line:?}");
        }
    }
    assert!(files >= 10);
}

#[test]
fn style_blocks_and_alignments() {
    let file = webvtt::parse(
        "WEBVTT\n\nSTYLE\n::cue { color: lime }\n::cue(b) {}\n\nSTYLE \nx\n\n\
         00:00.000 --> 00:01.000 line:3,end position:50%,line-right\na\n\nSTYLE\nlate",
    )
    .expect("a file");
    assert_eq!(file.styles, ["::cue { color: lime }\n::cue(b) {}", "x"]);
    let s = file.cues[0].settings;
    assert_eq!((s.line_align, s.position_align), (Anchor::End, Anchor::End));
}
