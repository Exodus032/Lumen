//! Selectors that look at text (`#?#li:has(span:has-text(Ad))`): CSS has no
//! such thing, so the page walks through their steps itself.

use crate::regex::Regex;

/// The names that need it, and the first step of each.
const TEXT: [&str; 2] = [":has-text(", ":-abp-contains("];
/// Operators of others that are not supported.
const FOREIGN: [&str; 12] = [
    ":-abp-properties(",
    ":xpath(",
    ":matches-css",
    ":matches-path(",
    ":matches-attr(",
    ":matches-media(",
    ":matches-prop(",
    ":min-text-length(",
    ":watch-attr(",
    ":remove(",
    ":others(",
    ":nth-ancestor(",
];
const DEEPEST: usize = 8;

#[derive(Debug)]
pub enum Text {
    Part(String),
    Like(Regex),
}

impl Text {
    /// `/an expression/i`, or a part of the text.
    pub fn parse(text: &str) -> Option<Text> {
        if let Some((source, flags)) = text.strip_prefix('/').and_then(|t| t.rsplit_once('/'))
            && flags
                .bytes()
                .all(|b| matches!(b, b'i' | b'u' | b'm' | b's'))
        {
            return Regex::parse(source, flags.contains('i')).map(Text::Like);
        }
        (!text.is_empty()).then(|| Text::Part(text.to_owned()))
    }

    pub fn is_in(&self, text: &str) -> bool {
        match self {
            Text::Part(part) => text.contains(&**part),
            Text::Like(regex) => regex.is_match(text.as_bytes()),
        }
    }
}

/// What the elements found so far go through.
#[derive(Debug)]
pub enum Step {
    /// On to those in them (the document at first) that this selects;
    /// `:scope` is where it starts.
    Find(String),
    /// Those of them that it matches.
    Is(String),
    /// Those with this text in them.
    Text(Text),
    /// On to the element right after, if it matches.
    Next(String),
    /// Those from which these steps lead somewhere.
    Has(Vec<Step>),
    /// On to what is so many levels above.
    Above(u32),
    /// On to the nearest one above that it matches.
    Closest(String),
}

/// Whether `selector` is more than CSS.
pub(crate) fn needed(selector: &str) -> bool {
    selector.contains(":upward(")
        || TEXT
            .iter()
            .chain(&FOREIGN)
            .any(|name| selector.contains(name))
}

/// The steps of `selector`; `None` if it is not understood.
pub fn parse(selector: &str) -> Option<Vec<Step>> {
    steps(selector.trim(), false, 0)
}

/// What is between the parentheses that open at the start of `text`, and the
/// rest.
fn argument(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    // (A parenthesis in a regular expression may stand alone.)
    let pattern = bytes.first() == Some(&b'/');
    let (mut depth, mut i, mut slash) = (1usize, 0, false);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'/' if pattern && i > 0 => slash = true,
            b'(' if !pattern => depth += 1,
            b')' if !pattern || slash => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[..i], &text[i + 1..]));
                }
            }
            b if pattern && !b.is_ascii_alphabetic() => slash = false,
            _ => {}
        }
        i += 1;
    }
    None
}

fn text_of(argument: &str) -> Option<Text> {
    let argument = argument.trim();
    let bare = ['"', '\''].iter().find_map(|&q| {
        let inner = argument.strip_prefix(q)?.strip_suffix(q)?;
        (!inner.is_empty()).then_some(inner)
    });
    match bare {
        Some(part) => Some(Text::Part(part.to_owned())),
        None => Text::parse(argument),
    }
}

/// `inner`: the selector of a `:has()`, relative to its element.
fn steps(mut rest: &str, inner: bool, level: usize) -> Option<Vec<Step>> {
    if level > DEEPEST || rest.contains(',') && has_list(rest) {
        return None;
    }
    let mut out: Vec<Step> = Vec::new();
    loop {
        // The CSS up to the next operator at this level.
        let bytes = rest.as_bytes();
        let (mut i, mut quote, mut brackets, mut depth) = (0, None, 0usize, 0usize);
        let mut operator = None;
        while i < bytes.len() {
            let b = bytes[i];
            match (b, quote) {
                (b'\\', _) => i += 1,
                (q, Some(open)) if q == open => quote = None,
                (_, Some(_)) => {}
                (b'"' | b'\'', None) => quote = Some(b),
                (b'[', None) => brackets += 1,
                (b']', None) => brackets = brackets.saturating_sub(1),
                (b'(', None) => depth += 1,
                (b')', None) => depth = depth.saturating_sub(1),
                (b':', None) if brackets == 0 => {
                    let here = rest.get(i..)?;
                    let text = TEXT.iter().copied().find(|name| here.starts_with(name));
                    let name = text
                        .or_else(|| here.starts_with(":upward(").then_some(":upward("))
                        .or_else(|| here.starts_with(":has(").then_some(":has("));
                    // (`:not(:has-text(…))` is no step.)
                    if depth > 0 && name.is_some_and(|name| name != ":has(") {
                        return None;
                    }
                    if let Some(name) = name.filter(|_| depth == 0) {
                        let (inside, after) = argument(&here[name.len()..])?;
                        if name != ":has(" || needed(inside) {
                            operator = Some((i, name, inside, after));
                            break;
                        }
                        i = rest.len() - after.len();
                        continue;
                    }
                    if FOREIGN.iter().any(|name| here.starts_with(name)) {
                        return None;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let css = &rest[..operator.as_ref().map_or(rest.len(), |o| o.0)];
        push_css(&mut out, css, inner)?;
        let Some((_, name, inside, after)) = operator else {
            return Some(out);
        };
        if out.is_empty() {
            out.push(Step::Find("*".to_owned()));
        }
        out.push(match name {
            ":has(" => Step::Has(steps(inside.trim(), true, level + 1)?),
            ":upward(" => match inside.trim().parse() {
                Ok(0) => return None,
                Ok(levels) => Step::Above(levels),
                Err(_) => Step::Closest(inside.trim().to_owned()),
            },
            _ => Step::Text(text_of(inside)?),
        });
        rest = after;
    }
}

/// Whether there is a comma outside of parentheses, brackets and quotes.
fn has_list(text: &str) -> bool {
    let (mut depth, mut quote, mut escaped) = (0i32, None, false);
    for b in text.bytes() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (b, quote) {
            (b'\\', _) => escaped = true,
            (q, Some(open)) if q == open => quote = None,
            (_, Some(_)) => {}
            (b'"' | b'\'', None) => quote = Some(b),
            (b'(' | b'[', None) => depth += 1,
            (b')' | b']', None) => depth -= 1,
            (b',', None) if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn push_css(out: &mut Vec<Step>, css: &str, inner: bool) -> Option<()> {
    let trimmed = css.trim();
    if trimmed.is_empty() {
        return Some(());
    }
    let combines = trimmed.starts_with(['>', '+', '~']);
    // (What stands beside an element is not in it.)
    let beside = trimmed.starts_with(['+', '~']);
    let step = if out.is_empty() && !inner {
        if combines {
            return None;
        }
        Step::Find(trimmed.to_owned())
    } else if beside {
        let next = trimmed.strip_prefix('+')?.trim();
        if out.is_empty() || next.contains([' ', '>', '+', '~']) && !next.contains('[') {
            return None;
        }
        Step::Next(next.to_owned())
    } else if combines || out.is_empty() || css.starts_with(' ') {
        Step::Find(format!(":scope {trimmed}"))
    } else {
        Step::Is(trimmed.to_owned())
    };
    out.push(step);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(selector: &str) -> String {
        parse(selector).map_or("-".to_owned(), |s| format!("{s:?}"))
    }

    #[test]
    fn steps_of_the_lists_rules() {
        assert_eq!(
            shown(".a > p:has-text(This is a paid ad)"),
            r#"[Find(".a > p"), Text(Part("This is a paid ad"))]"#
        );
        assert_eq!(
            shown("[x=\":has-text(\"] li:has(> span:has-text(Ad) b)"),
            r#"[Find("[x=\":has-text(\"] li"), Has([Find(":scope > span"), Text(Part("Ad")), Find(":scope b")])]"#
        );
        // What CSS can do stays one selector.
        assert_eq!(
            shown("li:has(a:not([b])):has-text(/^(Ad|X)$/i).c"),
            shown("li:has(a:not([b])):has-text(/^(Ad|X)$/i).c")
        );
        let steps = parse("li:has(a:not([b])):has-text(/^(Ad|X)$/i).c").unwrap();
        assert!(matches!(&steps[0], Step::Find(s) if s == "li:has(a:not([b]))"));
        assert!(matches!(&steps[1], Step::Text(t) if t.is_in("ad") && !t.is_in("adx")));
        assert!(matches!(&steps[2], Step::Is(s) if s == ".c"));
        assert_eq!(
            shown(":has-text(a):upward(2):upward(.b)"),
            r#"[Find("*"), Text(Part("a")), Above(2), Closest(".b")]"#
        );
        assert_eq!(
            shown("h2:has-text(a) + ul"),
            r#"[Find("h2"), Text(Part("a")), Next("ul")]"#
        );
        for odd in [
            "p:not(:has-text(a))",
            "p:has-text(a",
            "p:has-text()",
            "> p:has-text(a)",
            "p:has-text(a) ~ b",
            "a:has-text(x), b",
            "p:xpath(//a)",
            "p:upward(0):has-text(a)",
        ] {
            assert!(parse(odd).is_none(), "{odd}");
        }
    }
}
