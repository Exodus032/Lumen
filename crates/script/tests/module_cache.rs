//! Compiled modules on disk. (The folder is the process's: one test.)

mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use lumen_common::Url;
use lumen_common::fakes::MapFetcher;
use lumen_script::ScriptEngine;
use support::*;

fn wait_for(what: &str, mut is: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The modules of the page in `dir` (the browser's own files are there too).
fn entries(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    // (Written under another name first.)
    let files = files
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|e| e == "qbc"));
    let names = ["/main.js", "/other.js", "/plain.js", "/broken.js"];
    let mut modules: Vec<_> = files
        .filter_map(|path| {
            let bytes = std::fs::read(&path).ok()?;
            // (A module's own name comes before those it imports.)
            let at = |name: &str| {
                let name = format!("https://example.com{name}");
                bytes.windows(name.len()).position(|w| w == name.as_bytes())
            };
            let found = names.into_iter().filter_map(|n| Some((at(n)?, n)));
            Some((found.min()?.1, path))
        })
        .collect();
    modules.sort();
    modules
}

#[test]
fn large_modules_are_compiled_once() {
    let dir = std::env::temp_dir().join(format!("lumen-module-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = ScriptEngine::new().with_code_cache_dir(Some(dir.clone()));

    let filler: String = (0..1500)
        .map(|i| format!("export function f{i}(a) {{ return a + {i} + 'some text'.length; }}\n"))
        .collect();
    let main = format!(
        "import {{ count, bump, whole }} from './other.js'; import './plain.js'; export * from './other.js';
         const first = count; bump(); const late = await Promise.resolve(7);
         const tag = () => (s => s)`a${{1}}b`;
         console.log([first, count, late, f9(1), tag() === tag(), tag().raw[1], whole(), import.meta.url].join());
         {filler}"
    );
    // (It imports the one that imports it.)
    let other = "import { f8 } from './main.js'; export let count = 1; export const bump = () => { count++; }; export const whole = () => f8(2);";
    // What an import says about its file is not in the bytecode.
    let plain =
        format!("import j from './a.json' with {{ type: 'json' }}; console.log(j.a);\n{filler}");
    let broken = format!("import './missing.js';\n{filler}");
    let visit = |missing: bool| {
        let mut fetcher = MapFetcher::new()
            .with(
                "https://example.com/main.js",
                "text/javascript",
                main.as_str(),
            )
            .with("https://example.com/other.js", "text/javascript", other)
            .with(
                "https://example.com/plain.js",
                "text/javascript",
                plain.as_str(),
            )
            .with(
                "https://example.com/broken.js",
                "text/javascript",
                broken.as_str(),
            )
            .with(
                "https://example.com/a.json",
                "application/json",
                "{\"a\":\"json\"}",
            );
        if !missing {
            fetcher = fetcher.with(
                "https://example.com/missing.js",
                "text/javascript",
                "console.log('there')",
            );
        }
        let mut f = fixture_with(&engine, doc(), fetcher);
        let url = Url::parse(DOC_URL).unwrap();
        f.ctx.run_module("import './main.js';", &url, None);
        f.ctx.run_module("import './broken.js';", &url, None);
        (f.host.borrow().logs(), f.errors().len())
    };

    let expected = ["json", "1,2,7,19,true,b,19,https://example.com/main.js"];
    let (logs, errors) = visit(false);
    assert_eq!(logs, [&expected[..], &["there"]].concat());
    assert_eq!(errors, 0);
    // (`other.js` is small, `plain.js` has an import with attributes.)
    wait_for("the large ones", || {
        let names = entries(&dir).into_iter().map(|(name, _)| name);
        names.eq(["/broken.js", "/main.js"])
    });

    // The files are used: their time changes.
    let old = SystemTime::now() - Duration::from_secs(3600);
    for (_, file) in entries(&dir) {
        let file = std::fs::File::options().append(true).open(file).unwrap();
        file.set_modified(old).unwrap();
    }
    assert_eq!(visit(false).0, logs);
    wait_for("used files", || {
        let mut files = entries(&dir).into_iter();
        files
            .all(|(_, f)| f.metadata().unwrap().modified().unwrap() > old + Duration::from_secs(60))
    });
    // An import that fails does so with a stored module too.
    let (logs, errors) = visit(true);
    assert_eq!(logs, expected);
    assert!(errors > 0);

    // Damaged ones are compiled again.
    for (_, file) in entries(&dir) {
        let mut bytes = std::fs::read(&file).unwrap();
        let at = bytes.len() / 2;
        bytes[at] ^= 0xff;
        std::fs::write(&file, bytes).unwrap();
    }
    assert_eq!(visit(false).0, [&expected[..], &["there"]].concat());
    let _ = std::fs::remove_dir_all(&dir);
}
