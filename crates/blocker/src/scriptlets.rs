//! Small scripts a list runs in the pages of a site (`##+js(set, a.b,
//! true)`), in Lumen's own version: what the lists in use ask for.

const SOURCE: &str = include_str!("scriptlets.js");

/// The arguments of a call; `\,` is a comma in one.
fn arguments(call: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = call.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&',') => {
                chars.next();
                out.last_mut().expect("never empty").push(',');
            }
            ',' => out.push(String::new()),
            c => out.last_mut().expect("never empty").push(c),
        }
    }
    for argument in &mut out {
        let trimmed = argument.trim();
        let bare = ['"', '\''].iter().find_map(|&q| {
            let inner = trimmed.strip_prefix(q)?.strip_suffix(q)?;
            // (Two quotes alone are a value.)
            (!inner.is_empty()).then_some(inner)
        });
        *argument = bare.unwrap_or(trimmed).to_owned();
    }
    out
}

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '<' | '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What an inline script `call` stops has in its text, if that is what it
/// does: page script cannot, as the parser has its text already.
pub(crate) fn dropped(call: &str) -> Option<String> {
    let mut arguments = arguments(call);
    let name = arguments[0].trim_end_matches(".js");
    let of_scripts = arguments.len() == 3
        && matches!(name, "rmnt" | "remove-node-text")
        && arguments[1].eq_ignore_ascii_case("script");
    of_scripts.then(|| arguments.remove(2))
}

/// The script that does all `calls`; empty for none.
pub(crate) fn source(calls: &[&str]) -> String {
    let mut out = String::new();
    for call in calls {
        let arguments: Vec<String> = arguments(call).iter().map(|a| quoted(a)).collect();
        out.push_str(&format!("[{}],", arguments.join(",")));
    }
    if out.is_empty() {
        return out;
    }
    format!("({SOURCE})([{out}]);")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_keep_their_commas() {
        assert_eq!(
            arguments(r"nostif, \,G=null)\,clear(K), '', 'a b'"),
            ["nostif", ",G=null),clear(K)", "''", "a b"]
        );
        assert_eq!(quoted("a\"\\</script>\n"), r#""a\"\\\u003c/script>\u000a""#);
        assert_eq!(source(&[]), "");
        assert!(source(&["set, a, 1"]).ends_with(r#")([["set","a","1"],]);"#));
    }
}
