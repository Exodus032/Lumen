//! Frames of one origin run the same compiled code, and nobody can tell.

mod support;

use std::fmt::Write;
use std::sync::Arc;

use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineCommand, EngineEvent};
use support::Page;

/// A library with much code: a classic script and a module.
fn library(export: &str) -> String {
    let mut text = String::from("let count = 0;\n");
    for i in 0..3000 {
        writeln!(
            text,
            "function f{i}(a, b) {{ const c = a * {i} + b; return c > 10 ? 'big' + c : [c, a]; }}"
        )
        .unwrap();
    }
    text + export
}

fn web(frames: usize) -> Arc<MapFetcher> {
    let classic = "window.lib = { next: () => ++count, list: () => f1(1, 2), \
        error() { return null.x; }, async later() { await 0; return ++count; }, \
        *steps() { yield count; yield new Map; }, Kind: class { #p = 7; get p() { return this.#p; } }, \
        text: () => String(f2) };";
    let module = "import { shared } from './small.js'; export default class Part {}; \
        window.mod = { next: () => ++count, shared, meta: import.meta.url, Part };";
    // (Long enough for the code that could be shared.)
    let tagged = format!(
        "window.tagged = (tag => () => tag`a${{1}}b`)(s => s); //{}",
        "-".repeat(20_000)
    );
    let child = "<body><script src=/lib.js></script><script src=/tagged.js></script>\
        <script type=module src=/mod.js></script>";
    let body: String = (0..frames)
        .map(|i| format!("<iframe id=f{i} src=/child></iframe>"))
        .collect();
    Arc::new(
        MapFetcher::new()
            .with(
                "https://a.test/",
                "text/html",
                format!("<!doctype html><body>{body}"),
            )
            .with("https://a.test/child", "text/html", child)
            .with("https://a.test/lib.js", "text/javascript", library(classic))
            .with("https://a.test/mod.js", "text/javascript", library(module))
            .with(
                "https://a.test/small.js",
                "text/javascript",
                "export const shared = { n: 0 };",
            )
            .with("https://a.test/tagged.js", "text/javascript", tagged),
    )
}

#[test]
fn realms_keep_their_own_state() {
    let page = Page::visit(web(5), "https://a.test/");
    let each = |code: &str| page.eval(&format!("Array.from(frames).map(w => {code}).join()"));
    // (Each its own count, however often.)
    assert_eq!(
        page.eval("frames[2].lib.next(); frames[2].lib.next(); frames[3].mod.next()"),
        "1"
    );
    assert_eq!(each("w.lib.next()"), "1,1,3,1,1");
    assert_eq!(each("w.mod.next()"), "1,1,1,2,1");
    // What the code makes is of the realm it runs in.
    assert_eq!(
        each("w.lib.list() instanceof w.Array && !(w.lib.list() instanceof Array)"),
        ["true"; 5].join(",")
    );
    assert_eq!(
        each("[...w.lib.steps()][1] instanceof w.Map && new w.lib.Kind().p"),
        ["7"; 5].join(",")
    );
    assert_eq!(
        each("{ try { w.lib.error() } catch (e) { return e instanceof w.TypeError } }")
            .replace("undefined", "?"),
        // (An arrow with a block body.)
        ["true"; 5].join(",")
    );
    assert_eq!(
        page.run("return (await Promise.all(Array.from(frames).map(w => w.lib.later()))).join()"),
        "2,2,4,2,2"
    );
    assert_eq!(
        page.eval(
            "new Set(Array.from(frames).flatMap(w => [w.lib.Kind, w.mod.Part, w.mod.shared])).size"
        ),
        "15"
    );
    assert_eq!(each("w.mod.meta"), ["https://a.test/mod.js"; 5].join(","));
    assert_eq!(
        each("w.lib.text().startsWith('function f2(a, b)')"),
        ["true"; 5].join(",")
    );
    // The strings of a tagged template are one object per place and realm.
    assert_eq!(
        page.eval(
            "new Set(Array.from(frames).flatMap(w => [w.tagged(), w.tagged()])).size + ' ' + \
             (frames[4].tagged() instanceof frames[4].Array)"
        ),
        "5 true"
    );
    // The realm that compiled it goes; the others go on.
    page.eval("kept = frames[1].lib; f0.remove(); f1.remove(); f2.remove(); 0");
    page.run("await new Promise(r => setTimeout(r, 100)); return 0");
    assert_eq!(
        page.eval("[frames[0].lib.next(), frames[1].mod.next(), kept.next()].join()"),
        "3,2,3"
    );
    page.close();
}

#[test]
fn more_frames_cost_no_more_code() {
    let script = |frames: usize| {
        let page = Page::visit(web(frames), "https://a.test/");
        page.eval("Array.from(frames).every(w => w.lib && w.mod && w.tagged)");
        page.send(EngineCommand::ReportMemory);
        let bytes = match page.until(|e| matches!(e, EngineEvent::Memory(_))) {
            EngineEvent::Memory(memory) => memory.script,
            _ => unreachable!(),
        };
        page.close();
        bytes
    };
    let (one, three, eight) = (script(1), script(3), script(8));
    // (The first two compile for themselves; a closure for each function
    // stays.)
    let more = eight.saturating_sub(three) / 5;
    assert!(
        more < one * 4 / 10,
        "{one} for one, {three} for three, {eight} for eight"
    );
}
