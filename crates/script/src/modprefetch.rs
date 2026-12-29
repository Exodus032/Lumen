//! Parallel fetching of a module graph. QuickJS asks the loader for one
//! module at a time, and the loader blocks on its fetch, so a graph of many
//! small chunks (Vite/Rollup builds: letterboxd.com's ~150) loaded as a
//! waterfall, one round trip per module. Chrome fetches the static imports
//! of a module in parallel as soon as its source arrives; here the static
//! `import`/`export … from` specifiers of each source are scanned and their
//! fetches start on a few background threads (recursively), so the loader
//! mostly takes finished sources.
//!
//! A specifier the scan got wrong costs one unused fetch. `import()` waits
//! here until its whole graph is there ([`ModulePrefetch::ready`]) instead of
//! holding the page up.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use lumen_common::Url;
use lumen_common::net::{CacheMode, Client, Credentials, Destination, Fetcher, Mode};

use crate::net::{self, ScriptRequest};
use crate::shared::MAX_PARALLEL_FETCHES;

/// Prefetched modules per document at most (sources held until the loader
/// takes them).
const MAX_ENTRIES: usize = 1024;

/// What a module fetch needs off the realm's thread.
#[derive(Clone)]
pub(crate) struct FetchContext {
    pub client: Client,
    pub base: Url,
    pub fetcher: Arc<dyn Fetcher>,
    pub map: Arc<crate::importmap::ImportMap>,
    /// Called when a module that is waited for is there.
    pub waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

enum Entry {
    Queued,
    Running,
    Done(Result<String, String>),
    /// Handed to the loader (or fetched by it): not fetched again.
    Taken,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    /// URLs and the nonce of whoever imports them.
    queue: VecDeque<(String, String)>,
    /// What each module imports statically.
    imports: HashMap<String, Vec<String>>,
    /// Someone waits for a graph.
    waited: bool,
    workers: usize,
}

impl State {
    fn enqueue(&mut self, url: &str, nonce: &str) {
        self.entries.insert(url.to_owned(), Entry::Queued);
        self.queue.push_back((url.to_owned(), nonce.to_owned()));
    }

    /// Whether nothing `url` imports, by itself or through others, is still
    /// on its way.
    fn imports_there(&mut self, url: &str, loaded: impl Fn(&str) -> bool) -> bool {
        let (mut left, mut seen) = (vec![url], std::collections::HashSet::from([url]));
        while let Some(module) = left.pop() {
            for import in self.imports.get(module).into_iter().flatten() {
                if loaded(import) || !seen.insert(import) {
                    continue;
                }
                match self.entries.get(import) {
                    Some(Entry::Queued | Entry::Running) if self.workers > 0 => {
                        self.waited = true;
                        return false;
                    }
                    // (The import fails, with this one.)
                    Some(Entry::Done(Err(_))) => return true,
                    _ => left.push(import),
                }
            }
        }
        true
    }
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
        // (Asked again for a graph that is on its way.)
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.imports.contains_key(url) {
            return;
        }
        drop(state);
        let mut deps: Vec<String> = Vec::new();
        for spec in static_imports(source) {
            if let Some(dep) = cx.map.resolve(spec, &base) {
                deps.push(dep.into());
            }
        }
        state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for dep in &deps {
            if state.entries.len() >= MAX_ENTRIES {
                break;
            }
            if !state.entries.contains_key(dep) {
                state.enqueue(dep, nonce);
            }
        }
        state.imports.insert(url.to_owned(), deps);
        self.start(&mut state, cx);
    }

    /// Threads for what is queued.
    fn start(self: &Arc<Self>, state: &mut State, cx: &FetchContext) {
        while state.workers < MAX_PARALLEL_FETCHES && state.workers < state.queue.len() {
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

    /// Whether the loader finds the module at `url` and all it imports
    /// statically without waiting; what is missing is fetched. `loaded`: in
    /// the realm already.
    pub(crate) fn ready(
        self: &Arc<Self>,
        cx: &FetchContext,
        url: &str,
        nonce: &str,
        loaded: impl Fn(&str) -> bool,
    ) -> bool {
        if !url.starts_with("http") || loaded(url) {
            return true;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        // (Taken and not there: it failed before, and is tried again.)
        if matches!(state.entries.get(url), None | Some(Entry::Taken))
            && state.entries.len() < MAX_ENTRIES
        {
            state.enqueue(url, nonce);
            state.imports.remove(url);
        }
        self.start(state, cx);
        match state.entries.get(url) {
            Some(Entry::Queued | Entry::Running) if state.workers > 0 => {
                state.waited = true;
                false
            }
            Some(Entry::Done(Err(_))) => true,
            _ => state.imports_there(url, loaded),
        }
    }

    /// [`Self::ready`] for what the module script `source` of `url` imports.
    pub(crate) fn imports_ready(
        self: &Arc<Self>,
        cx: &FetchContext,
        url: &str,
        source: &str,
        nonce: &str,
        loaded: impl Fn(&str) -> bool,
    ) -> bool {
        self.prefetch_imports(cx, url, source, nonce);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.imports_there(url, loaded)
    }

    /// The prefetched source of `url`: waits for a running fetch; `None`
    /// when the caller must fetch it (unknown, or still queued: taken off
    /// the queue so it is not fetched twice).
    pub(crate) fn take(&self, url: &str) -> Option<Result<String, String>> {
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
            if let Ok(source) = &result {
                self.prefetch_imports(cx, &url, source, &nonce);
            }
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.entries.insert(url, Entry::Done(result));
            self.done.notify_all();
            let waited = std::mem::take(&mut state.waited);
            drop(state);
            if waited && let Some(wake) = &cx.waker {
                wake();
            }
        }
    }
}

/// Fetch the module script at `url` (status checked, BOM stripped); `nonce`
/// is that of the script that imports it.
pub(crate) fn fetch(cx: &FetchContext, url: &str, nonce: &str) -> Result<String, String> {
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
        integrity: cx.map.integrity.get(url).cloned().unwrap_or_default(),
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
    Ok(String::from_utf8_lossy(body).into_owned())
}

/// The specifiers of `import … from "x"`, `import "x"` and
/// `export … from "x"` in `source`. A textual scan: keywords must not follow an identifier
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
            if body[end..].starts_with(quote) && !spec.starts_with("//") {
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
                "bare",
                "https://cdn.example/d.mjs"
            ]
        );
    }
}
