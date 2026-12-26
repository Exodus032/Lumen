//! Which secure DNS server names are looked up at, if any.

use std::net::IpAddr;

use crate::settings::{DnsChoice, Settings};

/// Servers offered in the settings: what they are called, and their address.
pub const PROVIDERS: [(&str, &str); 4] = [
    (
        "Cloudflare (1.1.1.1)",
        "https://cloudflare-dns.com/dns-query",
    ),
    ("Google (Public DNS)", "https://dns.google/dns-query"),
    ("OpenDNS", "https://doh.opendns.com/dns-query"),
    ("Quad9 (9.9.9.9)", "https://dns.quad9.net/dns-query"),
];

/// The secure address of the DNS servers `used` by Windows, where they are of
/// a provider that is known to have one.
fn secured(used: &[IpAddr]) -> Option<&'static str> {
    const KNOWN: [(&[&str], &str); 6] = [
        (
            &[
                "1.1.1.1",
                "1.0.0.1",
                "2606:4700:4700::1111",
                "2606:4700:4700::1001",
            ],
            PROVIDERS[0].1,
        ),
        (
            &[
                "1.1.1.2",
                "1.0.0.2",
                "2606:4700:4700::1112",
                "2606:4700:4700::1002",
            ],
            "https://security.cloudflare-dns.com/dns-query",
        ),
        (
            &[
                "1.1.1.3",
                "1.0.0.3",
                "2606:4700:4700::1113",
                "2606:4700:4700::1003",
            ],
            "https://family.cloudflare-dns.com/dns-query",
        ),
        (
            &[
                "8.8.8.8",
                "8.8.4.4",
                "2001:4860:4860::8888",
                "2001:4860:4860::8844",
            ],
            PROVIDERS[1].1,
        ),
        (
            &[
                "208.67.222.222",
                "208.67.220.220",
                "2620:119:35::35",
                "2620:119:53::53",
            ],
            PROVIDERS[2].1,
        ),
        (
            &["9.9.9.9", "149.112.112.112", "2620:fe::fe", "2620:fe::9"],
            PROVIDERS[3].1,
        ),
    ];
    // (The one asked first counts.)
    let first = used.first()?.to_string();
    let known = KNOWN.iter().find(|(ips, _)| ips.contains(&&*first));
    known.map(|(_, address)| *address)
}

/// Have names looked up as `settings` say. (Before the network is started.)
pub fn apply(settings: &Settings) {
    let used = match settings.dns {
        DnsChoice::System => return,
        DnsChoice::Automatic => {
            let Some(server) = secured(&crate::sys::dns_servers()) else {
                return;
            };
            lumen_net::use_secure_dns(server, false)
        }
        DnsChoice::Server => lumen_net::use_secure_dns(&settings.dns_server, true),
    };
    if let Err(e) = used {
        eprintln!("lumen: secure DNS: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_servers_have_a_secure_address() {
        let of =
            |ips: &[&str]| secured(&ips.iter().map(|i| i.parse().unwrap()).collect::<Vec<_>>());
        assert_eq!(
            of(&["8.8.4.4", "192.168.1.1"]),
            Some("https://dns.google/dns-query")
        );
        assert_eq!(of(&["2620:fe::9"]), Some("https://dns.quad9.net/dns-query"));
        assert_eq!(of(&["192.168.1.1", "8.8.8.8"]), None);
        assert_eq!(of(&[]), None);
        for (_, address) in PROVIDERS {
            assert!(lumen_net::secure_dns_address(address).is_some());
        }
    }
}
