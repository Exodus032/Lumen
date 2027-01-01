//! The lists on disk: fetched, asked about again, and kept when something
//! else comes.

use std::path::PathBuf;
use std::sync::Mutex;

use lumen_blocker::rule::kind;
use lumen_blocker::{Blocker, Verdict};
use lumen_common::net::{Fetcher, Request, Response, Tainting};
use lumen_common::{Error, Result, Url};

/// A server that answers with the next of these: status, tag, body.
#[derive(Default)]
struct Server {
    answers: Mutex<Vec<(u16, &'static str, String)>>,
    asked: Mutex<Vec<Vec<(String, String)>>>,
}

impl Fetcher for Server {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.asked.lock().unwrap().push(request.headers.clone());
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            return Err(Error::Timeout);
        }
        let (status, tag, body) = answers.remove(0);
        Ok(Response {
            url: request.url.clone(),
            status,
            headers: vec![("ETag".to_owned(), tag.to_owned())],
            body: body.into_bytes(),
            tainting: Tainting::Basic,
        })
    }
}

fn list(title: &str, rules: usize, first: &str) -> String {
    let mut text = format!("[Adblock Plus 2.0]\n! Title: {title}\n! Expires: 4 days\n||{first}^\n");
    for i in 0..rules {
        text.push_str(&format!("||ad{i}.test^\n"));
    }
    text
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("lumen-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn blocks(blocker: &Blocker, host: &str) -> bool {
    let page = Url::parse("https://page.test/").unwrap();
    let url = Url::parse(&format!("https://{host}/x.js")).unwrap();
    let list = blocker.list().unwrap();
    list.check(&url, kind::SCRIPT, &page, &page) == Verdict::Blocked
}

#[test]
fn what_came_stays_until_something_better_comes() {
    let folder = Folder::new("store");
    let server = Server::default();
    let answer = |status, tag, body: String| {
        server.answers.lock().unwrap().push((status, tag, body));
    };
    let blocker = Blocker::open(folder.0.clone());
    assert!(blocker.list().is_none() && blocker.status().updated.is_none());
    // No network: nothing is blocked, and it says why.
    assert!(blocker.refresh(&server).unwrap_err().contains("EasyList"));
    assert!(blocker.list().is_none());

    answer(200, "a1", list("EasyList", 25_000, "first.test"));
    let spies = list("EasyPrivacy", 11_999, "spy.test") + "/log?format=\n";
    answer(200, "b1", spies);
    blocker.refresh(&server).unwrap();
    assert!(blocks(&blocker, "first.test") && blocks(&blocker, "a.spy.test"));
    assert!(!blocks(&blocker, "second.test"));
    let status = blocker.status();
    assert!(status.updated.is_some() && status.rules == 37_003 && status.problem.is_none());

    // The next start has them at once.
    drop(blocker);
    let blocker = Blocker::open(folder.0.clone());
    assert!(blocks(&blocker, "first.test"));
    // Google's cookie page does not work without its log.
    for (page, verdict) in [
        ("https://consent.google.de/c/o?x=1", Verdict::Goes),
        ("https://consent.youtube.com/m", Verdict::Goes),
        ("https://www.google.de/", Verdict::Blocked),
    ] {
        let page = Url::parse(page).unwrap();
        let url = Url::parse("https://play.google.com/log?format=json").unwrap();
        let list = blocker.list().unwrap();
        assert_eq!(list.check(&url, kind::XHR, &page, &page), verdict, "{page}");
    }
    assert_eq!(blocker.status().rules, 37_003);

    // Nothing new.
    server.asked.lock().unwrap().clear();
    answer(304, "", String::new());
    answer(304, "", String::new());
    blocker.refresh(&server).unwrap();
    let asked = server.asked.lock().unwrap().clone();
    assert_eq!(asked[0], [("if-none-match".to_owned(), "a1".to_owned())]);
    assert_eq!(asked[1], [("if-none-match".to_owned(), "b1".to_owned())]);

    // A login page, half a list, another list, an error: the old one stays.
    for (status, body) in [
        (200, "<!DOCTYPE html><title>Hotel</title>".to_owned()),
        (200, list("EasyList", 200, "second.test")),
        (200, list("EasyPrivacy", 25_000, "second.test")),
        (503, String::new()),
    ] {
        answer(status, "a2", body);
        answer(304, "", String::new());
        assert!(blocker.refresh(&server).is_err());
        assert!(blocks(&blocker, "first.test") && !blocks(&blocker, "second.test"));
    }

    // A new one takes its place.
    answer(200, "a2", list("EasyList", 25_000, "second.test"));
    answer(304, "", String::new());
    blocker.refresh(&server).unwrap();
    assert!(!blocks(&blocker, "first.test") && blocks(&blocker, "second.test"));
    assert!(blocks(&blocker, "spy.test"));

    // A compiled file that is damaged is made again without the network.
    drop(blocker);
    for file in std::fs::read_dir(&folder.0).unwrap().flatten() {
        if file.path().extension().is_some_and(|e| e == "bin") {
            std::fs::write(file.path(), b"LumenB").unwrap();
        }
    }
    let blocker = Blocker::open(folder.0.clone());
    assert!(blocker.list().is_none());
    let _ = blocker.refresh(&server);
    assert!(blocks(&blocker, "second.test"));
}
