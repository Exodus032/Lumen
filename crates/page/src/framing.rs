//! Whether a response may be shown in a frame: `X-Frame-Options` (HTML
//! §7.6) and the `frame-ancestors` directive of `Content-Security-Policy`
//! (CSP3 §6.4.2), the only directive Lumen enforces.

use lumen_common::{Origin, Url};

/// Check the response `headers` of `url` for a frame inside documents of
/// the origins `ancestors`; the error says what refused it.
pub(crate) fn check(
    headers: &[(String, String)],
    url: &Url,
    ancestors: &[Origin],
) -> Result<(), String> {
    if ancestors.is_empty() {
        return Ok(());
    }
    let values = |name: &'static str| {
        headers
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .flat_map(|(_, v)| v.split(','))
            .map(str::trim)
    };
    let own = url.origin();
    let mut by_policy = false;
    for policy in values("content-security-policy") {
        let Some(sources) = policy.split(';').find_map(|directive| {
            let mut words = directive.split_ascii_whitespace();
            words
                .next()?
                .eq_ignore_ascii_case("frame-ancestors")
                .then_some(words)
        }) else {
            continue;
        };
        by_policy = true;
        if !ancestors
            .iter()
            .all(|ancestor| sources.clone().any(|s| source_matches(s, ancestor, &own)))
        {
            return Err(format!(
                "Refused to frame '{url}' because an ancestor violates the following Content Security Policy directive: \"frame-ancestors {}\".",
                sources.collect::<Vec<_>>().join(" ")
            ));
        }
    }
    // `frame-ancestors` obsoletes the header.
    if by_policy {
        return Ok(());
    }
    let mut options: Vec<String> = values("x-frame-options")
        .map(str::to_ascii_lowercase)
        .collect();
    options.sort_unstable();
    options.dedup();
    let known = |o: &String| matches!(o.as_str(), "deny" | "allowall" | "sameorigin");
    let allowed = match options.as_slice() {
        [one] => match one.as_str() {
            "deny" => false,
            "sameorigin" => ancestors.iter().all(|a| *a == own),
            _ => true,
        },
        // Conflicting values: the strictest reading.
        several => !several.iter().any(known),
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "Refused to display '{url}' in a frame because it set 'X-Frame-Options' to '{}'.",
            options.join(", ")
        ))
    }
}

/// Whether the CSP source expression `source` of a document with origin
/// `own` matches the origin `ancestor`.
fn source_matches(source: &str, ancestor: &Origin, own: &Origin) -> bool {
    let Origin::Tuple(scheme, host, port) = ancestor else {
        return false;
    };
    let host = host.to_string();
    let default_port = |p: u16| p == if scheme == "https" { 443 } else { 80 };
    // An `http` expression also covers the upgraded scheme.
    let scheme_matches = |wanted: &str| scheme == wanted || (wanted == "http" && scheme == "https");
    if source == "*" {
        return true;
    }
    if source.eq_ignore_ascii_case("'self'") {
        return ancestor == own
            || matches!(own, Origin::Tuple(own_scheme, own_host, own_port)
                if scheme_matches(own_scheme)
                    && own_host.to_string() == host
                    && *own_port == 80
                    && default_port(*port));
    }
    let source = source.to_ascii_lowercase();
    if let Some(wanted) = source.strip_suffix(':') {
        return scheme_matches(wanted);
    }
    let (wanted_scheme, rest) = match source.split_once("://") {
        Some((wanted, rest)) => (Some(wanted), rest),
        None => (None, source.as_str()),
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    // IPv6 hosts are not in the grammar.
    let (wanted_host, wanted_port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let scheme_ok = match (wanted_scheme, own) {
        (Some(wanted), _) => scheme_matches(wanted),
        (None, Origin::Tuple(own_scheme, ..)) => scheme_matches(own_scheme),
        (None, Origin::Opaque(_)) => false,
    };
    let host_ok = wanted_host == "*"
        || match wanted_host.strip_prefix("*.") {
            Some(parent) => host
                .strip_suffix(parent)
                .is_some_and(|below| below.ends_with('.')),
            None => host == wanted_host,
        };
    let port_ok = match wanted_port {
        None => default_port(*port),
        Some("*") => true,
        Some(wanted) => wanted
            .parse::<u16>()
            .is_ok_and(|p| p == *port || (p == 80 && scheme == "https" && *port == 443)),
    };
    scheme_ok && host_ok && port_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(s: &str) -> Origin {
        Url::parse(s).unwrap().origin()
    }

    fn allowed(headers: &[(&str, &str)], ancestors: &[&str]) -> bool {
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let ancestors: Vec<Origin> = ancestors.iter().map(|a| origin(a)).collect();
        check(
            &headers,
            &Url::parse("https://site.test/x").unwrap(),
            &ancestors,
        )
        .is_ok()
    }

    #[test]
    fn frame_options() {
        let own = "https://site.test/";
        let other = "https://other.test/";
        let xfo = |value, ancestors: &[&str]| allowed(&[("X-Frame-Options", value)], ancestors);
        assert!(!xfo("DENY", &[own]));
        assert!(xfo("DENY", &[]), "top-level documents have no ancestors");
        assert!(xfo("SameOrigin", &[own, own]));
        assert!(!xfo("SAMEORIGIN", &[other]));
        assert!(!xfo("SAMEORIGIN", &[own, other]), "every ancestor counts");
        assert!(!xfo("SAMEORIGIN", &["data:,sandboxed"]));
        assert!(xfo("ALLOW-FROM https://other.test", &[other]));
        assert!(xfo("nonsense", &[other]));
        assert!(!xfo("SAMEORIGIN, DENY", &[own]));
        assert!(xfo("SAMEORIGIN, sameorigin", &[own]));
        assert!(allowed(&[], &[other]));
    }

    #[test]
    fn frame_ancestors() {
        let csp = |sources: &str, ancestors: &[&str]| {
            let policy = format!("default-src 'self'; frame-ancestors {sources}");
            // The directive wins over the older header.
            allowed(
                &[
                    ("Content-Security-Policy", &policy),
                    ("X-Frame-Options", "DENY"),
                ],
                ancestors,
            )
        };
        let own = "https://site.test/";
        let other = "https://a.other.test/";
        assert!(!csp("'none'", &[own]) && !csp("", &[own]));
        assert!(csp("'self'", &[own]) && !csp("'self'", &[other]));
        assert!(csp("'self' https://a.other.test/path", &[own, other]));
        assert!(csp("*.other.test", &[other]) && !csp("*.other.test", &["https://other.test/"]));
        assert!(!csp("other.test", &[other]));
        assert!(!csp("https://a.other.test", &["http://a.other.test/"]));
        assert!(csp("http://a.other.test", &[other]));
        assert!(!csp("a.other.test", &["https://a.other.test:8443/"]));
        assert!(csp("a.other.test:*", &["https://a.other.test:8443/"]));
        assert!(csp("https:", &[other]) && csp("*", &[other]) && !csp("*", &["data:,x"]));
        // Every policy must agree; report-only ones decide nothing.
        assert!(!allowed(
            &[
                ("Content-Security-Policy", "frame-ancestors *"),
                ("content-security-policy", "frame-ancestors 'none'"),
            ],
            &[other]
        ));
        assert!(allowed(
            &[(
                "Content-Security-Policy-Report-Only",
                "frame-ancestors 'none'"
            )],
            &[other]
        ));
    }
}
