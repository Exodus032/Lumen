//! Imported browser data must reach the stores through the same code the UI
//! uses: bookmark store, history file, cookie jar and cookie file.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::net::{Client, Fetcher};
use lumen_shell::internal::Bookmarks;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-apply-{}-{tag}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// An import report built by hand, in the shape the extractor produces.
fn report() -> lumen_import::Report {
    let soon = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    // One HttpOnly cookie (hidden from scripts) and one script-visible one.
    let cookie = lumen_import::Cookie {
        host: ".example.com".into(),
        path: "/".into(),
        name: "sid".into(),
        value: "abc".into(),
        expires: Some(soon),
        secure: true,
        http_only: true,
        same_site: lumen_common::net::SameSite::Unspecified,
    };
    let visible = lumen_import::Cookie {
        host: ".example.com".into(),
        path: "/".into(),
        name: "theme".into(),
        value: "dark".into(),
        expires: Some(soon),
        secure: true,
        http_only: false,
        same_site: lumen_common::net::SameSite::Unspecified,
    };
    lumen_import::Report {
        found: 1,
        bookmarks: vec![lumen_import::Bookmark {
            folder: vec!["Bookmarks bar".into()],
            title: "Example".into(),
            url: "https://example.com/".into(),
        }],
        visits: vec![lumen_import::Visit {
            url: "https://example.com/page".into(),
            title: "Page".into(),
            visits: 1,
            last_visit: 1_700_000_000,
        }],
        cookies: vec![cookie, visible],
        sources: vec!["Example 1".into()],
        notes: vec![],
        errors: vec![],
    }
}

#[test]
fn bookmarks_are_stored_and_persisted() {
    let path = temp_dir("bm").join("bookmarks.tsv");
    let _ = std::fs::remove_file(&path);
    let mut store = Bookmarks::load(Some(path.clone()));
    assert_eq!(store.add(&report().bookmarks), 1);
    assert_eq!(store.add(&report().bookmarks), 0, "URLs are deduped");

    let reloaded = Bookmarks::load(Some(path.clone()));
    assert_eq!(reloaded.items().len(), 1);
    assert_eq!(reloaded.items()[0].folder, ["Bookmarks bar"]);
    assert_eq!(reloaded.items()[0].url, "https://example.com/");
}

#[test]
fn cookies_reach_the_jar_and_the_cookie_file() {
    let dir = temp_dir("ck");
    let file = dir.join("cookies.tsv");
    let _ = std::fs::remove_file(&file);
    let fetcher = lumen_net::NetFetcher::with_cookie_file(file.clone());

    let report = report();
    let cookies: Vec<lumen_net::CookieIn> = report
        .cookies
        .iter()
        .map(|c| lumen_net::CookieIn {
            domain: c.host.trim_start_matches('.').to_owned(),
            domain_suffixed: c.host.starts_with('.'),
            path: c.path.clone(),
            name: c.name.clone(),
            value: c.value.clone(),
            expires: c.expires,
            secure: c.secure,
            http_only: c.http_only,
            same_site: c.same_site,
        })
        .collect();
    assert_eq!(fetcher.import_cookies(&cookies), 2);
    fetcher.save_cookies();

    let saved = std::fs::read_to_string(&file).unwrap();
    println!("FILE:\n{saved}");
    // domain, path, name, value, expiry, secure, HttpOnly, SameSite
    assert!(saved.contains(".example.com\t/\tsid\tabc\t"), "{saved}");
    assert!(saved.lines().any(|l| l.ends_with("\t1\t1\t\t0")), "{saved}");

    // The file reloads into a fresh jar: the domain cookie is sent to the
    // domain and its subdomains, and only the script-visible one is exposed.
    let fresh = lumen_net::NetFetcher::with_cookie_file(file);
    for host in ["https://example.com/", "https://www.example.com/"] {
        let url = Url::parse(host).unwrap();
        let doc = fresh.document_cookies(&Client::top(url.clone()));
        assert!(doc.contains("theme=dark"), "{host}: {doc}");
        assert!(!doc.contains("sid=abc"), "{host}: {doc}");
    }
}

#[test]
fn history_import_counts_only_web_urls() {
    let path = temp_dir("hist").join("history.tsv");
    let _ = std::fs::remove_file(&path);
    let mut history = lumen_shell::history::GlobalHistory::open(path.clone());
    let mut visits = report().visits;
    visits.push(lumen_import::Visit {
        url: "about:blank".into(),
        title: String::new(),
        visits: 1,
        last_visit: 1,
    });
    assert_eq!(history.import(&visits), 1);
    // A repeat import re-records the same URL instead of adding a row.
    assert_eq!(history.import(&visits), 1);
    assert_eq!(history.entries().len(), 1);
    assert!(history.entries()[0].url.starts_with("https://example.com"));
    assert_eq!(
        lumen_shell::history::GlobalHistory::open(path)
            .entries()
            .len(),
        1
    );
}

#[test]
fn applied_report_produces_a_summary() {
    let pages = lumen_shell::internal::Pages::new(
        Arc::new(lumen_net::NetFetcher::new()),
        Bookmarks::default(),
    );
    let (any, added) = pages.apply(&report());
    assert!(any, "a read source is reported");
    assert_eq!(added, 1);
    let status = pages.status_snapshot();
    assert!(status.summary.contains("1 bookmark,"), "{}", status.summary);
    assert!(status.summary.contains("Example 1"), "{}", status.summary);
    assert!(!status.running);
}
