//! Lists with faults, and compiled files with faults: reading neither fails,
//! takes long or takes much memory.

use lumen_blocker::rule::kind;
use lumen_blocker::{List, compile};
use lumen_common::Url;
use lumen_damage::{Check, checks, shape};

#[global_allocator]
static METER: lumen_damage::Meter = lumen_damage::Meter;

const TEXT: &str = include_str!("sample.txt");

fn ask(bytes: &[u8], name: &str) {
    let path = std::env::temp_dir().join(format!("lumen-{name}-{}.bin", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    if let Ok(list) = List::open(&path) {
        let url = |s: &str| Url::parse(s).unwrap();
        let page = url("https://www.example.com/a?b=c");
        for to in [
            "https://ads.example.net/banner/12/img?x=1&adv=2",
            "https://a.doubleclick.test/x.js",
            "https://s3.us.amazonaws.com/0123456789abcdef0123456789abcdef012345678912345/abc",
        ] {
            list.check(&url(to), kind::REQUESTS, &page, &page);
            list.blocks_popup(&url(to), &page);
        }
        list.policies(&page);
        let hidden = list.hidden(&page, &page);
        for steps in &hidden.steps {
            let _ = lumen_blocker::procedural::parse(steps);
        }
        list.hidden_by_name(&page, &[1, 2, 3]);
    }
    let _ = std::fs::remove_file(path);
}

checks! {
    /// The text of a list.
    list_text => Check::new([TEXT.as_bytes().to_vec()]).shape(shape::TEXT).run(|bytes| {
        let text = String::from_utf8_lossy(bytes);
        ask(&compile(&[&text]).0, "text");
    });
    /// The compiled file.
    compiled => Check::new([compile(&[TEXT]).0]).run(|bytes| ask(bytes, "file"));
}
