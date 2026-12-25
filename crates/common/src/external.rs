//! Addresses of other programs (`mailto:`, `tel:`, `zoommtg:` …): which they
//! are, who may ask to open one, and the only form in which one leaves the
//! browser.

use url::Url;

use crate::security::Sandbox;

/// Longest address handed to another program (as in Chromium).
const MAX_LENGTH: usize = 2048;

/// Schemes the browser itself answers for. A navigation to any other never
/// becomes a document.
const OWN: [&str; 11] = [
    "about",
    "blob",
    "data",
    "file",
    "filesystem",
    "http",
    "https",
    "javascript",
    "view-source",
    "ws",
    "wss",
];

/// Schemes that run or read things on the computer, or lead back into a
/// browser: never opened. (Chromium's `external_protocol_handler` and the
/// handlers of Windows that were used to attack it.) Sorted.
const DENIED: [&str; 24] = [
    "afp",
    "data",
    "disk",
    "disks",
    "file",
    "hcp",
    "ie.http",
    "javascript",
    "lumen",
    "mk",
    "ms-appinstaller",
    "ms-cxh",
    "ms-cxh-full",
    "ms-help",
    "ms-msdt",
    "ms-officecmd",
    "nntp",
    "res",
    "search",
    "search-ms",
    "shell",
    "vbscript",
    "view-source",
    "vnd.ms.radio",
];

/// Whether a navigation to `url` is a matter for another program.
pub fn is_external(url: &Url) -> bool {
    !OWN.contains(&url.scheme())
}

/// `url` as it is given to another program: serialised, with everything
/// percent-encoded that means something to a shell or a command line. `None`:
/// it never is.
pub fn launchable(url: &Url) -> Option<String> {
    let scheme = url.scheme();
    // (A single letter is a drive.)
    if !is_external(url) || scheme.len() < 2 || DENIED.binary_search(&scheme).is_ok() {
        return None;
    }
    let mut out = String::with_capacity(url.as_str().len());
    for b in url.as_str().bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&()*+,;=%".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        if out.len() > MAX_LENGTH {
            return None;
        }
    }
    Some(out)
}

/// Why a document may not open `url`, in the words of Chromium's console.
/// `gesture`: the user has just acted on it; `sandbox`: its restrictions.
pub fn refusal(url: &Url, gesture: bool, sandbox: Sandbox) -> Option<String> {
    let refused = |why: &str| Some(format!("Not allowed to launch '{}:'{why}", url.scheme()));
    if sandbox.contains(Sandbox::PROGRAMS)
        && (!gesture || sandbox.contains(Sandbox::TOP_NAVIGATION_BY_USER))
    {
        return Some(SANDBOXED.to_owned());
    }
    if !gesture {
        return refused(" because a user gesture is required.");
    }
    if launchable(url).is_none() {
        return refused(".");
    }
    None
}

/// Nothing on this computer opens `scheme`.
pub fn unregistered(scheme: &str) -> String {
    format!("Failed to launch '{scheme}:' because the scheme does not have a registered handler.")
}

const SANDBOXED: &str = "Navigation to external protocol blocked by sandbox, because it doesn't contain any of: 'allow-top-navigation-to-custom-protocols', 'allow-top-navigation-by-user-activation', 'allow-top-navigation', or 'allow-popups'. See https://chromestatus.com/feature/5680742077038592 and https://chromeenterprise.google/policies/#SandboxExternalProtocolBlocked";

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn only_a_harmless_text_leaves_the_browser() {
        assert!(DENIED.is_sorted());
        for (url, expected) in [
            (
                "mailto:a@b.c?subject=x%20y&body=z",
                "mailto:a@b.c?subject=x%20y&body=z",
            ),
            ("tel:+49 (0) 30", "tel:+49%20(0)%2030"),
            (
                "x-a:\" --run 'c' \\\\s\\p",
                "x-a:%22%20--run%20%27c%27%20%5C%5Cs%5Cp",
            ),
            (
                "x-a:a\u{7f}\u{1}b|<c>^`{}",
                "x-a:a%7F%01b%7C%3Cc%3E%5E%60%7B%7D",
            ),
            ("steam://run/5", "steam://run/5"),
            ("MailTo:\u{e9}", "mailto:%C3%A9"),
        ] {
            assert_eq!(launchable(&u(url)).as_deref(), Some(expected), "{url}");
        }
        for url in [
            "c:/windows/system32/calc.exe",
            "file:///c:/a.exe",
            "https://a.test/",
            "search-ms:query=x",
            "MS-MSDT:/id",
            "shell:startup",
            "ie.http:x",
            "lumen:x",
            "view-source:x",
        ] {
            assert_eq!(launchable(&u(url)), None, "{url}");
        }
        assert!(launchable(&u(&format!("tel:{}", "1".repeat(2044)))).is_some());
        assert!(launchable(&u(&format!("tel:{}", "1".repeat(2045)))).is_none());
        assert!(launchable(&u(&format!("tel:{}", " .".repeat(700)))).is_none());
    }

    #[test]
    fn a_sandbox_lets_out_only_with_a_token() {
        let blocked = |attr: &str, gesture| {
            refusal(&u("tel:1"), gesture, Sandbox::parse(attr)).map(|why| why == SANDBOXED)
        };
        assert_eq!(blocked("allow-scripts allow-forms", true), Some(true));
        for token in [
            "allow-popups",
            "allow-top-navigation",
            "allow-top-navigation-to-custom-protocols",
            "allow-top-navigation-by-user-activation",
        ] {
            assert_eq!(blocked(token, true), None, "{token}");
        }
        assert_eq!(
            blocked("allow-top-navigation-by-user-activation", false),
            Some(true)
        );
        assert_eq!(blocked("allow-popups", false), Some(false));
        assert!(refusal(&u("tel:1"), true, Sandbox::NONE).is_none());
    }
}
