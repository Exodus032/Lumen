//! The `about:settings` page and the settings parser agree: submitting every
//! section form as rendered reproduces the settings it was rendered from,
//! each section applies its own fields, and nothing user-controlled reaches
//! the page unescaped.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::msg::TabMemory;
use lumen_common::net::{Destination, Fetcher, Request as NetRequest};
use lumen_shell::internal::{Bookmarks, MemoryRow, Pages};
use lumen_shell::settings::{
    ClearData, DarkPages, DnsChoice, ProxyChoice, Request, SearchEngine, Settings, Startup,
    is_stale_form,
};
use lumen_shell::theme::ThemeId;

fn pages() -> Pages {
    Pages::new(
        Arc::new(lumen_common::fakes::MapFetcher::new()),
        Bookmarks::default(),
    )
}

fn settings_html(pages: &Pages) -> String {
    let request =
        NetRequest::from_browser(Url::parse("about:settings").unwrap(), Destination::Document);
    String::from_utf8(pages.fetch(&request).unwrap().body).unwrap()
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Value of attribute `name` in the tag source `tag`.
fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!(" {name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')? + start;
    Some(unescape(&tag[start..end]))
}

fn has_flag(tag: &str, flag: &str) -> bool {
    tag.split([' ', '>']).any(|w| w == flag)
}

/// What a browser submits for each `<form>` left as rendered: the GET URL.
fn submissions(html: &str) -> Vec<Url> {
    let mut out = Vec::new();
    for form in html.split("<form ").skip(1) {
        let form = &form[..form.find("</form>").expect("closed form")];
        let head = &form[..form.find('>').unwrap()];
        assert_eq!(attr(&format!(" {head}"), "method").as_deref(), Some("get"));
        assert_eq!(
            attr(&format!(" {head}"), "action").as_deref(),
            Some("about:settings")
        );
        let mut url = Url::parse("about:settings").unwrap();
        {
            let mut q = url.query_pairs_mut();
            for (i, _) in form.match_indices('<') {
                let rest = &form[i..];
                let tag = &rest[..rest.find('>').unwrap() + 1];
                if tag.starts_with("<input") {
                    let name = attr(tag, "name").expect("named input");
                    let kind = attr(tag, "type").unwrap_or_default();
                    let value = attr(tag, "value");
                    match kind.as_str() {
                        "checkbox" | "radio" => {
                            if has_flag(tag, "checked") {
                                q.append_pair(&name, value.as_deref().unwrap_or("on"));
                            }
                        }
                        _ => {
                            q.append_pair(&name, value.as_deref().unwrap_or(""));
                        }
                    }
                } else if tag.starts_with("<select") {
                    let name = attr(tag, "name").expect("named select");
                    let body = &rest[..rest.find("</select>").unwrap()];
                    let selected = body
                        .split("<option")
                        .skip(1)
                        .find(|o| has_flag(&o[..o.find('>').unwrap() + 1], "selected"))
                        .expect("a selected option");
                    q.append_pair(&name, &attr(selected, "value").unwrap());
                }
            }
        }
        out.push(url);
    }
    out
}

fn custom() -> Settings {
    Settings {
        theme: ThemeId::Forest,
        page_zoom: 175,
        show_bookmarks_bar: true,
        dark_pages: DarkPages::Theme,
        startup: Startup::Continue,
        startup_pages: vec!["https://a.test/x?y=1&z=2".into(), "about:bookmarks".into()],
        search: SearchEngine::Custom,
        search_custom: "https://s.test/find?a=1&q=%s".into(),
        javascript: false,
        block_third_party_cookies: true,
        do_not_track: false,
        block_ads: false,
        global_privacy_control: true,
        answer_cookie_windows: false,
        download_pdfs: true,
        download_folder: "D:\\files".into(),
        ask_download: true,
        proxy: ProxyChoice::Manual,
        proxy_server: "proxy.test:8080".into(),
        proxy_script: "https://p.test/p.pac".into(),
        dns: DnsChoice::Server,
        dns_server: "https://d.test/q{?dns}".into(),
        check_spelling: false,
        spelling_languages: vec!["de-DE".into(), "xx-made-up".into()],
        save_passwords: false,
        save_addresses: false,
        max_live_tabs: 9,
        discard_after_minutes: 0,
        throttle_background: false,
        hardware_video: false,
        tools_place: lumen_common::inspect::ToolsPlace::Right,
        tools_width: 0,
        tools_height: 0,
        unknown: vec![("from_the_future".into(), "x".into())],
    }
}

#[test]
fn unchanged_forms_reproduce_the_settings() {
    for shown in [Settings::default(), custom()] {
        let pages = pages();
        pages.set_settings(shown.clone());
        let html = settings_html(&pages);
        let urls = submissions(&html);
        // Twelve section forms, "Clear browsing data" and "Add an address".
        assert_eq!(urls.len(), 14, "{urls:?}");
        // Start from the opposite settings so every field must be carried
        // by some form (the theme is chosen by links, not a form field).
        let mut s = if shown == Settings::default() {
            custom()
        } else {
            Settings::default()
        };
        s.theme = shown.theme;
        s.unknown = shown.unknown.clone();
        let mut sections = 0;
        for url in &urls {
            match Request::parse(url, &s) {
                Some(Request::Update(next)) => {
                    s = next;
                    sections += 1;
                }
                Some(Request::Clear(what)) => assert_eq!(
                    what,
                    ClearData {
                        history: true,
                        cache: true,
                        ..ClearData::default()
                    }
                ),
                Some(Request::AddressSave { id, address }) => {
                    assert!(id.is_empty() && address.is_empty());
                }
                other => panic!("{url}: {other:?}"),
            }
        }
        assert_eq!(sections, 12);
        assert_eq!(s, shown, "forms of {shown:?}");
    }
}

#[test]
fn each_section_applies_only_its_fields() {
    let pages = pages();
    let target = custom();
    pages.set_settings(target.clone());
    let html = settings_html(&pages);
    let base = Settings::default();
    for url in submissions(&html) {
        let Some(Request::Update(next)) = Request::parse(&url, &base) else {
            continue;
        };
        let section = url
            .query_pairs()
            .find(|(k, _)| k == "section")
            .unwrap()
            .1
            .into_owned();
        let mut expected = base.clone();
        match section.as_str() {
            "appearance" => {
                expected.page_zoom = target.page_zoom;
                expected.show_bookmarks_bar = target.show_bookmarks_bar;
                expected.dark_pages = target.dark_pages;
            }
            "startup" => {
                expected.startup = target.startup;
                expected.startup_pages = target.startup_pages.clone();
            }
            "search" => {
                expected.search = target.search;
                expected.search_custom = target.search_custom.clone();
            }
            "privacy" => {
                expected.block_third_party_cookies = target.block_third_party_cookies;
                expected.do_not_track = target.do_not_track;
                expected.global_privacy_control = target.global_privacy_control;
                expected.answer_cookie_windows = target.answer_cookie_windows;
                expected.download_pdfs = target.download_pdfs;
            }
            "ads" => expected.block_ads = target.block_ads,
            "downloads" => {
                expected.download_folder = target.download_folder.clone();
                expected.ask_download = target.ask_download;
            }
            "network" => {
                expected.proxy = target.proxy;
                expected.proxy_server = target.proxy_server.clone();
                expected.proxy_script = target.proxy_script.clone();
                expected.dns = target.dns;
                expected.dns_server = target.dns_server.clone();
            }
            "spelling" => {
                expected.check_spelling = target.check_spelling;
                expected.spelling_languages = target.spelling_languages.clone();
            }
            "passwords" => expected.save_passwords = target.save_passwords,
            "addresses" => expected.save_addresses = target.save_addresses,
            "javascript" => expected.javascript = target.javascript,
            "performance" => {
                expected.max_live_tabs = target.max_live_tabs;
                expected.discard_after_minutes = target.discard_after_minutes;
                expected.throttle_background = target.throttle_background;
                expected.hardware_video = target.hardware_video;
            }
            other => panic!("unexpected section {other}"),
        }
        assert_eq!(next, expected, "section {section}");
    }
}

#[test]
fn forms_carry_the_settings_revision() {
    let pages = pages();
    pages.set_settings(custom());
    let shown = pages.settings_revision();
    pages.set_settings(custom());
    assert_eq!(
        pages.settings_revision(),
        shown,
        "same value, same revision"
    );
    let urls = submissions(&settings_html(&pages));
    let sections: Vec<&Url> = urls
        .iter()
        .filter(|u| u.query_pairs().any(|(k, _)| k == "section"))
        .collect();
    assert_eq!(sections.len(), 12);
    for url in &urls {
        assert!(!is_stale_form(url, shown), "{url}");
    }
    // Another tab saves: every section form of this page is now outdated
    // (the clear-data action carries no values and stays usable).
    pages.set_settings(Settings::default());
    let newer = pages.settings_revision();
    assert!(newer > shown);
    for url in &urls {
        let section = sections.contains(&url);
        assert_eq!(is_stale_form(url, newer), section, "{url}");
    }
    // A fresh render carries the new revision.
    for url in submissions(&settings_html(&pages)) {
        assert!(!is_stale_form(&url, newer), "{url}");
    }
}

#[test]
fn theme_links_and_actions_parse() {
    let pages = pages();
    let html = settings_html(&pages);
    let current = Settings::default();
    for id in ThemeId::ALL {
        let href = format!("href=\"about:settings?theme={}\"", id.as_str());
        assert!(html.contains(&href), "{href}");
        let url = Url::parse(&format!("about:settings?theme={}", id.as_str())).unwrap();
        match Request::parse(&url, &current) {
            Some(Request::Update(s)) => assert_eq!(s.theme, id),
            other => panic!("{other:?}"),
        }
    }
    assert!(html.contains("href=\"about:settings?action=refresh\""));
    for section in [
        "appearance",
        "startup",
        "search",
        "privacy",
        "javascript",
        "performance",
        "import",
        "about",
    ] {
        assert!(
            html.contains(&format!("<section id=\"{section}\">")),
            "{section}"
        );
    }
}

#[test]
fn page_has_no_script_and_escapes_user_strings() {
    let pages = pages();
    let evil = "\"><script>alert(1)</script><img src=x onerror=alert(2)>";
    // Values that went through validation can still carry markup characters.
    let s = Settings {
        search_custom: format!("https://s.test/?q=%s&x={evil}"),
        startup_pages: vec![format!("https://a.test/?q={evil}")],
        ..Settings::default()
    };
    pages.set_settings(s);
    let notice = pages.notice_url(format!("notice {evil}"));
    pages.set_memory(vec![MemoryRow {
        title: format!("title {evil}"),
        url: format!("https://m.test/{evil}"),
        live: true,
        memory: Some(TabMemory {
            dom: 3 << 20,
            nodes: 10,
            ..TabMemory::default()
        }),
    }]);
    let request = NetRequest::from_browser(notice, Destination::Document);
    let html = String::from_utf8(pages.fetch(&request).unwrap().body)
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        html.contains("<p class=\"note\">notice &quot;&gt;"),
        "notice shown"
    );
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("<img"), "{html}");
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("3.0 mb"), "memory table shown");
}
