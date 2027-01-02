//! The syntax, by the examples of its documentation (Adblock Plus "How to
//! write filters", uBlock Origin "Static filter syntax").

use lumen_blocker::rule::kind;
use lumen_blocker::{List, Verdict, compile};
use lumen_common::Url;

struct Lists(List, std::path::PathBuf);

impl Drop for Lists {
    fn drop(&mut self) {
        // (It is mapped until the list is gone: Windows deletes it then.)
        let _ = std::fs::remove_file(&self.1);
    }
}

fn lists(text: &str) -> Lists {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("lumen-rules-{}-{n}.bin", std::process::id()));
    std::fs::write(&path, compile(&[text]).0).unwrap();
    Lists(List::open(&path).unwrap(), path)
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

impl Lists {
    fn check(&self, to: &str, kinds: u32, page: &str) -> Verdict {
        self.0.check(&url(to), kinds, &url(page), &url(page))
    }

    fn blocks(&self, to: &str) -> bool {
        self.check(to, kind::IMAGE, "https://page.test/") != Verdict::Goes
    }
}

/// `rule` blocks all of `yes` and none of `no`.
fn expect(rule: &str, yes: &[&str], no: &[&str]) {
    let lists = lists(rule);
    for to in yes {
        assert!(lists.blocks(to), "{rule} should block {to}");
    }
    for to in no {
        assert!(!lists.blocks(to), "{rule} should not block {to}");
    }
}

#[test]
fn addresses() {
    expect(
        "/banner/*/img^",
        &[
            "http://example.com/banner/foo/img",
            "http://example.com/banner/foo/bar/img?param",
            "http://example.com/banner//img/foo",
        ],
        &[
            "http://example.com/banner/img",
            "http://example.com/banner/foo/imgraph",
            "http://example.com/banner/foo/img.gif",
        ],
    );
    expect(
        "||ads.example.com^",
        &[
            "http://ads.example.com/foo.gif",
            "http://server1.ads.example.com/foo.gif",
            "https://ads.example.com:8000/",
        ],
        &[
            "http://ads.example.com.ua/foo.gif",
            "http://example.com/redirect/http://ads.example.com/",
            "http://bads.example.com/",
        ],
    );
    expect(
        "|http://example.com/|",
        &["http://example.com/"],
        &[
            "http://example.com/foo.gif",
            "http://example.info/?u=http://example.com/",
        ],
    );
    expect(
        "swf|",
        &["http://example.com/annoyingflash.swf"],
        &["http://example.com/swf/index.html"],
    );
    expect(
        "|http://baddomain.example/",
        &["http://baddomain.example/banner.gif"],
        &["http://gooddomain.example/analyze?http://baddomain.example"],
    );
    expect(
        "||example.com/banner.gif",
        &[
            "http://example.com/banner.gif",
            "https://example.com/banner.gif",
            "http://www.example.com/banner.gif",
        ],
        &[
            "http://badexample.com/banner.gif",
            "http://gooddomain.example/analyze?http://example.com/banner.gif",
        ],
    );
    expect(
        "http://example.com^",
        &["http://example.com/", "http://example.com:8000/"],
        &["http://example.com.ar/"],
    );
    let accents = "^example.com^\n^%D1%82%D0%B5%D1%81%D1%82^\n^foo.bar^";
    for rule in accents.lines() {
        expect(
            rule,
            &["http://example.com:8000/foo.bar?a=12&b=%D1%82%D0%B5%D1%81%D1%82"],
            &["http://example.org/"],
        );
    }
    expect(
        r"/banner\d+/",
        &["http://a.test/banner123", "http://a.test/banner321"],
        &["http://a.test/banners"],
    );
    expect(
        "||online.*/promo?key=",
        &["https://x.online.test/promo?key=1"],
        &["https://online.test/promo"],
    );
    expect(
        "&rb=&uuid=",
        &["https://a.test/?a&rb=&uuid=3"],
        &["https://a.test/?rb=3"],
    );
    expect(
        "||домен.test^",
        &["http://xn--d1acufc.test/a"],
        &["http://a.test/"],
    );
    expect("BannerAd.gif", &["http://a.test/bannerad.gif"], &[]);
    expect(
        "BannerAd.gif$match-case",
        &["http://a.test/BannerAd.gif"],
        &["http://a.test/bannerad.gif"],
    );
}

#[test]
fn kinds_of_requests() {
    let l = lists(
        "||a.test^$script,stylesheet\n||b.test^$~image\n||c.test^$popup\n||d.test^\n||e.test^$object-subrequest\n||f.test^$all",
    );
    let page = "https://page.test/";
    let goes = |to: &str, kinds| l.check(to, kinds, page) == Verdict::Goes;
    assert!(!goes("http://a.test/", kind::SCRIPT) && !goes("http://a.test/", kind::STYLE));
    assert!(goes("http://a.test/", kind::IMAGE));
    assert!(goes("http://b.test/", kind::IMAGE) && !goes("http://b.test/", kind::XHR));
    assert!(goes("http://c.test/", kind::REQUESTS));
    assert!(l.0.blocks_popup(&url("http://c.test/"), &url(page)));
    assert!(
        !goes("http://d.test/", kind::FRAME)
            && !l.0.blocks_popup(&url("http://d.test/"), &url(page))
    );
    assert!(!goes("http://e.test/", kind::OBJECT));
    assert!(
        !goes("http://f.test/", kind::PING) && l.0.blocks_popup(&url("http://f.test/"), &url(page))
    );
}

#[test]
fn whose_page_it_is() {
    let l = lists(
        "||ad.test/a$domain=example.com|example.net\n\
         ||ad.test/b$domain=~example.com\n\
         ||ad.test/c$domain=example.com|~foo.example.com\n\
         ||ad.test/d$third-party\n||ad.test/e$~third-party\n\
         ||ad.test/f$domain=shop.*\n\
         *$script,domain=only.test\n\
         ||ad.test/h$3p,from=example.com\n\
         *$image,domain=deny.test,denyallow=good.test",
    );
    let blocks = |to: &str, page: &str| l.check(to, kind::IMAGE, page) != Verdict::Goes;
    assert!(blocks("http://ad.test/a", "http://example.com/"));
    assert!(blocks("http://ad.test/a", "http://www.example.net/"));
    assert!(!blocks("http://ad.test/a", "http://example.org/"));
    assert!(
        !blocks("http://ad.test/b", "http://a.example.com/")
            && blocks("http://ad.test/b", "http://b.test/")
    );
    assert!(blocks("http://ad.test/c", "http://example.com/"));
    assert!(blocks("http://ad.test/c", "http://bar.example.com/"));
    assert!(!blocks("http://ad.test/c", "http://a.foo.example.com/"));
    assert!(!blocks("http://ad.test/c", "http://other.test/"));
    assert!(
        blocks("http://ad.test/d", "http://x.test/")
            && !blocks("http://ad.test/d", "http://www.ad.test/")
    );
    assert!(
        !blocks("http://ad.test/e", "http://x.test/")
            && blocks("http://ad.test/e", "http://www.ad.test/")
    );
    assert!(
        blocks("http://ad.test/f", "http://www.shop.co.uk/")
            && blocks("http://ad.test/f", "http://shop.de/")
    );
    assert!(!blocks("http://ad.test/f", "http://shop.example.de/"));
    assert!(blocks("http://ad.test/h", "http://example.com/"));
    let script = |page: &str| l.check("https://any.test/x", kind::SCRIPT, page);
    assert_eq!(script("https://www.only.test/"), Verdict::Blocked);
    assert_eq!(script("https://other.test/"), Verdict::Goes);
    assert!(
        blocks("http://bad.test/x", "http://deny.test/")
            && !blocks("http://a.good.test/x", "http://deny.test/")
    );
}

#[test]
fn exceptions() {
    let l = lists(
        "adv\n@@advice.\n\
         ||ad.test^\n@@||ad.test/ok^\n\
         ||must.test^$important\n@@||must.test^\n\
         @@||white.test^$document\n\
         ||gone.test^$script,third-party\n||gone.test^$third-party,script,badfilter\n\
         @@||generic.test^$genericblock\n||ad.test^$domain=generic.test,script",
    );
    assert!(l.blocks("http://a.test/adv") && !l.blocks("http://a.test/advice.html"));
    assert!(l.blocks("http://ad.test/") && !l.blocks("http://ad.test/ok?"));
    assert!(l.blocks("http://must.test/"));
    let page = |to: &str, kinds, page: &str| l.check(to, kinds, page) != Verdict::Goes;
    assert!(!page(
        "http://ad.test/",
        kind::IMAGE,
        "https://www.white.test/x"
    ));
    assert!(!page("http://gone.test/", kind::SCRIPT, "https://a.test/"));
    assert!(!page(
        "http://ad.test/",
        kind::IMAGE,
        "https://generic.test/"
    ));
    assert!(page(
        "http://ad.test/",
        kind::SCRIPT,
        "https://generic.test/"
    ));
    // A frame in a page that is let alone is let alone.
    let (ad, frame) = (url("http://ad.test/"), url("https://frame.test/"));
    let top = url("https://white.test/");
    assert_eq!(l.0.check(&ad, kind::IMAGE, &frame, &top), Verdict::Goes);
}

#[test]
fn stand_ins_and_policies() {
    let l = lists(
        "||a.test^$rewrite=abp-resource:blank-js,domain=page.test\n\
         ||b.test^$script,redirect=noopjs\n\
         ||c.test^\n||c.test^$redirect-rule=1x1.gif,image\n||d.test^$redirect-rule=noop.js\n\
         ||e.test^$redirect=never-heard-of\n\
         $csp=script-src 'self' data:,domain=p.test\n||q.test^$csp=frame-src 'none'\n@@||q.test/ok^$csp=frame-src 'none'",
    );
    let replaced = |to: &str, kinds| match l.check(to, kinds, "https://page.test/") {
        Verdict::Replaced(with) => with.content_type,
        Verdict::Blocked => "blocked",
        Verdict::Goes => "goes",
    };
    assert!(replaced("https://a.test/", kind::SCRIPT).starts_with("text/javascript"));
    assert!(replaced("https://b.test/", kind::SCRIPT).starts_with("text/javascript"));
    assert_eq!(replaced("https://b.test/", kind::IMAGE), "goes");
    assert_eq!(replaced("https://c.test/", kind::IMAGE), "image/gif");
    assert_eq!(replaced("https://c.test/", kind::SCRIPT), "blocked");
    assert_eq!(replaced("https://d.test/", kind::SCRIPT), "goes");
    assert_eq!(replaced("https://e.test/", kind::SCRIPT), "goes");
    assert_eq!(
        l.0.policies(&url("https://p.test/x")),
        ["script-src 'self' data:"]
    );
    assert_eq!(l.0.policies(&url("https://q.test/")), ["frame-src 'none'"]);
    assert!(l.0.policies(&url("https://q.test/ok/")).is_empty());
}

#[test]
fn hidden_elements() {
    use lumen_blocker::names::{NameOf, may_have, number};
    let l = lists(
        "##.ad-box\n###ad_top\n##.ad.wide\n##ad-slot\n##a[href^=\"https://go.test/x\"]\n##div[id*=\"Gid\"]\n\
         example.com##.own\nexample.com,~a.example.com##.not-a\nexample.*##.any\n~b.test##.nearly\n\
         good.test#@#.ad-box\ngood.test#@#div[id*=\"Gid\"]\n\
         @@||quiet.test^$generichide\nquiet.test##.quiet\n@@||all.test^$elemhide\nall.test##.x\n\
         example.com#?#li:-abp-has(> .ad)\nexample.com#?#li:has-text(Ad)\n#?#li:has-text(Ad)\n\
         example.com##body:style(overflow: auto !important;)\nexample.com##body:style(background: url(x))\n\
         example.com##+js(set, a.b, true)\nexample.com#$#abort x\nexample.com##.x {color:red; top: 0 !important}\nexample.com##.gone {remove:true;}\nexample.com##.y {background:url(x)}",
    );
    let hidden = |page: &str| l.0.hidden(&url(page), &url(page));
    let h = hidden("https://www.example.com/");
    for has in [
        ".own{",
        ".not-a{",
        ".any{",
        "li:has(> .ad){display:none!important}",
        "body{overflow: auto !important;}",
        ".x{color:red !important;top: 0 !important;}",
        ".gone{display:none",
    ] {
        assert!(h.css.contains(has), "{has} in {}", h.css);
    }
    assert!(!h.css.contains("url("));
    assert_eq!(h.steps, ["li:has-text(Ad)"]);
    assert!(h.script.contains(r#"["set","a.b","true"]"#));
    assert!(h.everywhere.is_some() && h.lifted.is_empty());
    assert!(!hidden("https://a.example.com/").css.contains(".not-a"));
    assert!(hidden("https://example.co.uk/").css.contains(".any{"));
    assert_eq!(hidden("https://good.test/").lifted, ["div[id*=\"Gid\"]"]);
    let quiet = hidden("https://quiet.test/");
    assert!(quiet.everywhere.is_none() && quiet.css.contains(".quiet{"));
    assert_eq!(hidden("https://all.test/"), Default::default());

    let everywhere = l.0.everywhere();
    assert_eq!(
        &*everywhere.css,
        "div[id*=\"Gid\"]{display:none!important}\n"
    );
    let names = &everywhere.names;
    let of = |page: &str, what, name: &str| {
        let n = number(what, name);
        assert!(may_have(names, n));
        l.0.hidden_by_name(&url(page), &[n])
    };
    assert!(of("https://a.test/", NameOf::Class, "ad-box").starts_with(".ad-box{"));
    assert!(of("https://good.test/", NameOf::Class, "ad-box").is_empty());
    assert!(of("https://a.test/", NameOf::Id, "ad_top").starts_with("#ad_top{"));
    assert!(of("https://a.test/", NameOf::Class, "ad").starts_with(".ad.wide{"));
    assert!(of("https://a.test/", NameOf::Element, "ad-slot").starts_with("ad-slot{"));
    assert!(of("https://a.test/", NameOf::Host, "go.test").starts_with("a[href^="));
    assert!(of("https://a.test/", NameOf::Class, "nearly").starts_with(".nearly{"));
    assert!(of("https://b.test/", NameOf::Class, "nearly").is_empty());
    assert!(!may_have(names, number(NameOf::Class, "article")));
}

#[test]
fn what_is_not_understood_blocks_nothing() {
    let odd = "! comment\n[Adblock Plus 2.0]\n\n*\n||\n|\n@@\n||a.test^$unknown\n||a.test^$removeparam=x\n\
        ||a.test^$header=x:y\n||a.test^$sitekey=abc\n/(/\n/a**/\n||a.test^$domain=\n||a.test^$domain=/x/\n##\n#@#\na.test##\na.test##^script";
    let (_, counts) = compile(&[odd]);
    assert_eq!((counts.network, counts.hiding), (0, 0));
    assert!(!lists(odd).blocks("http://a.test/"));
}

#[test]
fn regular_expressions() {
    use lumen_blocker::regex::Regex;
    for (source, yes, no) in [
        (
            r"^https?:\/\/(35|104)\.(\d){1,3}\.(\d){1,3}\/",
            "https://104.12.3/",
            "https://105.1.2/",
        ),
        (
            r"\w{30,}\.me",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.me",
            "aaaa.me",
        ),
        (r"^(a|b)*c$", "ababc", "abdc"),
        (r"a(?=b)b", "ab", "ac"),
        (r"a(?!b)", "ac", "ab"),
        (r"\bfoo\b", "x foo.", "xfoo"),
        (r"[^a-c]+$", "xyz", "xyza"),
        (
            r"(a*)*b",
            "aab",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        (r"x{2,3}y", "xxy", "xy"),
        (r"a{,2}", "a{,2}", "aa"),
        (r"[a-f,0-9]{8,10}$", "0123abcd", "0123abcz"),
        (
            r"^Ad[\u200B-\u200D\uFEFF]*$",
            "Ad\u{200c}\u{feff}",
            "Ad\u{200e}",
        ),
        ("^An[uú]ncio$", "Anúncio", "Anncio"),
        (r"\.(php|j$)", "a.j", "a.js"),
        // (Nothing, 8000 * 8000 * 8000 times.)
        ("a(((){8000}){8000}){8000}b", "ab", "a"),
    ] {
        let regex = Regex::parse(source, false).unwrap();
        assert!(regex.is_match(yes.as_bytes()), "{source} {yes}");
        assert!(!regex.is_match(no.as_bytes()), "{source} {no}");
    }
    for bad in [
        "(",
        "a**",
        "[",
        r"\1",
        "(?<a>b)",
        r"\p{L}",
        "a{99999}",
        "(a{1000}){1000}",
        "*a",
    ] {
        assert!(Regex::parse(bad, false).is_none(), "{bad}");
    }
}
