//! What the browser's own menus offer (Chrome's app, tab, omnibox and site
//! information menus), as entries for [`crate::context_menu`].

use std::time::Instant;

use lumen_common::Url;
use lumen_common::msg::TabId;
use lumen_common::permissions::{PermissionName, Setting};

use crate::backups::Backup;
use crate::context_menu::{GroupAction, MenuAction, MenuEntry, TabAction};
use crate::keys::{Action, FindKey, ToolsKey};
use crate::listing;
use crate::tabs::{Group, GroupId, Tab};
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
        MenuEntry::item("Recently closed\u{2026}", None, MenuAction::RecentlyClosed),
        run(
            "Search tabs\u{2026}",
            Some("Ctrl+Shift+A"),
            Action::SearchTabs,
        ),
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

/// Closed tabs and windows offered at once.
const MAX_CLOSED: usize = 8;
/// Earlier sessions offered at once.
const MAX_SESSIONS: usize = 6;

/// What can be opened again: `tabs` of this window (what a page is called, and
/// when it was closed), closed `windows` (the same of their first page, and how
/// many tabs they have), each the last one first; the earlier `sessions`.
pub fn recently_closed(
    tabs: &[(String, Instant)],
    windows: &[(String, usize, Instant)],
    sessions: &[Backup],
    now: u64,
    offset: i64,
) -> Vec<MenuEntry> {
    let heading = |text: &str| MenuEntry::Note {
        text: text.to_owned(),
        strong: true,
    };
    let mut closed: Vec<(Instant, MenuEntry)> = Vec::new();
    for (i, (title, at)) in tabs.iter().enumerate() {
        let entry = MenuEntry::item(title.as_str(), None, MenuAction::ReopenTab(i));
        closed.push((*at, entry));
    }
    for (i, (title, n, at)) in windows.iter().enumerate() {
        let entry = MenuEntry::item(title.as_str(), None, MenuAction::ReopenWindow(i));
        closed.push((*at, entry.detail(listing::count(*n, "tab"))));
    }
    closed.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut entries = vec![heading("Recently closed")];
    if closed.is_empty() {
        entries.push(MenuEntry::Note {
            text: "No tab was closed yet".to_owned(),
            strong: false,
        });
    }
    entries.extend(closed.into_iter().take(MAX_CLOSED).map(|(_, e)| e));
    if !sessions.is_empty() {
        entries.push(MenuEntry::Separator);
        entries.push(heading("Earlier sessions"));
        entries.extend(sessions.iter().take(MAX_SESSIONS).map(|b| {
            let day = listing::day_label(b.at, now, offset);
            let label = format!("{day}, {}", listing::time_label(b.at, offset));
            MenuEntry::item(label, None, MenuAction::RestoreSession(b.id.clone()))
                .detail(listing::count(b.saved.tab_count(), "tab"))
        }));
    }
    entries.push(MenuEntry::Separator);
    entries.push(run("All history", Some("Ctrl+H"), Action::History));
    entries
}

/// The menu of a group of tabs; `all`: the window has no others.
pub fn group(group: &Group, all: bool) -> Vec<MenuEntry> {
    let item = |label, shortcut, action| {
        MenuEntry::item(label, shortcut, MenuAction::Group(group.id, action))
    };
    let fold = if group.folded {
        "Show its tabs"
    } else {
        "Hide its tabs"
    };
    vec![
        item("New tab in group", Some("Alt+Shift+C"), GroupAction::NewTab),
        item("Name and color\u{2026}", None, GroupAction::Edit),
        item(fold, None, GroupAction::Fold),
        item("Move group to new window", None, GroupAction::NewWindow).enabled(!all),
        MenuEntry::Separator,
        item("Ungroup", None, GroupAction::Ungroup),
        item("Close group", Some("Alt+Shift+W"), GroupAction::Close),
    ]
}

/// Groups offered at once.
const MAX_GROUPS: usize = 12;

/// Where tab `id` can go: a new group, or one of `groups` (what to call it, and
/// how many tabs it has).
pub fn groups(id: TabId, groups: &[(GroupId, String, usize)]) -> Vec<MenuEntry> {
    let item = |label: &str, action| MenuEntry::item(label, None, MenuAction::Tab(id, action));
    let mut entries = vec![item("New group", TabAction::NewGroup), MenuEntry::Separator];
    entries.extend(groups.iter().take(MAX_GROUPS).map(|(group, name, n)| {
        item(name, TabAction::ToGroup(*group)).detail(listing::count(*n, "tab"))
    }));
    entries
}

/// The menu of tab `idx` of `tabs`; `groups`: how many groups there are.
pub fn tab(tabs: &[Tab], idx: usize, groups: usize, closed: bool) -> Vec<MenuEntry> {
    let (tab, count) = (&tabs[idx], tabs.len());
    let item = |label, shortcut, action| {
        MenuEntry::item(label, shortcut, MenuAction::Tab(tab.id(), action))
    };
    let (pinned, muted) = (tab.pinned(), tab.muted());
    let others = tabs
        .iter()
        .enumerate()
        .any(|(i, t)| i != idx && !t.pinned());
    let own = tab.group().is_some();
    let to_group = match groups - usize::from(own) {
        0 => item("Add to new group", Some("Alt+Shift+P"), TabAction::NewGroup),
        _ => item("Add to group\u{2026}", None, TabAction::ChooseGroup),
    };
    let mut entries = vec![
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
    ];
    let leave = own.then(|| item("Remove from group", None, TabAction::LeaveGroup));
    let more = std::iter::once(to_group).chain(leave);
    entries.splice(1..1, more);
    entries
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
        let only = tab(&tabs(1), 0, 0, false);
        assert!(enabled(&only, "Add to new group"));
        for label in [
            "Close other tabs",
            "Close tabs to the right",
            "Reopen closed tab",
        ] {
            assert!(!enabled(&only, label), "{label}");
        }
        let last = tab(&tabs(5), 4, 2, true);
        assert!(enabled(&last, "Add to group\u{2026}"));
        assert!(enabled(&last, "Close other tabs") && enabled(&last, "Reopen closed tab"));
        assert!(!enabled(&last, "Close tabs to the right"));
    }

    #[test]
    fn what_was_closed_comes_last_first_then_the_sessions() {
        let start = Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        let tabs: Vec<_> = (0..9).map(|i| (format!("t{i}"), at(90 - i))).collect();
        let windows = [(
            "w".to_owned(),
            4,
            at(89) + std::time::Duration::from_millis(1),
        )];
        let now = 1_797_694_200;
        let session = |n: u64| Backup {
            id: format!("{n}-1"),
            at: now - n * 86_400,
            saved: crate::settings::SavedFile::parse("tab\thttps://a.test/\n").saved,
        };
        let sessions: Vec<_> = (1..9).map(session).collect();
        let entries = recently_closed(&tabs, &windows, &sessions, now, 0);
        let labels = labels(&entries);
        assert_eq!(labels[..4], ["Recently closed", "t0", "w", "t1"]);
        assert_eq!(labels[9..11], ["Earlier sessions", "Yesterday, 3:30 PM"]);
        assert_eq!(labels.len(), 1 + MAX_CLOSED + 1 + MAX_SESSIONS + 1);
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Item { action: MenuAction::ReopenWindow(0), shortcut: Some(s), .. } if s == "4 tabs"
        )));
        let none = recently_closed(&[], &[], &[], now, 0);
        assert_eq!(none.len(), 4);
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
                shortcut: Some(now),
                ..
            } if now == "Allowed"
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
