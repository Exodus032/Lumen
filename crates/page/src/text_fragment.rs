//! Text fragments (`#:~:text=[prefix-,]start[,end][,-suffix]`): the part of
//! a URL's fragment after `:~:` never becomes the document's; the text it
//! names is `:target`, shown as `::target-text` and scrolled into view.

use lumen_common::Url;
use lumen_common::dom::NodeId;
use lumen_common::net::percent_decode;

use crate::find::Haystack;
use crate::selection::Boundary;
use crate::state::DocState;

/// One `text=` directive, its texts as [`fold`] leaves them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TextDirective {
    prefix: Option<String>,
    start: String,
    end: Option<String>,
    suffix: Option<String>,
}

impl TextDirective {
    fn parse(text: &str) -> Option<TextDirective> {
        let mut parts: Vec<&str> = text.split(',').collect();
        let prefix = parts.first()?.strip_suffix('-');
        if prefix.is_some() {
            parts.remove(0);
        }
        let suffix = parts.last()?.strip_prefix('-');
        if suffix.is_some() {
            parts.pop();
        }
        let word = |t: &str| {
            let text = String::from_utf8_lossy(&percent_decode(t.as_bytes())).into_owned();
            crate::find::normalize_query(&text).map(|t| t.chars().flat_map(fold).collect())
        };
        let (start, end) = match parts[..] {
            [start] => (start, None),
            [start, end] => (start, Some(end)),
            _ => return None,
        };
        Some(TextDirective {
            prefix: prefix.and_then(word),
            start: word(start)?,
            end: match end {
                Some(end) => Some(word(end)?),
                None => None,
            },
            suffix: suffix.and_then(word),
        })
    }

    /// Where `hay` has it: from byte, to byte.
    fn find(&self, hay: &str) -> Option<(usize, usize)> {
        let mut from = 0;
        loop {
            let (next, start) = match &self.prefix {
                Some(prefix) => {
                    let at = words(hay, prefix, from)?;
                    let start = skip_space(hay, at + prefix.len());
                    (at, starts(hay, &self.start, start).then_some(start))
                }
                None => {
                    let at = words(hay, &self.start, from)?;
                    (at, Some(at))
                }
            };
            if let Some(start) = start {
                let mut to = start + self.start.len();
                loop {
                    if let Some(end) = &self.end {
                        to = words(hay, end, to)? + end.len();
                    }
                    let follows = self
                        .suffix
                        .as_ref()
                        .is_none_or(|s| starts(hay, s, skip_space(hay, to)));
                    if follows {
                        return Some((start, to));
                    }
                    if self.end.is_none() {
                        break;
                    }
                }
            }
            from = next + hay[next..].chars().next().map_or(1, char::len_utf8);
        }
    }
}

/// `c` in lower case without its accents (as text is compared).
pub(crate) fn fold(c: char) -> impl Iterator<Item = char> {
    let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
    nfd.normalize_iter(c.to_lowercase())
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
}

/// No word goes on across byte `at` of `hay`.
fn boundary(hay: &str, at: usize) -> bool {
    let inside = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !(inside(hay[..at].chars().next_back()) && inside(hay[at..].chars().next()))
}

/// `text` is at `at`, as whole words.
fn starts(hay: &str, text: &str, at: usize) -> bool {
    hay[at..].starts_with(text) && boundary(hay, at) && boundary(hay, at + text.len())
}

/// The first place at or after `from` that has `text` as whole words.
fn words(hay: &str, text: &str, from: usize) -> Option<usize> {
    let found = hay[from..].match_indices(text);
    found.map(|(i, _)| from + i).find(|&i| starts(hay, text, i))
}

/// Past the white space and the ends of blocks from `at`.
fn skip_space(hay: &str, at: usize) -> usize {
    let rest = &hay[at..];
    at + rest.len() - rest.trim_start_matches([' ', '\0']).len()
}

/// Cut the directives off `url`'s fragment.
pub(crate) fn take(url: &mut Url) -> Vec<TextDirective> {
    let Some((keep, directives)) = url.fragment().and_then(|f| f.split_once(":~:")) else {
        return Vec::new();
    };
    let found = directives
        .split('&')
        .filter_map(|d| TextDirective::parse(d.strip_prefix("text=")?))
        .collect();
    let keep = keep.to_owned();
    url.set_fragment((!keep.is_empty()).then_some(&keep));
    found
}

impl DocState {
    /// Look for the texts the URL named; whether there are any (layout must
    /// be up to date).
    pub(crate) fn find_target_texts(&mut self) -> bool {
        if self.text_directives.is_empty() {
            return false;
        }
        let hay = Haystack::new(self, fold, false);
        let found: Vec<(Boundary, Boundary)> = self
            .text_directives
            .iter()
            .filter_map(|d| d.find(&hay.text))
            .filter_map(|(from, to)| hay.range(&self.doc, from, to))
            .collect();
        if found != self.target_texts {
            self.target_texts = found;
            self.highlights_changed();
            let around = self.target_texts.first().and_then(|(a, b)| {
                let above: Vec<NodeId> = self.doc.ancestors(b.node).collect();
                self.doc
                    .ancestors(a.node)
                    .find(|n| self.doc.element(*n).is_some() && above.contains(n))
            });
            if around.is_some() {
                self.doc.set_target(around);
            }
        }
        !self.target_texts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAY: &str = "the quick brown fox jumps\0the quick brown fox sleeps. cafe\0words end";

    fn found(directive: &str) -> Option<&'static str> {
        let mut url = Url::parse(&format!("https://a.test/#el:~:text={directive}")).unwrap();
        let list = take(&mut url);
        assert_eq!(url.as_str(), "https://a.test/#el");
        let (from, to) = list.first()?.find(HAY)?;
        Some(&HAY[from..to])
    }

    #[test]
    fn directives_name_whole_words_in_their_context() {
        assert_eq!(found("Quick%20Brown"), Some("quick brown"));
        assert_eq!(found("wor"), None);
        assert_eq!(found("caf%C3%A9"), Some("cafe"));
        assert_eq!(found("brown,sleeps").map(str::len), Some(42));
        let (from, _) = {
            let mut url = Url::parse("https://a.test/#:~:text=quick-,brown%20fox,-sleeps").unwrap();
            let list = take(&mut url);
            assert_eq!(url.as_str(), "https://a.test/");
            list[0].find(HAY).unwrap()
        };
        assert!(from > HAY.find('\0').unwrap());
        // A context may be in the block before.
        assert_eq!(found("jumps-,the"), Some("the"));
        assert_eq!(found("fox,-lazy"), None);
    }
}
