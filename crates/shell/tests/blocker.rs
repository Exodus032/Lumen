//! What a page looks like with the blocker on: elements hidden by lists,
//! however late they come, blocked frames and pictures without room, and the
//! lists' own scripts. (That nothing leaves is tested in lumen-net.)

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumen_blocker::rule::kind;
use lumen_blocker::{List, Verdict, compile};
use lumen_common::blocking::{Hidden, REFUSAL};
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_common::{Error, Url};

use support::Page;

const PAGE: &str = "https://a.test/";

/// A web with a list in front of it.
struct Web {
    files: HashMap<&'static str, &'static str>,
    list: List,
    path: std::path::PathBuf,
    /// How often rules were asked for by name.
    asked: Mutex<Vec<usize>>,
}

impl Web {
    fn new(rules: &str, files: &[(&'static str, &'static str)]) -> Arc<Web> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("lumen-page-{}-{n}.bin", std::process::id()));
        std::fs::write(&path, compile(&[rules]).0).unwrap();
        Arc::new(Web {
            files: files.iter().copied().collect(),
            list: List::open(&path).unwrap(),
            path,
            asked: Mutex::default(),
        })
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Fetcher for Web {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        if let Some(top) = &request.top_level {
            let kinds = match request.destination {
                Destination::Frame => kind::FRAME,
                Destination::Image => kind::IMAGE,
                _ => kind::SCRIPT,
            };
            if self.list.check(&request.url, kinds, top, top) != Verdict::Goes {
                return Err(Error::Blocked(REFUSAL.to_owned()));
            }
        }
        let body = self.files.get(request.url.as_str());
        let body = body.ok_or_else(|| Error::Network(format!("not found: {}", request.url)))?;
        let kind = match request.destination {
            Destination::Image => "image/svg+xml",
            Destination::Script => "text/javascript",
            _ => "text/html",
        };
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: vec![("Content-Type".to_owned(), kind.to_owned())],
            body: body.as_bytes().to_vec(),
            tainting: Tainting::Basic,
        })
    }

    fn hidden(&self, page: &Url, top: &Url) -> Option<Hidden> {
        Some(self.list.hidden(page, top))
    }

    fn hidden_by_name(&self, page: &Url, _: &Url, names: &[u32]) -> String {
        self.asked.lock().unwrap().push(names.len());
        self.list.hidden_by_name(page, names)
    }
}

/// The ids of the elements that have a box.
const SHOWN: &str =
    "[...document.querySelectorAll('[id]')].filter(e => e.getClientRects().length).map(e => e.id).join()";

#[test]
fn elements_of_the_lists_are_hidden_whenever_they_come() {
    let web = Web::new(
        "##.ad-box\n###ad_top\n##ad-slot\n##a[href^=\"https://go.test/\"]\n##[data-ad]\n\
         a.test##.own\nb.test##.other\na.test#@#.fine-ad\n##.fine-ad\n\
         a.test#?#li:has(b:has-text(/^Ad$/))\na.test#?#h2:has-text(Sponsored) + ul",
        &[(
            PAGE,
            "<style>.ad-box{display:block!important}</style>\
             <p id=text class=story>x</p><p id=box class='x ad-box' style='display:block!important'>x</p>\
             <p id=ad_top>x</p><ad-slot id=slot>x</ad-slot><a id=link href='https://go.test/x'>x</a>\
             <a id=good href='https://good.test/'>x</a><p id=data data-ad>x</p><p id=own class=own>x</p>\
             <p id=other class=other>x</p><p id=fine class=fine-ad>x</p>\
             <ul><li id=one><b>Ad</b></li><li id=two><b>Add</b></li></ul>\
             <h2 id=head>Sponsored</h2><ul id=list><li>x</ul><script>1</script>",
        )],
    );
    let page = Page::visit(web.clone(), PAGE);
    assert_eq!(page.eval(SHOWN), "text,good,other,fine,two,head");
    // What script adds or changes later.
    page.eval(
        "const d = document.createElement('div'); d.innerHTML = '<p id=late class=ad-box>x</p><p id=later>x</p>'; \
         document.body.append(d)",
    );
    assert_eq!(page.eval("getComputedStyle(late).display"), "none");
    assert_eq!(page.eval("getComputedStyle(later).display"), "block");
    page.eval("later.id = 'ad_top'");
    assert_eq!(page.eval("getComputedStyle(d.lastChild).display"), "none");
    page.eval("two.firstChild.firstChild.data = 'Ad'");
    assert_eq!(page.eval("getComputedStyle(two).display"), "none");
    page.eval("one.firstChild.firstChild.data = 'News'");
    assert_eq!(page.eval("getComputedStyle(one).display"), "list-item");
    // The page is told nothing of it.
    assert_eq!(
        page.eval("[document.styleSheets.length, one.getAttributeNames().join()].join()"),
        "1,id"
    );
    // Names without rules cost no question.
    let asked = web.asked.lock().unwrap().len();
    page.eval("for (let i = 0; i < 50; i++) { text.className = 'c' + i; text.offsetWidth }");
    assert_eq!(web.asked.lock().unwrap().len(), asked);
    page.close();
}

#[test]
fn what_is_blocked_takes_no_room() {
    let web = Web::new(
        "||ads.test^",
        &[
            (
                PAGE,
                "<script>window.log = []</script>\
                 <iframe id=ad src='https://ads.test/f'></iframe><iframe id=ok src='/f'></iframe>\
                 <img id=pixel width=300 height=250 src='https://ads.test/i.svg' onerror=\"log.push('img')\">\
                 <img id=broken width=300 height=250 src='/missing.svg'>\
                 <script src='https://ads.test/x.js' onerror=\"log.push('script')\"></script>",
            ),
            ("https://a.test/f", "<p>x"),
        ],
    );
    let page = Page::visit(web, PAGE);
    assert_eq!(page.eval(SHOWN), "ok,broken");
    assert_eq!(page.eval("log.sort().join()"), "img,script");
    page.eval("ad.src = '/f'");
    for _ in 0..400 {
        if page.eval("ad.getClientRects().length") == "1" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(page.eval(SHOWN), "ad,ok,broken");
    page.close();
}

#[test]
fn scripts_of_the_lists_run_first() {
    let web = Web::new(
        "a.test##+js(set, app.ads.show, false)\na.test##+js(set, tracker, noopFunc)\n\
         a.test##+js(acs, document.getElementById, adLoader)\na.test##+js(aopr, popAds)\n\
         a.test##+js(nostif, showAd)\na.test##+js(aeld, click, popUnder)\n\
         a.test##+js(set-local-storage-item, seen, true)\na.test##+js(set-cookie, consent, yes)\n\
         a.test##+js(no-fetch-if, /stats)\na.test##+js(ra, style, p[style*=hidden], stay)\n\
         a.test##+js(rmnt, script, evilAdCode)\na.test##+js(set, app.x, alert(1))\n\
         a.test##+js(unheard-of, x)",
        &[(
            PAGE,
            "<p id=p style='overflow:hidden'>x</p>\
             <script>window.log = []; window.app = { ads: { show: true }, x: 1 }; window.tracker = () => log.push('track')</script>\
             <script>log.push('adLoader'); document.getElementById('p'); log.push('went on')</script>\
             <script>document.getElementById('p'); log.push('fine')</script>\
             <script>evilAdCode = 1; log.push('evil')</script>\
             <script>window.popAds = 1; try { popAds; log.push('pop') } catch { log.push('stopped') }</script>\
             <script>tracker(); setTimeout(function showAd() { log.push('ad') }, 1); setTimeout(() => log.push('time'), 1);\
             addEventListener('click', function () { popUnder }); fetch('/stats').then(r => log.push('fetch ' + r.status))</script>",
        )],
    );
    let page = Page::visit(web, PAGE);
    let mut log = String::new();
    for _ in 0..400 {
        log = page.eval("log.join()");
        if log.contains("time") && log.contains("fetch") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut log: Vec<&str> = log.split(',').collect();
    log.sort_unstable();
    assert_eq!(log, ["adLoader", "fetch 200", "fine", "stopped", "time"]);
    assert_eq!(
        page.eval("[app.ads.show, app.x, localStorage.seen, document.cookie, p.hasAttribute('style')].join()"),
        "false,1,true,consent=yes,false"
    );
    page.close();
}
