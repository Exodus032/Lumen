//! Parallel fetching of a module graph. QuickJS asks the loader for one
//! module at a time, and the loader blocks on its fetch, so a graph of many
//! small chunks (Vite/Rollup builds: letterboxd.com's ~150) loaded as a
//! waterfall, one round trip per module. Chrome fetches the static imports
//! of a module in parallel as soon as its source arrives; here the static
//! `import`/`export … from` specifiers of each source are scanned and their
//! fetches start on a few background threads (recursively), so the loader
//! mostly takes finished sources.
//!
//! Only relative and absolute URL specifiers are prefetched (bare ones need
//! the import map, which lives on the realm's thread); a specifier the scan
//! got wrong costs one unused fetch.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use lumen_common::Url;
use lumen_common::net::{CacheMode, Client, Credentials, Destination, Fetcher, Mode};

use crate::net::{self, ScriptRequest};

/// Module fetches at the same time. (More than of a page's own requests: a
/// graph is many small files, and what each one costs is its round trip.)
const MAX_PARALLEL: usize = 12;
/// Prefetched modules per realm at most (sources held until the loader
/// takes them).
const MAX_ENTRIES: usize = 1024;

/// What a module fetch needs off the realm's thread.
#[derive(Clone)]
pub(crate) struct FetchContext {
    pub client: Client,
    pub base: Url,
    pub fetcher: Arc<dyn Fetcher>,
    /// The import maps' `integrity` by URL.
    pub integrity: Arc<HashMap<String, String>>,
}

/// A fetched module script.
pub(crate) struct Fetched {
    pub source: String,
    /// The essence of its `Content-Type`, lower case.
    pub mime: String,
}

enum Entry {
    Queued,
    Running,
    Done(Result<Fetched, String>),
    /// Handed to the loader (or fetched by it): not fetched again.
    Taken,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    /// URLs and the nonce of whoever imports them.
    queue: VecDeque<(String, String)>,
    workers: usize,
}

#[derive(Default)]
pub(crate) struct ModulePrefetch {
    state: Mutex<State>,
    done: Condvar,
}

impl ModulePrefetch {
    /// Start fetching the static imports of the module at `url` (source
    /// `source`) that are not known yet; `nonce`: the module's.
    pub(crate) fn prefetch_imports(
        self: &Arc<Self>,
        cx: &FetchContext,
        url: &str,
        source: &str,
        nonce: &str,
    ) {
        let Ok(base) = Url::parse(url) else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for spec in static_imports(source) {
            if state.entries.len() >= MAX_ENTRIES {
                break;
            }
            let Ok(dep) = base.join(spec) else {
                continue;
            };
            let dep: String = dep.into();
            if state.entries.contains_key(&dep) {
                continue;
            }
            state.entries.insert(dep.clone(), Entry::Queued);
            state.queue.push_back((dep, nonce.to_owned()));
        }
        while state.workers < MAX_PARALLEL && state.workers < state.queue.len() {
            state.workers += 1;
            let this = Arc::clone(self);
            let cx = cx.clone();
            let spawned = std::thread::Builder::new()
                .name("lumen-module-prefetch".into())
                .spawn(move || this.work(&cx));
            if spawned.is_err() {
                state.workers -= 1;
                break;
            }
        }
    }

    /// The prefetched source of `url`: waits for a running fetch; `None`
    /// when the caller must fetch it (unknown, or still queued: taken off
    /// the queue so it is not fetched twice).
    pub(crate) fn take(&self, url: &str) -> Option<Result<Fetched, String>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match state.entries.get_mut(url) {
                None => {
                    if state.entries.len() < MAX_ENTRIES {
                        state.entries.insert(url.to_owned(), Entry::Taken);
                    }
                    return None;
                }
                Some(entry @ Entry::Queued) => {
                    *entry = Entry::Taken;
                    state.queue.retain(|(u, _)| u != url);
                    return None;
                }
                Some(Entry::Running) => {
                    state = self
                        .done
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(entry @ Entry::Done(_)) => {
                    let Entry::Done(result) = std::mem::replace(entry, Entry::Taken) else {
                        unreachable!()
                    };
                    return Some(result);
                }
                Some(Entry::Taken) => return None,
            }
        }
    }

    fn work(self: &Arc<Self>, cx: &FetchContext) {
        loop {
            let (url, nonce) = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let Some((url, nonce)) = state.queue.pop_front() else {
                    state.workers -= 1;
                    return;
                };
                state.entries.insert(url.clone(), Entry::Running);
                (url, nonce)
            };
            let result = fetch(cx, &url, &nonce);
            if let Ok(module) = &result {
                self.prefetch_imports(cx, &url, &module.source, &nonce);
            }
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.entries.insert(url, Entry::Done(result));
            self.done.notify_all();
        }
    }
}

/// Fetch the module script at `url` (status checked, BOM stripped); `nonce`
/// is that of the script that imports it.
pub(crate) fn fetch(cx: &FetchContext, url: &str, nonce: &str) -> Result<Fetched, String> {
    let req = ScriptRequest {
        url: url.to_owned(),
        method: "GET".to_owned(),
        headers: Vec::new(),
        body: None,
        mode: Mode::Cors,
        credentials: Credentials::SameOrigin,
        destination: Destination::Script,
        cache: CacheMode::Default,
        redirect: lumen_common::net::Redirect::Follow,
        integrity: cx.integrity.get(url).cloned().unwrap_or_default(),
        referrer_policy: None,
        referrer: None,
        keepalive: false,
    };
    let mut plan = net::plan(&cx.client, &cx.base, req)?;
    plan.amend_checks(|check| nonce.clone_into(&mut check.nonce));
    let resp = net::execute(&*cx.fetcher, &plan)?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("HTTP status {}", resp.status));
    }
    let body = resp
        .body
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(&resp.body);
    let mime = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or_else(String::new, |(_, v)| crate::worker::essence(v));
    Ok(Fetched {
        source: String::from_utf8_lossy(body).into_owned(),
        mime,
    })
}

/// The specifiers of `import … from "x"`, `import "x"` and
/// `export … from "x"` in `source` that are URLs (`./`, `../`, `/`,
/// `http(s):`). A textual scan: keywords must not follow an identifier
/// character or `.` (`Array.from("x")`); strings that merely look like an
/// import are prefetched in vain.
fn static_imports(source: &str) -> Vec<&str> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    for keyword in ["from", "import"] {
        for (at, _) in source.match_indices(keyword) {
            let before = at.checked_sub(1).map(|i| bytes[i]);
            if before.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.'))
            {
                continue;
            }
            let rest = &source[at + keyword.len()..];
            let trimmed = rest.trim_start_matches([' ', '\t', '\n', '\r']);
            let Some(quote) = trimmed.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                continue;
            };
            let body = &trimmed[1..];
            let Some(end) = body.find([quote, '\n']) else {
                continue;
            };
            let spec = &body[..end];
            if body[end..].starts_with(quote)
                && ["./", "../", "/", "http://", "https://"]
                    .iter()
                    .any(|p| spec.starts_with(p))
                && !spec.starts_with("//")
            {
                out.push(spec);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::static_imports;

    #[test]
    fn scans_static_import_specifiers() {
        let src = r#"import{a as b}from"./chunk-A.js";import "../side.js";
export { c } from './c.js'; export * from"https://cdn.example/d.mjs";
const x = Array.from("./not.js"); import("./lazy.js"); import y from "bare";
myfrom"./no.js"; import z from "//proto-relative.js";"#;
        let mut got = static_imports(src);
        got.sort_unstable();
        assert_eq!(
            got,
            [
                "../side.js",
                "./c.js",
                "./chunk-A.js",
                "https://cdn.example/d.mjs"
            ]
        );
    }
}
