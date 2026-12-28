//! The browser's own scripts are loaded piece by piece, when a page first
//! needs one. A name only another piece declares is no error until that line
//! runs, and then only in pages that have not loaded the other piece: every
//! name they use has to be a global of the realm they run in.

// (Release builds do not have the function that lists them.)
#![cfg(debug_assertions)]

mod support;

use std::time::Duration;

use lumen_script::{OwnGlobals, own_globals};
use support::fixture_waking;

/// Script giving the names used by `files` that the realm running it lacks,
/// and one that is certainly missing.
fn missing(files: &[OwnGlobals], worker: bool) -> String {
    let files = files.iter().filter(|f| f.worker == worker);
    let mut names: Vec<&str> = files.flat_map(|f| &f.used).map(String::as_str).collect();
    names.push("noSuchName");
    names.sort_unstable();
    names.dedup();
    let names = names.join(" ");
    format!("'{names}'.split(' ').filter(n => !(n in globalThis)).join(' ')")
}

#[test]
fn own_scripts_use_only_names_that_are_there() {
    let files = own_globals();
    assert!(files.len() > 70, "{} files", files.len());
    let uses = |f: &OwnGlobals| f.used.iter().any(|n| n == "Object");
    assert!(files.iter().filter(|f| uses(f)).count() > 50);

    let mut f = fixture_waking();
    let page = f.eval(&missing(&files, false));
    let code = format!("postMessage({})", missing(&files, true));
    f.run(&format!(
        "const w = new Worker(URL.createObjectURL(new Blob([{code:?}]))); \
         w.onmessage = e => console.log(e.data);"
    ));
    f.pump_until(Duration::from_secs(10), |f| {
        f.host.borrow().logs().len() > 1
    });
    let worker = f.host.borrow().logs()[1].clone();

    let mut wrong = Vec::new();
    for (list, of_worker) in [(page, false), (worker, true)] {
        let list: Vec<&str> = list.split(' ').collect();
        assert!(list.contains(&"noSuchName"), "{list:?}");
        for file in files.iter().filter(|f| f.worker == of_worker) {
            let names = file.used.iter().filter(|n| list.contains(&n.as_str()));
            wrong.extend(names.map(|n| format!("{}: {n}", file.file)));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
