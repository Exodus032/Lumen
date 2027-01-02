//! Parallel fetching of a module graph. QuickJS asks the loader for one
//! module at a time, and the loader blocks on its fetch, so a graph of many
//! small chunks (Vite/Rollup builds: letterboxd.com's ~150) loaded as a
//! waterfall, one round trip per module. Chrome fetches the static imports
//! of a module in parallel as soon as its source arrives; here the static
//! `import`/`export … from` specifiers of each source are scanned and their
//! fetches start on a few background threads (recursively), so the loader
//! mostly takes finished sources.
//!
//! A specifier the scan got wrong costs one unused fetch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lumen_common::Url;
use lumen_common::net::{CacheMode, Client, Credentials, Destination, Fetcher, Mode};

use crate::net::{self, ScriptRequest};
use crate::shared::MAX_PARALLEL_FETCHES;

/// Prefetched modules per realm at most (sources held until the loader
/// takes them).
const MAX_ENTRIES: usize = 1024;

/// What a module fetch needs off the realm's thread.
#[derive(Clone)]
pub(crate) struct FetchContext {
    pub client: Client,
    pub base: Url,
    pub fetcher: Arc<dyn Fetcher>,
    pub map: Arc<crate::importmap::ImportMap>,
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
    /// How many of them are fetching.
    busy: usize,
    /// What the modules seen so far import.
    imports: HashMap<String, Vec<String>>,
    /// Modules somebody waits for, with all they import, and whom to tell.
    awaited: Vec<(String, Wake)>,
}

/// Wakes the realm's thread.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

impl State {
    /// Have the module at `url` fetched, unless it is known.
    fn queue(&mut self, url: &str, nonce: &str) {
        if self.entries.len() < MAX_ENTRIES && !self.entries.contains_key(url) {
            self.entries.insert(url.to_owned(), Entry::Queued);
            self.queue.push_back((url.to_owned(), nonce.to_owned()));
        }
    }

    /// Whether nothing `url` needs, directly or not, is on its way. (What
    /// failed or was never asked for is the loader's to deal with.)
    fn is_complete(&self, url: &str) -> bool {
        let mut seen = HashSet::from([url]);
        let mut next = vec![url];
        while let Some(url) = next.pop() {
            match self.entries.get(url) {
                Some(Entry::Running) => return false,
                // (Without workers nobody would ever fetch it.)
                Some(Entry::Queued) if self.workers > 0 => return false,
                _ => {}
            }
            let imports = self.imports.get(url).into_iter().flatten();
            next.extend(imports.map(String::as_str).filter(|url| seen.insert(url)));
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
        let mut state = self.state();
        if state.imports.contains_key(url) || state.imports.len() >= MAX_ENTRIES {
            return;
        }
        let imports: Vec<String> = static_imports(source)
            .into_iter()
            .filter_map(|spec| Some(cx.map.resolve(spec, &base)?.into()))
            .collect();
        for import in &imports {
            state.queue(import, nonce);
        }
        state.imports.insert(url.to_owned(), imports);
        self.start_workers(&mut state, cx);
    }

    /// Start fetching the module at `url` and all it imports; `true`: there
    /// is nothing to wait for (any more). Else `wake` is called then.
    pub(crate) fn prefetch(
        self: &Arc<Self>,
        cx: &FetchContext,
        url: &str,
        nonce: &str,
        wake: Option<Wake>,
    ) -> bool {
        let mut state = self.state();
        state.queue(url, nonce);
        self.start_workers(&mut state, cx);
        let complete = state.is_complete(url);
        if !complete && let Some(wake) = wake {
            state.awaited.push((url.to_owned(), wake));
        }
        complete
    }

    /// Whether nothing the known module `url` imports is on its way; else
    /// `wake` is called when that is so.
    pub(crate) fn await_module(&self, url: &str, wake: Wake) -> bool {
        let mut state = self.state();
        let complete = state.is_complete(url);
        if !complete && !state.awaited.iter().any(|(u, _)| u == url) {
            state.awaited.push((url.to_owned(), wake));
        }
        complete
    }

    /// Whether the module at `url` and all it imports is here.
    pub(crate) fn is_complete(&self, url: &str) -> bool {
        self.state().is_complete(url)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_workers(self: &Arc<Self>, state: &mut State, cx: &FetchContext) {
        while state.workers < MAX_PARALLEL_FETCHES && state.workers - state.busy < state.queue.len()
        {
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
        let mut state = self.state();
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

    /// Wake those whose modules are here, whatever becomes of one of them.
    /// (Without the memory to find out, the loader waits for what is missing.)
    fn tell(&self) {
        loop {
            let wake = {
                let mut state = self.state();
                let is_here = |(url, _): &(String, Wake)| {
                    net::guarded(|| state.is_complete(url)).unwrap_or(true)
                };
                let Some(at) = state.awaited.iter().position(is_here) else {
                    return;
                };
                state.awaited.swap_remove(at).1
            };
            let _ = net::guarded(|| wake());
        }
    }

    /// (Without memory anything that allocates is a panic, and a worker that
    /// ends so is waited for: all of that is guarded.)
    fn work(self: &Arc<Self>, cx: &FetchContext) {
        let _expendable = lumen_memory::expendable();
        loop {
            let (url, nonce) = {
                let mut state = self.state();
                let Some((url, nonce)) = state.queue.pop_front() else {
                    state.workers -= 1;
                    drop(state);
                    // (The loader may have taken the last one itself.)
                    return self.tell();
                };
                if let Some(entry) = state.entries.get_mut(&url) {
                    *entry = Entry::Running;
                }
                state.busy += 1;
                (url, nonce)
            };
            // (Whatever happens, somebody waits for an answer.)
            let result = net::guarded(|| {
                #[cfg(test)]
                assert!(!url.contains("fault"), "a fault of the loader");
                let result = fetch(cx, &url, &nonce);
                if let Ok(module) = &result {
                    self.prefetch_imports(cx, &url, &module.source, &nonce);
                }
                result
            })
            .flatten();
            let mut state = self.state();
            if let Some(entry) = state.entries.get_mut(&url) {
                *entry = Entry::Done(result);
            }
            state.busy -= 1;
            drop(state);
            self.done.notify_all();
            self.tell();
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
        integrity: cx.map.integrity.get(url).cloned().unwrap_or_default(),
        referrer_policy: None,
        referrer: None,
        keepalive: false,
        by: None,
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
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;

    struct Files;

    impl Fetcher for Files {
        fn fetch(
            &self,
            request: &lumen_common::net::Request,
        ) -> lumen_common::Result<lumen_common::net::Response> {
            Ok(lumen_common::net::Response {
                url: request.url.clone(),
                status: 200,
                headers: vec![("content-type".into(), "text/javascript".into())],
                body: b"export default 1".to_vec(),
                tainting: lumen_common::net::Tainting::Basic,
            })
        }
    }

    /// Whoever waits for a module whose loading ends in a panic is woken and
    /// gets an error, and the others are still loaded: one after the other, by
    /// more modules than there are threads.
    #[test]
    fn a_panic_is_an_error_of_the_module() {
        let base = Url::parse("https://a.example/").unwrap();
        let cx = FetchContext {
            client: Client::top(base.clone()),
            base,
            fetcher: Arc::new(Files),
            map: Arc::default(),
        };
        let modules = Arc::new(ModulePrefetch::default());
        let url = |i: usize| format!("https://a.example/fault{i}.js");
        let (tell, told) = channel();
        let source: String = (0..2 * MAX_PARALLEL_FETCHES)
            .map(|i| format!("import '{}';", url(i)))
            .collect();
        modules.prefetch_imports(&cx, "https://a.example/a.js", &source, "");
        let wake: Wake = Arc::new(move || tell.send(()).unwrap());
        if !modules.await_module("https://a.example/a.js", wake) {
            told.recv_timeout(Duration::from_secs(20)).expect("woken");
        }
        assert!(modules.is_complete("https://a.example/a.js"));
        for i in 0..2 * MAX_PARALLEL_FETCHES {
            assert!(matches!(modules.take(&url(i)), Some(Err(_))), "{i}");
        }
        assert_eq!(modules.state().busy, 0);
        modules.prefetch(&cx, "https://a.example/b.js", "", None);
        let module = modules.take("https://a.example/b.js");
        assert!(module.is_none_or(|m| m.is_ok()));
    }

    /// Waking somebody ends in a panic: the others are woken all the same.
    #[test]
    fn a_panic_in_a_wake_is_nobody_elses() {
        let base = Url::parse("https://a.example/").unwrap();
        let cx = FetchContext {
            client: Client::top(base.clone()),
            base,
            fetcher: Arc::new(Files),
            map: Arc::default(),
        };
        let urls = ["https://a.example/a.js", "https://a.example/b.js"];
        let modules = Arc::new(ModulePrefetch::default());
        let (tell, told) = channel();
        {
            let mut state = modules.state();
            urls.iter().for_each(|url| state.queue(url, ""));
            state.workers = 1;
            let fault: Wake = Arc::new(|| panic!("a fault of who is woken"));
            state.awaited.push((urls[0].into(), fault));
            for url in urls {
                let tell = tell.clone();
                let wake: Wake = Arc::new(move || tell.send(url).unwrap());
                state.awaited.push((url.into(), wake));
            }
        }
        let worker = Arc::clone(&modules);
        let _ = std::thread::spawn(move || worker.work(&cx)).join();
        // (In any order: another thread may have come to help.)
        let next = || told.recv_timeout(Duration::from_secs(10)).expect("woken");
        let mut woken = [next(), next()];
        woken.sort_unstable();
        assert_eq!(woken, urls);
    }

    /// The loader takes the last module before a thread gets to it: who waits
    /// for it hears that there is nothing more to wait for.
    #[test]
    fn a_module_taken_from_the_queue_is_not_waited_for() {
        let modules = ModulePrefetch::default();
        let (tell, told) = channel();
        {
            let mut state = modules.state();
            state.queue("https://a.example/a.js", "");
            state.workers = 1;
        }
        let wake: Wake = Arc::new(move || tell.send(()).unwrap());
        assert!(!modules.await_module("https://a.example/a.js", wake));
        assert!(modules.take("https://a.example/a.js").is_none());
        let base = Url::parse("https://a.example/").unwrap();
        let cx = FetchContext {
            client: Client::top(base.clone()),
            base,
            fetcher: Arc::new(Files),
            map: Arc::default(),
        };
        Arc::new(modules).work(&cx);
        told.try_recv().expect("woken");
    }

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
