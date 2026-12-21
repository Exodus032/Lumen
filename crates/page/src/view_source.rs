//! `view-source:` documents: the fetched source as a table of numbered
//! lines (Chromium's view-source layout and colors), HTML tokens colored.

use std::fmt::Write as _;

/// Sources longer than this are shown uncolored (one text run per line).
const HIGHLIGHT_MAX: usize = 2 << 20;

/// A token class of the HTML highlighting (`None`: plain text).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Text,
    Tag,
    AttrName,
    AttrValue,
    Comment,
    Doctype,
}

impl Class {
    fn css(self) -> Option<&'static str> {
        Some(match self {
            Class::Text => return None,
            Class::Tag => "html-tag",
            Class::AttrName => "html-attribute-name",
            Class::AttrValue => "html-attribute-value",
            Class::Comment => "html-comment",
            Class::Doctype => "html-doctype",
        })
    }
}

/// Tokenizer state carried across lines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Text,
    /// Inside `<…>`; `quote` when in a quoted attribute value.
    Tag {
        quote: Option<char>,
        value: bool,
    },
    Comment,
    Doctype,
    /// Raw text of `<script>`/`<style>` until its end tag.
    Raw(&'static str),
}

fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// Colored runs of one line, continuing from `state`.
fn tokenize_line(line: &str, state: &mut State) -> Vec<(Class, String)> {
    let mut runs: Vec<(Class, String)> = Vec::new();
    let push = |runs: &mut Vec<(Class, String)>, class: Class, c: &str| match runs.last_mut() {
        Some((k, s)) if *k == class => s.push_str(c),
        _ => runs.push((class, c.to_owned())),
    };
    let mut rest = line;
    while !rest.is_empty() {
        match *state {
            State::Text => {
                if let Some(r) = rest.strip_prefix("<!--") {
                    push(&mut runs, Class::Comment, "<!--");
                    *state = State::Comment;
                    rest = r;
                } else if rest.starts_with("<!") {
                    push(&mut runs, Class::Doctype, "<!");
                    *state = State::Doctype;
                    rest = &rest[2..];
                } else if rest.starts_with('<')
                    && rest[1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '/')
                {
                    let name: String = rest[1..]
                        .trim_start_matches('/')
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    let closing = rest[1..].starts_with('/');
                    let len = 1 + usize::from(closing) + name.len();
                    push(&mut runs, Class::Tag, &rest[..len]);
                    rest = &rest[len..];
                    *state = State::Tag {
                        quote: None,
                        value: false,
                    };
                    if !closing {
                        let lower = name.to_ascii_lowercase();
                        if lower == "script" || lower == "style" {
                            // Raw text follows once the tag closes (a tag
                            // spanning lines loses this; only colors).
                            let end = if lower == "script" {
                                "</script"
                            } else {
                                "</style"
                            };
                            let (tag_runs, after, done) = finish_tag(rest, state);
                            for (k, s) in tag_runs {
                                push(&mut runs, k, &s);
                            }
                            rest = after;
                            if done {
                                *state = State::Raw(end);
                            }
                        }
                    }
                } else {
                    let n = rest[1..].find('<').map_or(rest.len(), |i| i + 1);
                    push(&mut runs, Class::Text, &rest[..n]);
                    rest = &rest[n..];
                }
            }
            State::Tag { .. } => {
                let (tag_runs, after, _) = finish_tag(rest, state);
                for (k, s) in tag_runs {
                    push(&mut runs, k, &s);
                }
                rest = after;
            }
            State::Comment => match rest.find("-->") {
                Some(i) => {
                    push(&mut runs, Class::Comment, &rest[..i + 3]);
                    rest = &rest[i + 3..];
                    *state = State::Text;
                }
                None => {
                    push(&mut runs, Class::Comment, rest);
                    rest = "";
                }
            },
            State::Doctype => match rest.find('>') {
                Some(i) => {
                    push(&mut runs, Class::Doctype, &rest[..i + 1]);
                    rest = &rest[i + 1..];
                    *state = State::Text;
                }
                None => {
                    push(&mut runs, Class::Doctype, rest);
                    rest = "";
                }
            },
            State::Raw(end) => {
                let lower = rest.to_ascii_lowercase();
                match lower.find(end) {
                    Some(i) => {
                        push(&mut runs, Class::Text, &rest[..i]);
                        rest = &rest[i..];
                        *state = State::Text;
                    }
                    None => {
                        push(&mut runs, Class::Text, rest);
                        rest = "";
                    }
                }
            }
        }
    }
    runs
}

/// The rest of a tag from inside it: attribute names and values up to
/// `>`. Returns the runs, the text after the tag and whether it closed.
fn finish_tag<'a>(mut rest: &'a str, state: &mut State) -> (Vec<(Class, String)>, &'a str, bool) {
    let mut runs: Vec<(Class, String)> = Vec::new();
    let mut push = |class: Class, s: &str| match runs.last_mut() {
        Some((k, t)) if *k == class => t.push_str(s),
        _ => runs.push((class, s.to_owned())),
    };
    while let Some(c) = rest.chars().next() {
        let State::Tag { quote, value } = *state else {
            break;
        };
        let len = c.len_utf8();
        match quote {
            Some(q) => {
                push(Class::AttrValue, &rest[..len]);
                if c == q {
                    *state = State::Tag {
                        quote: None,
                        value: false,
                    };
                }
            }
            None if c == '>' => {
                push(Class::Tag, ">");
                *state = State::Text;
                return (runs, &rest[1..], true);
            }
            None if c == '/' && rest[1..].starts_with('>') => {
                push(Class::Tag, "/>");
                *state = State::Text;
                return (runs, &rest[2..], true);
            }
            None if c == '"' || c == '\'' => {
                push(Class::AttrValue, &rest[..len]);
                *state = State::Tag {
                    quote: Some(c),
                    value: true,
                };
            }
            None if c == '=' => {
                push(Class::Text, "=");
                *state = State::Tag {
                    quote: None,
                    value: true,
                };
            }
            None if c.is_whitespace() => {
                push(Class::Text, &rest[..len]);
                *state = State::Tag {
                    quote: None,
                    value: false,
                };
            }
            None if value => push(Class::AttrValue, &rest[..len]),
            None => push(Class::AttrName, &rest[..len]),
        }
        rest = &rest[len..];
    }
    (runs, rest, false)
}

/// The view-source document (HTML text) for `source` fetched for
/// `inner_url`; `html` sources are colored.
pub(crate) fn render(view_url: &str, source: &str, html: bool) -> String {
    let mut out = String::with_capacity(source.len() * 2 + 1024);
    out.push_str("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>");
    escape(&mut out, view_url);
    out.push_str(
        "</title><style>\
         body{margin:0;font-family:monospace;font-size:13px;color:#000;background:#fff}\
         table{border-collapse:collapse;white-space:pre}\
         td{padding:0;vertical-align:baseline}\
         td.line-number{color:#999;text-align:right;padding:0 4px 0 5px;min-width:40px;user-select:none}\
         td.line-content{padding-left:10px}\
         .html-tag{color:#881280}\
         .html-attribute-name{color:#994500}\
         .html-attribute-value{color:#1a1aa6}\
         .html-comment{color:#236e25}\
         .html-doctype{color:#c0c0c0}\
         </style></head><body><table><tbody>",
    );
    let color = html && source.len() <= HIGHLIGHT_MAX;
    let mut state = State::Text;
    let lines: Vec<&str> = source.split('\n').collect();
    let count = if source.ends_with('\n') {
        lines.len() - 1
    } else {
        lines.len()
    };
    for (i, line) in lines.iter().take(count.max(1)).enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let _ = write!(
            out,
            "<tr><td class=\"line-number\">{}</td><td class=\"line-content\">",
            i + 1
        );
        if color {
            for (class, text) in tokenize_line(line, &mut state) {
                match class.css() {
                    Some(css) => {
                        let _ = write!(out, "<span class=\"{css}\">");
                        escape(&mut out, &text);
                        out.push_str("</span>");
                    }
                    None => escape(&mut out, &text),
                }
            }
        } else {
            escape(&mut out, line);
        }
        out.push_str("</td></tr>");
    }
    out.push_str("</tbody></table></body></html>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(line: &str) -> Vec<(Class, String)> {
        let mut state = State::Text;
        tokenize_line(line, &mut state)
    }

    #[test]
    fn tags_attributes_and_comments_are_classed() {
        assert_eq!(
            classes("<a href=\"x\" id=y>t</a><!-- c -->"),
            vec![
                (Class::Tag, "<a".to_owned()),
                (Class::Text, " ".to_owned()),
                (Class::AttrName, "href".to_owned()),
                (Class::Text, "=".to_owned()),
                (Class::AttrValue, "\"x\"".to_owned()),
                (Class::Text, " ".to_owned()),
                (Class::AttrName, "id".to_owned()),
                (Class::Text, "=".to_owned()),
                (Class::AttrValue, "y".to_owned()),
                (Class::Tag, ">".to_owned()),
                (Class::Text, "t".to_owned()),
                (Class::Tag, "</a>".to_owned()),
                (Class::Comment, "<!-- c -->".to_owned()),
            ]
        );
        // Script text is not markup: `<b>` inside it stays text.
        let mut state = State::Text;
        let runs = tokenize_line("<script>if (a<b) x();</script>", &mut state);
        assert!(
            runs.contains(&(Class::Text, "if (a<b) x();".to_owned())),
            "{runs:?}"
        );
    }

    #[test]
    fn rows_are_numbered_and_escaped() {
        let html = render("view-source:https://e.com/", "<p>a&b</p>\nline 2\n", true);
        assert!(html.contains("<td class=\"line-number\">1</td>"));
        assert!(html.contains("<td class=\"line-number\">2</td>"));
        assert!(!html.contains("<td class=\"line-number\">3</td>"));
        assert!(html.contains("a&amp;b"));
        assert!(html.contains("<span class=\"html-tag\">&lt;p&gt;</span>"));
    }
}
