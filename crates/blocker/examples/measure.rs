//! What the lists cost: `measure <folder with easylist.txt and
//! easyprivacy.txt> <file of lines "page url">`.

use std::time::Instant;

use lumen_blocker::rule::kind;
use lumen_blocker::{List, Verdict, compile};
use lumen_common::Url;

#[global_allocator]
static ALLOCATOR: lumen_memory::Allocator = lumen_memory::Allocator;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, requests] = &args[..] else {
        eprintln!("usage: measure <folder> <requests>");
        return;
    };
    let dir = std::path::Path::new(dir);
    let texts =
        ["easylist.txt", "easyprivacy.txt"].map(|f| std::fs::read_to_string(dir.join(f)).unwrap());
    let start = Instant::now();
    let (bytes, counts) = compile(&[&texts[0], &texts[1]]);
    println!(
        "{counts:?}, {} bytes, compiled in {:?}",
        bytes.len(),
        start.elapsed()
    );
    if std::env::var_os("UNKNOWN").is_some() {
        for line in texts.iter().flat_map(|t| t.lines()) {
            if !line.starts_with('!') && lumen_blocker::rule::Rule::parse(line).is_none() {
                println!("? {line}");
            }
        }
    }
    let path = dir.join("measure.bin");
    std::fs::write(&path, bytes).unwrap();
    let start = Instant::now();
    let list = List::open(&path).unwrap();
    println!("opened in {:?}", start.elapsed());
    println!(
        "{} bytes of style for every page, {} rules",
        list.everywhere().css.len(),
        list.everywhere().css.lines().count()
    );
    let text = std::fs::read_to_string(requests).unwrap();
    let pairs: Vec<(Url, Url)> = text
        .lines()
        .filter_map(|l| {
            let (page, url) = l.split_once(' ')?;
            Some((Url::parse(page).ok()?, Url::parse(url).ok()?))
        })
        .collect();
    for round in 0..4 {
        let (mut blocked, mut worst) = (0, std::time::Duration::ZERO);
        let start = Instant::now();
        for (page, url) in &pairs {
            let one = Instant::now();
            let kinds = match url.path().rsplit('.').next() {
                Some("js") => kind::SCRIPT,
                Some("css") => kind::STYLE,
                Some("png" | "jpg" | "gif" | "webp" | "svg") => kind::IMAGE,
                _ => kind::XHR,
            };
            blocked += usize::from(list.check(url, kinds, page, page) != Verdict::Goes);
            worst = worst.max(one.elapsed());
        }
        println!(
            "round {round}: {} requests, {blocked} blocked, {:?} each, {worst:?} the worst",
            pairs.len(),
            start.elapsed() / pairs.len().max(1) as u32
        );
    }
    let mut pages: Vec<&Url> = pairs.iter().map(|p| &p.0).collect();
    pages.dedup();
    let start = Instant::now();
    let css: usize = pages.iter().map(|p| list.hidden(p, p).css.len()).sum();
    println!(
        "what is hidden: {:?} a page, {} bytes",
        start.elapsed() / pages.len().max(1) as u32,
        css / pages.len().max(1)
    );
}
