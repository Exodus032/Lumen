//! What the browser's own menus offer (Chrome's app, tab, omnibox and site
//! information menus), as entries for [`crate::context_menu`].

use lumen_common::Url;
use lumen_common::permissions::{PermissionName, Setting};

use crate::context_menu::{MenuAction, MenuEntry, TabAction};
use crate::keys::{Action, FindKey, ToolsKey};
use crate::tabs::Tab;
use crate::zoom::ZoomStep;

fn run(label: &str, shortcut: Option<&'static str>, action: Action) -> MenuEntry {
    MenuEntry::item(label, shortcut, MenuAction::Run(action))
}

/// The toolbar's menu; `web`: the active page can be saved, `closed`: a tab
/// can be opened again.
pub fn app(web: bool, closed: bool) -> Vec<MenuEntry> {
    vec![
        run("New tab", Some("Ctrl+T"), Action::NewTab),
        run("New window", Some("Ctrl+N"), Action::NewWindow),
        run(
            "New Incognito window",
            Some("Ctrl+Shift+N"),
            Action::NewIncognitoWindow,
        ),
        run("Reopen closed tab", Some("Ctrl+Shift+T"), Action::ReopenTab).enabled(closed),
        MenuEntry::Separator,
        run("History", Some("Ctrl+H"), Action::History),
        run("Downloads", Some("Ctrl+J"), Action::Downloads),
        run("Bookmarks", Some("Ctrl+Shift+O"), Action::BookmarkManager),
        MenuEntry::Separator,
        run("Zoom in", Some("Ctrl++"), Action::Zoom(ZoomStep::In)),
        run("Zoom out", Some("Ctrl+-"), Action::Zoom(ZoomStep::Out)),
        run("Full screen", Some("F11"), Action::Fullscreen),
        MenuEntry::Separator,
        run("Find\u{2026}", Some("Ctrl+F"), Action::Find(FindKey::Open)),
        run("Print\u{2026}", Some("Ctrl+P"), Action::Print),
        MenuEntry::item("Save as PDF\u{2026}", None, MenuAction::SavePdf),
        run("Save page as\u{2026}", Some("Ctrl+S"), Action::SavePage).enabled(web),
        MenuEntry::item("Site information", None, MenuAction::SiteInformation).enabled(web),
        MenuEntry::Separator,
        run(
            "Clear browsing data\u{2026}",
            Some("Ctrl+Shift+Del"),
            Action::ClearBrowsingData,
        ),
        run(
            "Developer tools",
            Some("Ctrl+Shift+I"),
            Action::Tools(ToolsKey::Toggle),
        ),
        MenuEntry::item("Settings", None, MenuAction::OpenSettings),
    ]
}

/// The menu of tab `idx` of `tabs`.
pub fn tab(tabs: &[Tab], idx: usize, closed: bool) -> Vec<MenuEntry> {
    let (tab, count) = (&tabs[idx], tabs.len());
    let item = |label, shortcut, action| {
        MenuEntry::item(label, shortcut, MenuAction::Tab(tab.id(), action))
    };
    let (pinned, muted) = (tab.pinned(), tab.muted());
    let others = tabs
        .iter()
        .enumerate()
        .any(|(i, t)| i != idx && !t.pinned());
    vec![
        item("New tab to the right", None, TabAction::NewRight),
        MenuEntry::Separator,
        item("Reload", Some("Ctrl+R"), TabAction::Reload),
        item("Duplicate", None, TabAction::Duplicate),
        item(
            if pinned { "Unpin tab" } else { "Pin tab" },
            None,
            TabAction::Pin(!pinned),
        ),
        item(
            if muted { "Unmute tab" } else { "Mute tab" },
            None,
            TabAction::Mute(!muted),
        ),
        item("Move tab to new window", None, TabAction::NewWindow).enabled(count > 1),
        MenuEntry::Separator,
        item("Close", Some("Ctrl+W"), TabAction::Close),
        item("Close other tabs", None, TabAction::CloseOthers).enabled(others),
        item("Close tabs to the right", None, TabAction::CloseRight).enabled(idx + 1 < count),
        MenuEntry::Separator,
        run("Reopen closed tab", Some("Ctrl+Shift+T"), Action::ReopenTab).enabled(closed),
    ]
}

/// The menu of the address field.
pub fn omnibox(selected: bool) -> Vec<MenuEntry> {
    let item = |label, shortcut, c| MenuEntry::item(label, Some(shortcut), MenuAction::Omnibox(c));
    vec![
        item("Cut", "Ctrl+X", 'x').enabled(selected),
        item("Copy", "Ctrl+C", 'c').enabled(selected),
        item("Paste", "Ctrl+V", 'v'),
        MenuEntry::Separator,
        item("Select all", "Ctrl+A", 'a'),
    ]
}

/// How a page reached the browser, as the icon and first line of its site
/// information say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Secure,
    NotSecure,
    /// A file of this computer.
    File,
    /// One of the browser's own pages.
    Browser,
    /// The page did not load.
    Failed,
}

impl Connection {
    pub fn of(url: &Url) -> Connection {
        match url.scheme() {
            "https" => Connection::Secure,
            "file" => Connection::File,
            "about" => Connection::Browser,
            // (Never leaves this computer.)
            "http" if is_loopback(url) => Connection::File,
            "view-source" => {
                Url::parse(url.path()).map_or(Connection::NotSecure, |u| Connection::of(&u))
            }
            _ => Connection::NotSecure,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Connection::Secure => "Connection is secure",
            Connection::NotSecure => "Connection is not secure",
            Connection::File => "On this computer",
            Connection::Browser => "A page of Lumen",
            Connection::Failed => "This page did not load",
        }
    }
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
    host == "localhost" || host.ends_with(".localhost") || ip.is_ok_and(|ip| ip.is_loopback())
}

/// What Lumen does by itself on the page's site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub name: PermissionName,
    pub on: bool,
    /// What turning it round stores: nothing when that is the usual.
    pub turned: Setting,
    /// What came of it on this page.
    pub news: Option<String>,
}

impl Switch {
    /// `usual`: what the settings say for every site.
    pub fn new(name: PermissionName, on: bool, usual: bool) -> Switch {
        let turned = match !on {
            turned if turned == usual => Setting::Ask,
            true => Setting::Allow,
            false => Setting::Block,
        };
        Switch {
            name,
            on,
            turned,
            news: None,
        }
    }
}

/// Site information for the page at `url`, whose `origin` got `decisions`
/// and has these `switches`.
pub fn site(
    url: &Url,
    connection: Connection,
    origin: Option<&str>,
    decisions: &[(PermissionName, Setting)],
    switches: &[Switch],
) -> Vec<MenuEntry> {
    let title = url.host_str().unwrap_or(match connection {
        Connection::Browser => "Lumen",
        Connection::File => "Local file",
        _ => "This page",
    });
    let mut entries = vec![
        MenuEntry::Note {
            text: title.to_owned(),
            strong: true,
        },
        MenuEntry::Note {
            text: connection.text().to_owned(),
            strong: false,
        },
    ];
    if connection == Connection::NotSecure {
        entries.push(MenuEntry::Note {
            text: "Do not enter passwords or cards here".to_owned(),
            strong: false,
        });
    }
    if let Some(host) = url.host_str().filter(|_| url.scheme() == "https") {
        let action = MenuAction::Certificate(host.to_owned());
        entries.push(MenuEntry::item("Certificate", None, action));
    }
    let Some(origin) = origin else {
        return entries;
    };
    entries.push(MenuEntry::Separator);
    for switch in switches {
        if let Some(news) = &switch.news {
            entries.push(MenuEntry::Note {
                text: news.clone(),
                strong: false,
            });
        }
        entries.push(MenuEntry::item(
            switch.name.label(),
            Some(if switch.on { "On" } else { "Off" }),
            MenuAction::Permission {
                origin: origin.to_owned(),
                name: switch.name,
                setting: switch.turned,
            },
        ));
    }
    if !switches.is_empty() {
        entries.push(MenuEntry::Separator);
    }
    for &(name, setting) in decisions {
        // (One click turns it round; "ask" is what Reset gives back.)
        let (now, next) = match setting {
            Setting::Allow => ("Allowed", Setting::Block),
            _ => ("Blocked", Setting::Allow),
        };
        entries.push(MenuEntry::item(
            name.label(),
            Some(now),
            MenuAction::Permission {
                origin: origin.to_owned(),
                name,
                setting: next,
            },
        ));
    }
    if !decisions.is_empty() {
        entries.push(MenuEntry::item(
            "Reset permissions",
            None,
            MenuAction::ResetPermissions(origin.to_owned()),
        ));
        entries.push(MenuEntry::Separator);
    }
    entries.push(MenuEntry::item(
        "Site settings",
        None,
        MenuAction::SiteSettings,
    ));
    entries
}

#[cfg(test)]
mod tests {
    use lumen_common::msg::TabId;

    use super::*;

    fn labels(entries: &[MenuEntry]) -> Vec<&str> {
        entries.iter().filter_map(MenuEntry::label).collect()
    }

    fn enabled(entries: &[MenuEntry], label: &str) -> bool {
        let entry = entries.iter().find(|e| e.label() == Some(label));
        matches!(entry, Some(MenuEntry::Item { enabled: true, .. }))
    }

    #[test]
    fn a_tab_offers_what_its_place_allows() {
        let now = std::time::Instant::now();
        let tabs = |n: u64| -> Vec<Tab> {
            let blank = || Url::parse("about:blank").unwrap();
            (0..n).map(|i| Tab::new(TabId(i), blank(), now)).collect()
        };
        let only = tab(&tabs(1), 0, false);
        for label in [
            "Close other tabs",
            "Close tabs to the right",
            "Reopen closed tab",
        ] {
            assert!(!enabled(&only, label), "{label}");
        }
        let last = tab(&tabs(5), 4, true);
        assert!(enabled(&last, "Close other tabs") && enabled(&last, "Reopen closed tab"));
        assert!(!enabled(&last, "Close tabs to the right"));
    }

    #[test]
    fn site_information_names_the_connection_and_turns_permissions_round() {
        let of = |s: &str| Connection::of(&Url::parse(s).unwrap());
        assert_eq!(of("https://a.test/"), Connection::Secure);
        assert_eq!(of("http://a.test/"), Connection::NotSecure);
        assert_eq!(of("http://127.0.0.1:8000/"), Connection::File);
        assert_eq!(of("about:settings"), Connection::Browser);
        assert_eq!(of("view-source:https://a.test/"), Connection::Secure);
        assert_eq!(of("data:text/html,x"), Connection::NotSecure);

        let url = Url::parse("https://a.test/x").unwrap();
        let of = Connection::of(&url);
        let entries = site(&url, of, Some("https://a.test"), &[], &[]);
        assert_eq!(
            labels(&entries),
            [
                "a.test",
                "Connection is secure",
                "Certificate",
                "Site settings"
            ]
        );
        let decided = [(PermissionName::Camera, Setting::Allow)];
        let entries = site(&url, of, Some("https://a.test"), &decided, &[]);
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Item {
                action: MenuAction::Permission {
                    setting: Setting::Block,
                    ..
                },
                shortcut: Some("Allowed"),
                ..
            }
        )));
        assert!(enabled(&entries, "Reset permissions"));
        assert!(!enabled(
            &site(&url, Connection::of(&url), None, &[], &[]),
            "Site settings"
        ));
    }

    #[test]
    fn a_switch_says_what_it_is_and_goes_back_to_the_usual() {
        let url = Url::parse("http://a.test/x").unwrap();
        let of = |on, usual| Switch::new(PermissionName::CookieWindows, on, usual);
        for (on, usual, turned) in [
            (true, true, Setting::Block),
            (false, true, Setting::Ask),
            (true, false, Setting::Ask),
            (false, false, Setting::Allow),
        ] {
            assert_eq!(of(on, usual).turned, turned, "{on} {usual}");
        }
        let mut switch = of(true, true);
        switch.news = Some("Cookie window answered: rejected".to_owned());
        let entries = site(
            &url,
            Connection::of(&url),
            Some("http://a.test"),
            &[],
            &[switch],
        );
        assert_eq!(
            labels(&entries)[3..],
            [
                "Cookie window answered: rejected",
                "Reject cookie windows",
                "Site settings"
            ]
        );
        let row = entries.iter().find_map(MenuEntry::switched);
        assert_eq!(row, Some(("On", true)));
    }
}
