//! Declarative refresh: `<meta http-equiv="refresh" content="5; url=…">` and
//! the HTTP `Refresh` header (HTML §4.2.5.3 "shared declarative refresh
//! steps"). Of several the one due first counts, of those the last (Chrome); it
//! comes due
//! `delay` after the document has completely loaded (or after the
//! declaration, when it appears later) and becomes a replacing navigation
//! (`OpenUrl { disposition: CurrentTabReplace }`). The pending refresh lives
//! in the document state, so a new document (any navigation), `Stop` and a
//! script navigation cancel it.

use std::time::{Duration, Instant};

use lumen_common::Url;

/// Shortest delay of a refresh that reloads the document itself: a
/// `content="0"` page would otherwise reload in a tight loop.
pub(crate) const MIN_RELOAD_DELAY: Duration = Duration::from_secs(1);

/// Longest delay honoured (larger values are clamped; a refresh that far out
/// is as good as none, and `Instant` arithmetic must not overflow).
const MAX_DELAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A declared refresh of the current document.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refresh {
    pub url: Url,
    pub delay: Duration,
    /// When it comes due; `None` until the document has completely loaded.
    pub at: Option<Instant>,
}

impl Refresh {
    /// Start the timer (once): due `delay` from `now`.
    pub fn arm(&mut self, now: Instant) {
        if self.at.is_none() {
            self.at = Some(now + self.delay);
        }
    }
}

/// Parse a refresh declaration against the document URL `doc_url` (the
/// target when no URL is given) and base URL `base`. `None` = invalid (no
/// refresh at all).
pub(crate) fn parse(content: &str, doc_url: &Url, base: &Url) -> Option<Refresh> {
    let is_space = |c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ');
    let s = content.trim_start_matches(is_space);
    let digits = s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 && !s.starts_with('.') {
        return None;
    }
    // `.5` has no integer part (0); a number too large for u64 is still a
    // (very long) delay.
    let seconds = match digits {
        0 => 0,
        _ => s[..digits].parse::<u64>().unwrap_or(u64::MAX),
    };
    let s = s[digits..].trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    let mut url = doc_url.clone();
    if !s.is_empty() {
        if !s.starts_with([';', ',']) && !s.starts_with(is_space) {
            return None;
        }
        let s = s.trim_start_matches(is_space);
        let s = s.strip_prefix([';', ',']).unwrap_or(s);
        let s = s.trim_start_matches(is_space);
        if !s.is_empty() {
            let target = url_value(s, is_space);
            url = base.join(target).ok()?;
        }
    }
    if url.scheme() == "javascript" {
        return None;
    }
    let delay = Duration::from_secs(seconds).min(MAX_DELAY);
    let reload = url.as_str() == doc_url.as_str();
    Some(Refresh {
        delay: if reload {
            delay.max(MIN_RELOAD_DELAY)
        } else {
            delay
        },
        url,
        at: None,
    })
}

/// The URL part after the delay: an optional `url =` prefix (any case), then
/// an optionally quoted value (cut at its closing quote).
fn url_value(s: &str, is_space: impl Fn(char) -> bool + Copy) -> &str {
    let lower = s.as_bytes();
    let has_prefix = lower.len() >= 3 && lower[..3].eq_ignore_ascii_case(b"url");
    let rest = if has_prefix {
        let after = s[3..].trim_start_matches(is_space);
        match after.strip_prefix('=') {
            Some(value) => value.trim_start_matches(is_space),
            // "Otherwise, jump to the step labeled parse": the whole string.
            None => return s,
        }
    } else {
        s
    };
    match rest.chars().next() {
        Some(quote @ ('\'' | '"')) => {
            let value = &rest[1..];
            value.find(quote).map_or(value, |end| &value[..end])
        }
        _ => rest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn refresh(content: &str) -> Option<(u64, String)> {
        let doc = url("https://a.com/dir/page?x=1");
        parse(content, &doc, &doc).map(|r| (r.delay.as_secs(), r.url.to_string()))
    }

    #[test]
    fn delay_and_url_forms() {
        let target = Some((5, "https://a.com/?bm-verify=AAQ".to_owned()));
        // Amazon's Akamai interstitial.
        assert_eq!(refresh("5; URL='/?bm-verify=AAQ'"), target);
        assert_eq!(refresh(" 5 ,url = \"/?bm-verify=AAQ\" trailing"), target);
        assert_eq!(refresh("5;/?bm-verify=AAQ"), target);
        assert_eq!(refresh("5.9 /?bm-verify=AAQ"), target);
        assert_eq!(
            refresh("0;url=https://example.com/"),
            Some((0, "https://example.com/".to_owned()))
        );
        // `url` without `=` is the start of a relative URL.
        assert_eq!(
            refresh("1; urlish"),
            Some((1, "https://a.com/dir/urlish".to_owned()))
        );
        assert_eq!(
            refresh(".5; next"),
            Some((0, "https://a.com/dir/next".to_owned()))
        );
    }

    #[test]
    fn reload_has_a_minimum_delay() {
        let own = "https://a.com/dir/page?x=1".to_owned();
        assert_eq!(refresh("30"), Some((30, own.clone())));
        assert_eq!(refresh("0"), Some((1, own.clone())));
        assert_eq!(refresh("0; url=page?x=1"), Some((1, own)));
    }

    #[test]
    fn invalid_declarations() {
        assert_eq!(refresh(""), None);
        assert_eq!(refresh("soon"), None);
        assert_eq!(refresh("5x; url=/a"), None);
        assert_eq!(refresh("; url=/a"), None);
    }

    #[test]
    fn timer_starts_once() {
        let doc = url("https://a.com/");
        let mut r = parse("2; url=/b", &doc, &doc).unwrap();
        let t0 = Instant::now();
        r.arm(t0);
        r.arm(t0 + Duration::from_secs(10));
        assert_eq!(r.at, Some(t0 + Duration::from_secs(2)));
    }
}
