//! Sites: registrable domains by the Public Suffix List, for `SameSite`
//! cookies, cookie `Domain` checks and third-party cookie blocking.
//!
//! `public_suffixes.txt` is the whole list, private suffixes (`github.io`)
//! included, derived from <https://publicsuffix.org/list/> (version
//! 2026-12-21, MPL 2.0) by `examples/public_suffixes.rs`: one line per
//! top-level domain, sorted, holding its rules without the top-level domain,
//! sorted (`uk ac co *.sch …`; `!` marks an exception). It is searched in
//! place, so it costs address space but no heap.

use url::Host;

use crate::{Origin, Url};

const LIST: &str = include_str!("public_suffixes.txt");

/// The item of `list` (sorted, separated by `sep`) whose key, the part
/// before a space, is `key`.
fn lookup<'a>(list: &'a str, sep: char, key: &str) -> Option<&'a str> {
    let (mut low, mut high) = (0, list.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let start = list[low..middle].rfind(sep).map_or(low, |i| low + i + 1);
        let end = list[middle..high].find(sep).map_or(high, |i| middle + i);
        let item = &list[start..end];
        let name = item.split(' ').next().unwrap_or(item);
        match name.cmp(key) {
            std::cmp::Ordering::Equal => return Some(item),
            std::cmp::Ordering::Less => low = (end + 1).min(high),
            std::cmp::Ordering::Greater => high = start.saturating_sub(1).max(low),
        }
    }
    None
}

fn is_ip(host: &str) -> bool {
    host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok()
}

/// Byte offset of the public suffix of the domain name `host` (lowercase,
/// no trailing dot): the longest listed rule, else the last label.
fn suffix_start(host: &str) -> usize {
    let Some(dot) = host.rfind('.') else {
        return 0;
    };
    // (Git may have checked the list out with Windows line ends.)
    let Some(rules) = lookup(LIST, '\n', &host[dot + 1..])
        .and_then(|line| line.trim_end().split_once(' '))
        .map(|(_, rules)| rules)
    else {
        return dot + 1;
    };
    let rest = &host[..dot];
    let mut best = dot + 1;
    // Label starts, right to left: longer rules override shorter ones.
    let mut wildcard = lookup(rules, ' ', "*").is_some();
    let mut end = rest.len();
    loop {
        let start = rest[..end].rfind('.').map_or(0, |i| i + 1);
        let name = &rest[start..];
        if lookup(rules, ' ', &format!("!{name}")).is_some() {
            // An exception: the suffix is its parent.
            return end + 1;
        }
        if wildcard || lookup(rules, ' ', name).is_some() {
            best = start;
        }
        if start == 0 {
            return best;
        }
        wildcard = lookup(rules, ' ', &format!("*.{name}")).is_some();
        end = start - 1;
    }
}

/// The registrable domain of `host` (public suffix plus one label):
/// `www.bbc.co.uk` → `bbc.co.uk`. `None` for a public suffix, a single
/// label (`localhost`) and an IP address.
pub fn registrable_domain(host: &str) -> Option<&str> {
    let name = host.strip_suffix('.').unwrap_or(host);
    if is_ip(name) || name.starts_with('.') || name.ends_with('.') {
        return None;
    }
    let suffix = if name.bytes().any(|b| b.is_ascii_uppercase()) {
        suffix_start(&name.to_ascii_lowercase())
    } else {
        suffix_start(name)
    };
    let label_end = suffix.checked_sub(1)?;
    let start = name[..label_end].rfind('.').map_or(0, |i| i + 1);
    Some(&name[start..])
}

/// Whether `domain` is a public suffix (`com`, `co.uk`, `github.io`), which
/// no cookie may cover. Every single label counts as one.
pub fn is_public_suffix(domain: &str) -> bool {
    let name = domain.strip_suffix('.').unwrap_or(domain);
    !is_ip(name) && registrable_domain(name).is_none()
}

/// Whether two hosts belong to the same site: equal registrable domains,
/// or equal hosts when they have none.
pub fn same_site_hosts(a: &str, b: &str) -> bool {
    match (registrable_domain(a), registrable_domain(b)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// `ws`/`wss` count as the scheme their handshake uses.
fn network_scheme(scheme: &str) -> &str {
    match scheme {
        "ws" => "http",
        "wss" => "https",
        other => other,
    }
}

/// "Schemefully same site": equal schemes and sites. Opaque origins are
/// same site with nothing.
pub fn same_site(a: &Origin, b: &Origin) -> bool {
    let (Origin::Tuple(scheme_a, host_a, _), Origin::Tuple(scheme_b, host_b, _)) = (a, b) else {
        return false;
    };
    network_scheme(scheme_a) == network_scheme(scheme_b)
        && match (host_a, host_b) {
            (Host::Domain(a), Host::Domain(b)) => same_site_hosts(a, b),
            (a, b) => a == b,
        }
}

/// The schemeful site of `origin` as text without spaces, for partition
/// keys: equal for origins that are [`same_site`], and one of its own for
/// each opaque origin.
pub fn site_key(origin: &Origin) -> String {
    match origin {
        Origin::Tuple(scheme, Host::Domain(host), _) => {
            let site = registrable_domain(host).unwrap_or(host);
            format!("{}://{site}", network_scheme(scheme))
        }
        Origin::Tuple(scheme, host, _) => format!("{}://{host}", network_scheme(scheme)),
        Origin::Opaque(_) => format!("{origin:?}"),
    }
}

/// Whether a request to `url` made for the top-level document `top_level`
/// is third-party for third-party cookie blocking: the hosts' sites differ,
/// whatever the scheme. Without a top-level host (`about:`, `data:`,
/// `file:` documents) every network request is third-party; a request
/// without a host never is.
pub fn is_third_party(url: &Url, top_level: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    top_level
        .host_str()
        .is_none_or(|top| !same_site_hosts(host, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn list_is_sorted() {
        let lines: Vec<&str> = LIST.lines().collect();
        assert!(lines.len() > 1000);
        let key = |line: &str| line.split(' ').next().unwrap().to_owned();
        assert!(lines.windows(2).all(|w| key(w[0]) < key(w[1])));
        for line in lines {
            let rules: Vec<&str> = line.split(' ').skip(1).collect();
            assert!(rules.windows(2).all(|w| w[0] < w[1]), "{line}");
        }
    }

    /// The registrable-domain examples of the list's own test data
    /// (publicsuffix.org `test_psl.txt`), plus private suffixes.
    #[test]
    fn registrable_domains() {
        for (host, want) in [
            ("com", None),
            ("example.com", Some("example.com")),
            ("b.example.com", Some("example.com")),
            ("WwW.Example.COM", Some("Example.COM")),
            ("example.example", Some("example.example")),
            ("b.example.example", Some("example.example")),
            ("biz", None),
            ("a.b.domain.biz", Some("domain.biz")),
            ("uk.com", None),
            ("a.b.example.uk.com", Some("example.uk.com")),
            ("test.ac", Some("test.ac")),
            ("mm", None),
            ("c.mm", None),
            ("b.c.mm", Some("b.c.mm")),
            ("a.b.c.mm", Some("b.c.mm")),
            ("ac.jp", None),
            ("test.ac.jp", Some("test.ac.jp")),
            ("kyoto.jp", None),
            ("test.kyoto.jp", Some("test.kyoto.jp")),
            ("ide.kyoto.jp", None),
            ("b.ide.kyoto.jp", Some("b.ide.kyoto.jp")),
            ("c.kobe.jp", None),
            ("a.b.c.kobe.jp", Some("b.c.kobe.jp")),
            ("city.kobe.jp", Some("city.kobe.jp")),
            ("www.city.kobe.jp", Some("city.kobe.jp")),
            ("ck", None),
            ("test.ck", None),
            ("b.test.ck", Some("b.test.ck")),
            ("www.ck", Some("www.ck")),
            ("www.www.ck", Some("www.ck")),
            ("k12.ak.us", None),
            ("www.test.k12.ak.us", Some("test.k12.ak.us")),
            (
                "xn--85x722f.xn--55qx5d.cn",
                Some("xn--85x722f.xn--55qx5d.cn"),
            ),
            ("xn--55qx5d.cn", None),
            ("www.bbc.co.uk", Some("bbc.co.uk")),
            ("github.io", None),
            ("a.alice.github.io", Some("alice.github.io")),
            ("example.com.", Some("example.com")),
            ("localhost", None),
            ("127.0.0.1", None),
            ("[::1]", None),
        ] {
            assert_eq!(registrable_domain(host), want, "{host}");
        }
        assert!(is_public_suffix("github.io") && is_public_suffix("localhost"));
        assert!(!is_public_suffix("alice.github.io") && !is_public_suffix("127.0.0.1"));
    }

    #[test]
    fn sites() {
        let same = |a: &str, b: &str| same_site(&url(a).origin(), &url(b).origin());
        assert!(same(
            "https://www.example.com:1/",
            "https://img.example.com/"
        ));
        assert!(!same("http://example.com/", "https://example.com/"));
        assert!(same("https://example.com/", "wss://example.com/"));
        assert!(!same("https://alice.github.io/", "https://bob.github.io/"));
        assert!(same("http://127.0.0.1:1/", "http://127.0.0.1:2/"));
        assert!(!same("http://127.0.0.1/", "http://localhost/"));
        assert!(!same("data:,x", "https://example.com/"));

        let top = url("https://www.example.com/page");
        assert!(!is_third_party(&url("http://EXAMPLE.com:8080/"), &top));
        assert!(is_third_party(&url("https://example.org/"), &top));
        assert!(is_third_party(
            &url("https://example.com/"),
            &url("about:blank")
        ));
        assert!(!is_third_party(&url("data:,x"), &top));
    }
}
