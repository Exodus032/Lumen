//! The HTML directionality algorithm (`dir=auto`, `<bdi>`, `:dir()`).

use crate::dom::{Document, Namespace, NodeId};
use crate::forms::InputType;
use crate::style::Direction;

/// Bidi class of `c` restricted to what the directionality algorithm needs:
/// `Some(Rtl)` for R/AL, `Some(Ltr)` for L, `None` for weak/neutral.
fn strong_direction(c: char) -> Option<Direction> {
    let u = c as u32;
    let rtl = matches!(u,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF);
    if rtl {
        Some(Direction::Rtl)
    } else if c.is_alphabetic() {
        Some(Direction::Ltr)
    } else {
        None
    }
}

/// HTML "auto directionality": the first strong character of the
/// element's descendant text, skipping `script`/`style`/`textarea` and
/// descendants with their own `dir` attribute (and `<bdi>`); LTR when none.
pub fn auto_direction(doc: &Document, id: NodeId) -> Direction {
    if let Some(e) = doc.element(id)
        && (e.is("textarea")
            || InputType::of(e).is_some_and(|t| {
                matches!(
                    t,
                    InputType::Text
                        | InputType::Search
                        | InputType::Tel
                        | InputType::Url
                        | InputType::Email
                        | InputType::Hidden
                        | InputType::Submit
                        | InputType::Reset
                        | InputType::Button
                )
            }))
    {
        let current = doc.control(id).and_then(|c| c.value.as_deref());
        let text = match current {
            Some(value) => value.to_owned(),
            None if e.is("textarea") => doc.text_content(id),
            None => e.attr("value").unwrap_or("").to_owned(),
        };
        return text
            .chars()
            .find_map(strong_direction)
            .unwrap_or(Direction::Ltr);
    }
    let mut stack: Vec<NodeId> = doc.children(id).collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        let node = doc.node(n);
        if let Some(t) = node.as_text() {
            if let Some(d) = t.chars().find_map(strong_direction) {
                return d;
            }
        } else if let Some(e) = node.as_element() {
            let skip = e.has_attr("dir")
                || (e.namespace == Namespace::Html
                    && matches!(e.name.as_str(), "script" | "style" | "textarea" | "bdi"));
            if !skip {
                let start = stack.len();
                stack.extend(doc.children(n));
                stack[start..].reverse();
            }
        }
    }
    Direction::Ltr
}

/// The element's directionality (HTML §3.2.6.4), used by `:dir()`.
pub fn directionality(doc: &Document, id: NodeId) -> Direction {
    for n in std::iter::once(id).chain(doc.ancestors(id)) {
        let Some(e) = doc.element(n) else { continue };
        match e
            .attr("dir")
            .map(|d| d.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("ltr") => return Direction::Ltr,
            Some("rtl") => return Direction::Rtl,
            Some("auto") => return auto_direction(doc, n),
            _ if e.is("bdi") => return auto_direction(doc, n),
            _ => {}
        }
    }
    Direction::Ltr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::DocBuilder;

    #[test]
    fn auto_directionality() {
        let doc = DocBuilder::new("https://example.com/")
            .open("div", &[("id", "a"), ("dir", "auto")])
            .open("span", &[("dir", "ltr")])
            .text("Hello")
            .close()
            .text("123 שלום")
            .close()
            .finish();
        let a = doc.element_by_id("a").unwrap();
        assert_eq!(auto_direction(&doc, a), Direction::Rtl);
        assert_eq!(directionality(&doc, a), Direction::Rtl);
    }
}
