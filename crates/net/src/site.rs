//! "Same site" for third-party cookie blocking (PLAN.md §10.8 P4-NetText).
//!
//! A site is approximated by the registrable domain of the host **without**
//! the Public Suffix List (no PSL data ships with Lumen):
//!
//! * IP addresses and single-label hosts (`localhost`) are their own site;
//! * otherwise the last two labels (`news.example.com` → `example.com`),
//!   or the last three when the last two form one of the common multi-part
//!   public suffixes in [`MULTI_PART_SUFFIXES`] (`www.bbc.co.uk` →
//!   `bbc.co.uk`).
//!
//! The approximation errs in both directions for suffixes missing from the
//! list: unlisted ICANN suffixes (`a.gv.at` and `b.gv.at`) count as the same
//! site, so cookies between them are not blocked; private suffixes
//! (`github.io`, `blogspot.com`, …) are not listed, so `alice.github.io` and
//! `bob.github.io` are one site too. Ports and schemes are ignored, as in
//! the "schemeless" same-site definition.

use std::net::Ipv4Addr;

use lumen_common::Url;

/// Two-label public suffixes under which every registrable domain has three
/// labels. Sorted (binary search); not the PSL, just the suffixes most
/// common on the web.
const MULTI_PART_SUFFIXES: &[&str] = &[
    "ac.id", "ac.il", "ac.in", "ac.jp", "ac.kr", "ac.nz", "ac.th", "ac.uk", "ac.za", "co.id",
    "co.il", "co.in", "co.jp", "co.ke", "co.kr", "co.nz", "co.th", "co.tz", "co.ug", "co.uk",
    "co.za", "com.ar", "com.au", "com.bd", "com.br", "com.cn", "com.co", "com.eg", "com.hk",
    "com.mx", "com.my", "com.ng", "com.pe", "com.ph", "com.pk", "com.sa", "com.sg", "com.tr",
    "com.tw", "com.ua", "com.vn", "edu.au", "edu.cn", "edu.hk", "edu.tw", "gov.au", "gov.br",
    "gov.cn", "gov.in", "gov.uk", "ltd.uk", "me.uk", "ne.jp", "net.au", "net.br", "net.cn",
    "or.jp", "or.kr", "org.au", "org.br", "org.cn", "org.in", "org.nz", "org.uk", "org.za",
    "plc.uk",
];

/// The site (approximate registrable domain) of a domain name, see the
/// module docs.
fn site_of(host: &str) -> &str {
    let host = host.strip_suffix('.').unwrap_or(host);
    let mut dots = host.rmatch_indices('.').map(|(i, _)| i);
    let (Some(_), Some(second)) = (dots.next(), dots.next()) else {
        // One or two labels: the whole host.
        return host;
    };
    let two = &host[second + 1..];
    if MULTI_PART_SUFFIXES.binary_search(&two).is_err() {
        return two;
    }
    match dots.next() {
        Some(third) => &host[third + 1..],
        None => host,
    }
}

/// Whether a request to `url` made for the top-level document `top_level`
/// is third-party: the hosts' sites differ (IP addresses compare whole).
/// Without a top-level host (`about:`, `data:`, `file:` documents) every
/// network request is third-party; a request without a host is never.
pub(crate) fn is_third_party(url: &Url, top_level: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(top) = top_level.host_str() else {
        return true;
    };
    // The URL parser serializes IPv4 hosts as dotted quads and IPv6 ones in
    // brackets, so both are recognized here and never shortened.
    let is_ip = |h: &str| h.starts_with('[') || h.parse::<Ipv4Addr>().is_ok();
    if is_ip(host) || is_ip(top) {
        return !host.eq_ignore_ascii_case(top);
    }
    !site_of(host).eq_ignore_ascii_case(site_of(top))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn suffix_list_is_sorted_and_two_labels() {
        assert!(MULTI_PART_SUFFIXES.windows(2).all(|w| w[0] < w[1]));
        assert!(
            MULTI_PART_SUFFIXES
                .iter()
                .all(|s| s.matches('.').count() == 1)
        );
    }

    #[test]
    fn sites() {
        assert_eq!(site_of("example.com"), "example.com");
        assert_eq!(site_of("www.example.com"), "example.com");
        assert_eq!(site_of("a.b.c.example.com."), "example.com");
        assert_eq!(site_of("localhost"), "localhost");
        assert_eq!(site_of("www.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("bbc.co.uk"), "bbc.co.uk");
        assert_eq!(site_of("co.uk"), "co.uk");
        assert_eq!(site_of("shop.example.com.au"), "example.com.au");
        // Unlisted multi-part suffix: approximated by the last two labels.
        assert_eq!(site_of("a.gv.at"), "gv.at");
    }

    #[test]
    fn third_party() {
        let top = url("https://www.example.com/page");
        assert!(!is_third_party(&url("https://img.example.com/a.png"), &top));
        assert!(!is_third_party(&url("http://EXAMPLE.com:8080/"), &top));
        assert!(is_third_party(&url("https://tracker.net/p"), &top));
        assert!(is_third_party(&url("https://example.org/"), &top));

        let uk = url("https://www.bbc.co.uk/");
        assert!(!is_third_party(&url("https://static.bbc.co.uk/x"), &uk));
        assert!(is_third_party(&url("https://evil.co.uk/x"), &uk));

        let ip = url("http://127.0.0.1:8000/");
        assert!(!is_third_party(&url("http://127.0.0.1:9000/x"), &ip));
        assert!(is_third_party(&url("http://127.0.0.2/x"), &ip));
        assert!(is_third_party(&url("http://localhost/x"), &ip));

        assert!(is_third_party(
            &url("https://example.com/"),
            &url("about:blank")
        ));
        assert!(!is_third_party(&url("data:,x"), &top));
    }
}
