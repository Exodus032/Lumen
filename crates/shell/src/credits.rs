//! `about:credits` (Chrome's `chrome://credits`): the free software Lumen is
//! made of, its copyright lines and licence texts. The list is made by
//! `licenses/generate.py` and stays packed in the program until the page is
//! opened; nothing of it is kept.

use std::fmt::Write as _;
use std::io::Read as _;

use crate::internal::esc;

pub const CREDITS_URL: &str = "about:credits";

static PACKED: &[u8] = include_bytes!("../../../licenses/licenses.z");

/// The licence list: a letter, a tab and a value per line. `P`/`B` start a
/// part of the browser or a tool that builds it (name, version, licence and
/// home page between tabs), `N` is its note, `C` a copyright line, `T` the
/// numbers of its texts; `X` starts a text, whose lines start with the tab.
fn unpack() -> String {
    let mut list = String::with_capacity(PACKED.len() * 6);
    flate2::read::ZlibDecoder::new(PACKED)
        .read_to_string(&mut list)
        .expect("the built-in licence list unpacks");
    list
}

/// The title and lines of text `number`.
fn text(list: &str, number: usize) -> Option<(&str, &str)> {
    let start = list.match_indices("\nX\t").nth(number)?.0 + 3;
    let (title, rest) = list[start..].split_once('\n')?;
    Some((title, &rest[..rest.find("\nX\t").unwrap_or(rest.len())]))
}

/// The page's title and body: the list, one text (`?text=N`) or everything
/// (`?text=all`).
pub fn page(query: Option<&str>) -> (String, String) {
    let list = unpack();
    let wanted = query.and_then(|q| q.strip_prefix("text="));
    if wanted == Some("all") {
        return ("All license texts".to_owned(), all_body(&list));
    }
    let one = wanted.and_then(|n| n.parse().ok());
    match one.and_then(|n| text(&list, n)) {
        Some((title, lines)) => (title.to_owned(), text_body(title, lines)),
        None => ("Credits".to_owned(), list_body(&list)),
    }
}

const BACK: &str = "<p><a href=\"about:credits\">All credits</a></p>";

/// The lines of a text without the tab in front of each.
fn push_text(html: &mut String, lines: &str) {
    html.push_str("<pre class=\"license\">");
    for line in lines.lines() {
        html.push_str(&esc(line.strip_prefix('\t').unwrap_or(line)));
        html.push('\n');
    }
    html.push_str("</pre>");
}

fn text_body(title: &str, lines: &str) -> String {
    let mut html = format!("{BACK}<h1>{}</h1><section>", esc(title));
    push_text(&mut html, lines);
    html.push_str("</section>");
    html
}

fn all_body(list: &str) -> String {
    let mut html = format!("{BACK}<h1>All license texts</h1>");
    let count = list.matches("\nX\t").count();
    for (title, lines) in (0..count).filter_map(|n| text(list, n)) {
        let _ = write!(html, "<section><h2>{}</h2>", esc(title));
        push_text(&mut html, lines);
        html.push_str("</section>");
    }
    html
}

fn list_body(list: &str) -> String {
    let parts_end = list.find("\nX\t").map_or(list.len(), |i| i + 1);
    let titles: Vec<&str> = list[parts_end..]
        .lines()
        .filter_map(|l| l.strip_prefix("X\t"))
        .collect();
    let mut html = String::with_capacity(parts_end * 3);
    html.push_str(
        "<h1>Credits</h1><p>Lumen is free software under the MIT or the Apache 2.0 license, \
         made by the Lumen authors. It contains the work of the projects below.</p>\
         <p><a href=\"about:credits?text=all\">All license texts on one page</a></p>\
         <section class=\"credits\"><h2>Parts of the browser</h2>",
    );
    let (mut open, mut tools) = (false, false);
    for line in list[..parts_end].lines() {
        let Some((kind, value)) = line.split_once('\t') else {
            continue;
        };
        match kind {
            "P" | "B" => {
                if std::mem::replace(&mut open, true) {
                    html.push_str("</div></details>");
                }
                if kind == "B" && !std::mem::replace(&mut tools, true) {
                    html.push_str(
                        "</section><section class=\"credits\"><h2>Tools that build it</h2>",
                    );
                }
                let mut fields = value.split('\t');
                let mut field = || fields.next().unwrap_or_default();
                let (name, version, license, url) = (field(), field(), field(), field());
                let _ = write!(
                    html,
                    "<details><summary>{0} <span class=\"muted\">{1}</span>\
                     <span class=\"muted small kind\">{2}</span></summary>\
                     <div class=\"about\"><p><a href=\"{3}\">{3}</a></p>",
                    esc(name),
                    esc(version),
                    esc(license),
                    esc(url),
                );
            }
            "N" => {
                let _ = write!(html, "<p>{}</p>", esc(value));
            }
            "C" => {
                let _ = write!(html, "<div>{}</div>", esc(value));
            }
            "T" => {
                html.push_str("<p>");
                for n in value.split(' ').filter_map(|n| n.parse::<usize>().ok()) {
                    if let Some(title) = titles.get(n) {
                        let _ = write!(
                            html,
                            "<a class=\"btn\" href=\"about:credits?text={n}\">{}</a> ",
                            esc(title)
                        );
                    }
                }
                html.push_str("</p>");
            }
            _ => {}
        }
    }
    if open {
        html.push_str("</div></details>");
    }
    html.push_str("</section>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    const HINT: &str = "run: python licenses/generate.py";

    /// Every package Cargo.lock names is known to the licence list, and none
    /// is listed that is gone.
    #[test]
    fn the_list_covers_cargo_lock() {
        let mut locked: Vec<String> = Vec::new();
        for package in include_str!("../../../Cargo.lock")
            .split("[[package]]")
            .skip(1)
        {
            let field = |name: &str| {
                package
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix(name)?
                            .strip_prefix(" = \"")?
                            .strip_suffix('"')
                    })
                    .unwrap_or_default()
            };
            if !field("name").starts_with("lumen-") {
                locked.push(format!("{} {}", field("name"), field("version")));
            }
        }
        let known: Vec<&str> = include_str!("../../../licenses/packages.txt")
            .lines()
            .collect();
        let names: Vec<&str> = known
            .iter()
            .filter_map(|l| Some(l.rsplit_once(' ')?.0))
            .collect();
        let missing: Vec<_> = locked
            .iter()
            .filter(|p| !names.contains(&p.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "no licence known for {missing:?}; {HINT}"
        );
        let gone: Vec<_> = names
            .iter()
            .filter(|p| !locked.iter().any(|l| l == *p))
            .collect();
        assert!(gone.is_empty(), "{gone:?} left Cargo.lock; {HINT}");

        // What is linked or builds the browser is in the list people read,
        // here and in the file, with a text.
        let list = unpack();
        let file = include_str!("../../../THIRD-PARTY-LICENSES.txt");
        for line in known {
            let (package, usage) = line.rsplit_once(' ').unwrap();
            let kind = match usage {
                "linked" => "P",
                "build" => "B",
                _ => continue,
            };
            let entry = format!("{kind}\t{}\t", package.replace(' ', "\t"));
            let rest = list
                .split_once(&entry)
                .unwrap_or_else(|| panic!("{package}; {HINT}"))
                .1;
            let texts = rest.split_once("\nT\t").unwrap().1.lines().next().unwrap();
            for n in texts.split(' ') {
                let (title, lines) = text(&list, n.parse().unwrap()).unwrap();
                assert!(!title.is_empty() && lines.len() > 100, "{package}: {title}");
            }
            assert!(
                file.contains(&format!("\n{package}\n")),
                "{package}; {HINT}"
            );
        }
    }

    #[test]
    fn the_page_links_every_text() {
        let (title, html) = page(None);
        assert_eq!(title, "Credits");
        for part in ["QuickJS-NG", "CORE-MATH", "cssparser", "Public Suffix List"] {
            assert!(html.contains(&format!("<summary>{part} ")), "{part}");
        }
        assert_eq!(
            html.matches("<details>").count(),
            html.matches("</details>").count()
        );
        let list = unpack();
        let count = list.matches("\nX\t").count();
        for n in 0..count {
            assert!(html.contains(&format!("text={n}\"")), "text {n} is linked");
            let (title, html) = page(Some(&format!("text={n}")));
            assert!(html.contains(&format!("<h1>{}</h1>", esc(&title))));
            assert!(html.len() > 200);
        }
        assert_eq!(page(Some(&format!("text={count}"))).0, "Credits");
        assert_eq!(page(Some("text=all")).1.matches("<pre").count(), count);
        // Nothing of a text is markup.
        assert!(!page(Some("text=all")).1.contains("<year>"));
    }
}
