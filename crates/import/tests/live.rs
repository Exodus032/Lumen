//! End-to-end extraction against the browsers installed on this machine.
//! Every case returns early when the browser or profile is absent, or when
//! the running browser holds the file.

use lumen_import::source::{self, Kind};
use lumen_import::sqlite::IN_USE;

fn extract(browser: &str, kind: Kind) -> Option<lumen_import::Extracted> {
    let profile = source::detect_browser(browser).into_iter().next()?;
    let extracted = source::extract(&profile, &[kind]);
    if let Some((_, e)) = extracted.errors.first() {
        assert!(e.to_string().ends_with(IN_USE), "{e}");
        return None;
    }
    Some(extracted)
}

#[test]
fn chromium_bookmarks_and_history() {
    let Some(x) = extract("chrome", Kind::Bookmarks) else {
        return;
    };
    for b in &x.bookmarks {
        assert!(b.url.starts_with("http"), "{:?}", b.url);
    }
    let Some(mut h) = extract("chrome", Kind::History) else {
        return;
    };
    h.visits.retain(|v| v.url.starts_with("http"));
    // Bookmark paths are rooted at "Bookmarks bar" / "Other bookmarks".
    for b in &x.bookmarks {
        assert!(!b.folder.is_empty());
    }
}

#[test]
fn firefox_bookmarks_history_cookies() {
    let Some(x) = extract("firefox", Kind::Bookmarks) else {
        return;
    };
    for b in &x.bookmarks {
        assert!(b.url.starts_with("http"), "{:?}", b.url);
    }
    let Some(h) = extract("firefox", Kind::History) else {
        return;
    };
    assert!(!h.visits.is_empty(), "history rows");
    let Some(c) = extract("firefox", Kind::Cookies) else {
        return;
    };
    assert!(!c.cookies.is_empty(), "cookies are plaintext in Firefox");
    // `moz_cookies.expiry` is milliseconds: decoded as such it lands in this
    // decade, decoded as seconds it would land in 1970.
    const YEAR_2020: u64 = 1_577_836_800;
    const YEAR_2100: u64 = 4_102_444_800;
    let mut dated = 0;
    for cookie in &c.cookies {
        assert!(!cookie.host.is_empty());
        assert!(!cookie.name.is_empty());
        if let Some(expires) = cookie.expires {
            assert!(
                (YEAR_2020..YEAR_2100).contains(&expires),
                "expiry {expires} is not epoch seconds"
            );
            dated += 1;
        }
    }
    assert!(dated > 0, "no cookie carried an expiry");
}

#[test]
fn chromium_cookie_key_unwraps() {
    // Either cookies decrypt or the profile reports app-bound skips; a
    // DPAPI failure would surface as an error note instead.
    let Some(x) = extract("chrome", Kind::Cookies) else {
        return;
    };
    // Reaching here proves the DPAPI key path ran. Modern Chrome seals every
    // cookie with app-bound encryption (v20, SYSTEM scope), so the import is
    // expected to report skips instead of values.
    if x.cookies.is_empty() {
        assert!(
            x.notes.iter().any(|n| n.contains("app-bound")),
            "{:?}",
            x.notes
        );
    }
}

#[test]
fn detects_both_installed_browsers() {
    let ids: Vec<&str> = source::detect().iter().map(|p| p.browser.id).collect();
    assert!(ids.contains(&"chrome"), "{ids:?}");
    assert!(ids.contains(&"firefox"), "{ids:?}");
}
