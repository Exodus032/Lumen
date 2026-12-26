//! Which proxy the connections go through: the one set up in Windows, one the
//! user names in the settings, or none. (`ALL_PROXY` and the like come before
//! all of them.)

use crate::settings::{ProxyChoice, Settings};

/// `server` as an address: `host:port` is an HTTP proxy.
pub fn address(server: &str) -> Option<String> {
    let server = server.trim();
    if server.is_empty() || server.contains(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = server.split_once("://").unwrap_or(("http", server));
    let known = matches!(
        scheme,
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks"
    );
    let scheme = if scheme == "socks" { "socks5" } else { scheme };
    let rest = rest.trim_end_matches('/');
    (known && !rest.is_empty()).then(|| format!("{scheme}://{rest}"))
}

/// The server of a Windows proxy list: one for everything, or
/// `http=a:80;https=b:81;socks=c:1080`, of which the one for secure sites
/// serves all.
fn of_windows(list: &str) -> Option<String> {
    let entries = || list.split([';', ' ']).filter(|e| !e.is_empty());
    let named = |name: &str| {
        entries().find_map(|e| {
            let (kind, server) = e.split_once('=')?;
            (kind.trim().eq_ignore_ascii_case(name)).then_some(server)
        })
    };
    if let Some(server) = named("https").or_else(|| named("http")) {
        return address(server);
    }
    if let Some(server) = named("socks") {
        return address(&format!("socks5://{server}"));
    }
    entries().find(|e| !e.contains('=')).and_then(address)
}

/// Have the network use what `settings` say. (Before it is started.)
pub fn apply(settings: &Settings) {
    let (server, bypass) = match settings.proxy {
        ProxyChoice::None => return,
        ProxyChoice::Manual => (address(&settings.proxy_server), String::new()),
        ProxyChoice::System => match crate::sys::system_proxy() {
            Some((list, bypass)) => (of_windows(&list), bypass),
            None => return,
        },
    };
    let Some(server) = server else { return };
    let mut direct: Vec<&str> = vec!["localhost", "127.0.0.1", "[::1]"];
    direct.extend(
        bypass
            .split([';', ',', ' '])
            .map(str::trim)
            .filter(|b| !b.is_empty() && !b.starts_with('<')),
    );
    if let Err(e) = lumen_net::use_proxy(&server, &direct) {
        eprintln!("lumen: proxy {server}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_read_as_windows_writes_them() {
        let of = |s: &str| of_windows(s);
        assert_eq!(of("p.corp:8080").as_deref(), Some("http://p.corp:8080"));
        assert_eq!(
            of("http=a:80;https=b:81;socks=c:1080").as_deref(),
            Some("http://b:81")
        );
        assert_eq!(of("socks=c:1080").as_deref(), Some("socks5://c:1080"));
        assert_eq!(of(""), None);
        assert_eq!(address("socks://x:1/").as_deref(), Some("socks5://x:1"));
        assert_eq!(address("ftp://x:1"), None);
        assert_eq!(address("two words"), None);
    }
}
