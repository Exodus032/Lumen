//! Header fields, attribute values and other small texts, damaged.

use lumen_common::Url;
use lumen_common::csp::Csp;
use lumen_common::datetime::{self, DateKind, DateLocale};
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::integrity::Integrity;
use lumen_common::net::{ReferrerPolicy, Tainting};
use lumen_common::security::{PermissionsPolicy, Sandbox};
use lumen_common::webvtt::{self, Node};
use lumen_damage::{Check, Meter};

#[global_allocator]
static METER: Meter = Meter;

const POLICY: &str = "default-src 'self' https://*.a.example:*/x/ data:; script-src 'nonce-abc123==' 'strict-dynamic' \
'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=' 'unsafe-inline'; frame-ancestors 'none', upgrade-insecure-requests; \
sandbox allow-scripts allow-forms; report-uri /r https://b.example/; report-to e; require-trusted-types-for 'script'; trusted-types a b 'allow-duplicates'";

fn policy(text: &str) {
    let url = Url::parse("https://a.example/x/y").expect("a URL");
    let headers = [
        ("Content-Security-Policy".to_owned(), text.to_owned()),
        ("Reporting-Endpoints".to_owned(), text.to_owned()),
    ];
    let csp = Csp::of_response(&headers, &url, 200).unwrap_or_else(|| Csp::of_document(&url, 200));
    csp.add_meta(text, &url, NodeId::ROOT);
    let other = Url::parse("http://www.a.example:8080/x/z").expect("a URL");
    csp.allows_base(&other);
    csp.allows_script_url(&other, "https://a.example/");
    csp.allows_script_action(&other, "a.js");
    csp.sandbox();
    csp.upgraded(&other);
    let (_, violations) = csp.take();
    for violation in violations.iter().take(20) {
        csp.reports(violation, &url);
    }
}

const SUBTITLES: &str = "WEBVTT - x\n\nNOTE a\nb\n\nSTYLE\n::cue(b) { color: red }\n\nREGION\nid:a width:40%\n\n1\n\
00:00:01.000 --> 00:00:02.500 line:50%,end position:10%,line-left size:33.3% align:start vertical:rl\n\
<v.loud Bob>a <b>b <i.x.y>c</b></i> <ruby>d<rt>e</ruby> <lang en>f</lang> <00:01.500><c.g>h</c>\n\n\
00:03.000 --> 00:04.000 line:-1\r\nx\r\ny\r\r00:04.000 --> 00:05.000\nz";

/// (Only texts with `&` ask for a parser.)
struct NoHtml;

impl HtmlParser for NoHtml {
    fn parse(&self, _: &[u8], _: Option<&str>, url: &Url, _: bool) -> Document {
        Document::new(url.clone())
    }
    fn parse_fragment(&self, _: &mut Document, _: NodeId, _: &str) -> Vec<NodeId> {
        Vec::new()
    }
    fn serialize(&self, _: &Document, _: NodeId, _: bool) -> String {
        String::new()
    }
}

fn subtitles(text: &str) {
    if let Some(file) = webvtt::parse(text) {
        for cue in &file.cues {
            assert!(cue.start.is_finite() && cue.end.is_finite());
            assert!((0.0..=100.0).contains(&cue.settings.size));
            tags(&cue.text);
        }
    }
    tags(text);
}

fn tags(text: &str) {
    let mut depth = 0_usize;
    for node in webvtt::cue_nodes(text, &NoHtml) {
        match node {
            Node::Open { .. } => depth += 1,
            Node::Close => depth = depth.checked_sub(1).expect("something to close"),
            Node::Text(_) | Node::Time(_) => {}
        }
        assert!(depth <= 128);
    }
    assert_eq!(depth, 0);
}

const KINDS: [DateKind; 5] = [
    DateKind::Date,
    DateKind::Month,
    DateKind::Week,
    DateKind::Time,
    DateKind::DateTimeLocal,
];

fn date(text: &str) {
    datetime::sanitize_color(text);
    datetime::parse_color(text);
    let number = datetime::parse_float(text);
    let tokens = datetime::parse_pattern(text);
    let locale = DateLocale::from_patterns(text, text, text, text);
    for kind in KINDS {
        if let Some(moment) = datetime::parse(kind, text) {
            let written = datetime::serialize(kind, &moment);
            assert_eq!(datetime::parse(kind, &written), Some(moment));
            datetime::display(kind, &moment, &locale, None);
            let number = datetime::to_number(kind, &moment);
            assert!(datetime::from_number(kind, number).is_some());
            datetime::decompose(&tokens, &moment);
        }
        datetime::sanitize(kind, text);
        if let Some(moment) = number.and_then(|n| datetime::from_number(kind, n)) {
            datetime::display(kind, &moment, &locale, None);
        }
    }
}

/// Each bad token is noted with the whole attribute.
#[test]
fn notes_on_a_long_attribute_are_few() {
    let attribute = "x ".repeat(20_000);
    let (found, notes) = Integrity::parse(&attribute);
    assert!(found.is_none() && !notes.is_empty());
    assert!(notes.iter().map(String::len).sum::<usize>() < 200_000);
}

lumen_damage::checks! {
    webvtt_files => Check::texts(&[SUBTITLES])
        .words(&["-->", "WEBVTT", "STYLE\n", "\n", "\n\n", "\r", "<", ">", "</", "<b>", "</b>", "<ruby>", "<rt>", "<v ", "<00:01.000>", "line:", "%", ",", "99:59:59.999", "NOTE"])
        .longest(60_000)
        .memory(24)
        .quick(1500)
        .run_text(subtitles);
    csp => Check::texts(&[POLICY])
        .words(&["'self'", "'none'", ";", ",", "*", "https:", "://", ":*", "'nonce-", "'sha512-", "script-src", "sandbox", "report-uri", " ", "%2F"])
        .longest(40_000)
        .memory(24)
        .quick(500)
        .run_text(policy);
    dates => Check::texts(&["2024-02-29T23:59:58.120", "2020-W53", "0001-01", "275760-09-13", "12:30", "d MMMM yyyy 'at' HH:mm", "#a1B2c3", "-1.5e10", "8640000000000000"])
        .words(&["-W", "T", ":", "yyyy", "MMM", "dd", "tt", "'", "e", "."])
        .longest(1000)
        .memory(4)
        .quick(4000)
        .run_text(date);
    attributes => Check::texts(&[
            "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=?x sha384-abc md5-x",
            "geolocation=(self \"https://a.example\"), camera=(), fullscreen=*, microphone=(\"https://b.example:9\" src)",
            "allow-scripts allow-same-origin allow-top-navigation-by-user-activation",
            "strict-origin-when-cross-origin, no-referrer",
        ])
        .words(&["sha512-", "?", "=(", ")", "\"", ",", "*", "allow-"])
        .longest(40_000)
        .memory(8)
        .quick(3000)
        .run_text(|text| {
            let url = Url::parse("https://a.example/x").expect("a URL");
            if let (Some(integrity), _) = Integrity::parse(text) {
                let _ = integrity.check(&url, Default::default(), Tainting::Basic, b"body");
            }
            PermissionsPolicy::top_level(&url.origin(), Some(text));
            Sandbox::parse(text);
            ReferrerPolicy::parse(text);
        });
}
