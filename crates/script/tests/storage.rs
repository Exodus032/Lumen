//! Persistent site storage (`localStorage`, IndexedDB, CacheStorage) across
//! two `ScriptEngine`s sharing a profile directory, and `storage` events
//! across documents of one engine.

mod support;

use std::path::PathBuf;
use std::time::Duration;

use lumen_common::fakes::MapFetcher;
use lumen_script::ScriptEngine;
use support::*;

/// A fresh profile directory (removed on drop).
struct Profile(PathBuf);

impl Profile {
    fn new(tag: &str) -> Profile {
        let dir = std::env::temp_dir().join(format!("lumen-script-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Profile(dir)
    }

    fn engine(&self) -> ScriptEngine {
        ScriptEngine::new().with_storage_dir(Some(self.0.clone()))
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_log(f: &mut Fixture, prefix: &str) -> String {
    // Only a hang should reach the limit: 60 commits take 0.5 s, but five
    // times that with every core busy.
    let found = f.pump_until(Duration::from_secs(60), |f| {
        f.host.borrow().logs().iter().any(|l| l.starts_with(prefix))
    });
    assert!(
        found,
        "no {prefix}: {:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let logs = f.host.borrow().logs();
    logs.into_iter().find(|l| l.starts_with(prefix)).unwrap()
}

#[test]
fn site_storage_survives_an_engine_restart() {
    let profile = Profile::new("restart");
    {
        let engine = profile.engine();
        let mut f = fixture_with(&engine, doc(), MapFetcher::new());
        f.run(
            r#"localStorage.setItem('consent', 'yes');
               const req = indexedDB.open('app', 2);
               req.onupgradeneeded = e => {
                 const s = e.target.result.createObjectStore('items', { keyPath: 'id' });
                 s.createIndex('byTag', 'tag');
                 e.target.result.createObjectStore('counter', { autoIncrement: true });
               };
               req.onsuccess = e => {
                 const db = e.target.result;
                 const tx = db.transaction(['items', 'counter'], 'readwrite');
                 const s = tx.objectStore('items');
                 s.put({ id: 1, tag: 'a', blob: new Blob(['hello'], { type: 'text/plain' }),
                         when: new Date(5), m: new Map([[1, 'one']]), s: new Set([3]),
                         buf: new Uint8Array([7, 9]).buffer });
                 s.put({ id: 2, tag: 'b' });
                 s.put({ id: 3, tag: 'a' });
                 s.delete(3);
                 tx.objectStore('counter').add('x');
                 tx.oncomplete = () => console.log('idb stored');
               };
               caches.open('v1')
                 .then(c => c.put('/x.css', new Response('body{}', { headers: { 'content-type': 'text/css' } })))
                 .then(() => console.log('cache stored'));"#,
        );
        wait_log(&mut f, "idb stored");
        wait_log(&mut f, "cache stored");
        // A clean shutdown flushes the debounced writes.
        engine.flush_storage();
    }
    let engine = profile.engine();
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    assert_eq!(f.eval("localStorage.getItem('consent')"), "yes");
    f.run(
        r#"indexedDB.databases().then(l => console.log('dbs ' + JSON.stringify(l)));
           const req = indexedDB.open('app');
           req.onsuccess = e => {
             const db = window.db = e.target.result;
             const tx = db.transaction(['items', 'counter'], 'readwrite');
             const g = tx.objectStore('items').index('byTag').getAll('a');
             const n = tx.objectStore('items').count();
             const k = tx.objectStore('counter').add('y');
             tx.oncomplete = async () => {
               const v = g.result[0];
               console.log(['idb', db.version, g.result.length, v.id, v.blob instanceof Blob, v.blob.type,
                            await v.blob.text(), v.when.getTime(), v.m.get(1), v.s.has(3),
                            new Uint8Array(v.buf).join('+'), n.result, k.result].join(' '));
             };
           };
           caches.match('/x.css').then(async r => console.log('cache ' + r.status + ' ' + r.headers.get('content-type') + ' ' + await r.text()));"#,
    );
    assert_eq!(
        wait_log(&mut f, "dbs "),
        r#"dbs [{"name":"app","version":2}]"#
    );
    assert_eq!(
        wait_log(&mut f, "idb "),
        "idb 2 1 1 true text/plain hello 5 one true 7+9 2 2"
    );
    assert_eq!(wait_log(&mut f, "cache "), "cache 200 text/css body{}");
    f.run(
        r#"navigator.storage.estimate().then(e => console.log('estimate ' +
             (e.usage > 0) + ' ' + (e.usageDetails.indexedDB > 0) + ' ' + (e.usageDetails.caches === 6)));
           db.close();
           const del = indexedDB.deleteDatabase('app');
           del.onsuccess = () => indexedDB.databases().then(l => console.log('deleted ' + l.length));"#,
    );
    assert_eq!(wait_log(&mut f, "estimate "), "estimate true true true");
    assert_eq!(wait_log(&mut f, "deleted "), "deleted 0");
    let idb_files = walk(&profile.0.join("IndexedDB"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "idb"))
        .count();
    assert_eq!(idb_files, 0, "deleteDatabase removes the file");
}

/// Many transactions outgrow the log limit: the database is rewritten as a
/// snapshot (smaller than the appended log) and still reloads completely,
/// including writes appended after the snapshot.
#[test]
fn indexeddb_log_compacts_into_a_snapshot() {
    let profile = Profile::new("compact");
    let script = r#"const r = indexedDB.open('big', 1);
        r.onupgradeneeded = e => e.target.result.createObjectStore('s');
        r.onsuccess = async e => {
          const db = e.target.result;
          const put = (k, v) => new Promise(ok => { const t = db.transaction('s', 'readwrite'); t.objectStore('s').put(v, k); t.oncomplete = ok; });
          for (let i = 0; i < 60; i++) await put(i % 10, 'v' + i + 'x'.repeat(4000));
          console.log('written');
        };"#;
    {
        let engine = profile.engine();
        let mut f = fixture_with(&engine, doc(), MapFetcher::new());
        f.run(script);
        wait_log(&mut f, "written");
    }
    let size: u64 = walk(&profile.0.join("IndexedDB"))
        .iter()
        .map(|p| std::fs::metadata(p).unwrap().len())
        .sum();
    assert!(size < 60 * 4000, "compacted: {size} bytes");
    let engine = profile.engine();
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    f.run(
        r#"const r = indexedDB.open('big');
           r.onsuccess = e => {
             const g = e.target.result.transaction('s').objectStore('s').getAll();
             g.onsuccess = () => console.log('all ' + g.result.length + ' ' + g.result.map(v => v.slice(0, 3)).join(','));
           };"#,
    );
    assert_eq!(
        wait_log(&mut f, "all "),
        "all 10 v50,v51,v52,v53,v54,v55,v56,v57,v58,v59"
    );
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// An IndexedDB write in one document is seen by another document of the
/// origin that already had the database open (the stale copy reloads).
#[test]
fn indexeddb_writes_reach_other_documents() {
    let profile = Profile::new("idbshare");
    let engine = profile.engine();
    let mut a = fixture_with(&engine, doc(), MapFetcher::new());
    let mut b = fixture_with(&engine, doc(), MapFetcher::new());
    let open = r#"window.dbp = new Promise(ok => {
                    const r = indexedDB.open('shared', 1);
                    r.onupgradeneeded = e => e.target.result.createObjectStore('s');
                    r.onsuccess = e => ok(e.target.result);
                  });
                  dbp.then(() => console.log('open'));"#;
    a.run(open);
    wait_log(&mut a, "open");
    b.run(open);
    wait_log(&mut b, "open");
    a.run(
        r#"dbp.then(db => { const t = db.transaction('s', 'readwrite'); t.objectStore('s').put('from a', 'k');
                            t.oncomplete = () => console.log('put'); });"#,
    );
    wait_log(&mut a, "put");
    b.run(
        r#"dbp.then(db => { const g = db.transaction('s').objectStore('s').get('k');
                            g.onsuccess = () => console.log('got ' + g.result); });"#,
    );
    assert_eq!(wait_log(&mut b, "got "), "got from a");
}

#[test]
fn storage_events_reach_other_documents() {
    let engine = ScriptEngine::new();
    let mut a = fixture_with(&engine, doc(), MapFetcher::new());
    let mut b = fixture_with(&engine, doc(), MapFetcher::new());
    let mut c = fixture_with(&engine, doc(), MapFetcher::new());
    b.run(
        "addEventListener('storage', e => console.log(['ev', e.key, e.oldValue, e.newValue].map(String).join(',') + ' ' + e.url + ' ' + (e.storageArea === localStorage) + ' ' + e.isTrusted + ' ' + (e instanceof StorageEvent)))",
    );
    c.run("onstorage = e => console.log('c ' + e.key)");
    a.run(
        "addEventListener('storage', () => console.log('self'));
         localStorage.setItem('k', '1'); localStorage.setItem('k', '1'); localStorage.setItem('k', '2');
         localStorage.removeItem('k'); localStorage.removeItem('k'); localStorage.clear();
         localStorage.setItem('z', '9'); localStorage.clear();",
    );
    let done = b.pump_until(Duration::from_secs(5), |b| {
        b.host.borrow().logs().len() >= 5
    });
    assert!(done, "{:?}", b.host.borrow().logs());
    let url = DOC_URL;
    assert_eq!(
        b.host.borrow().logs(),
        [
            format!("ev,k,null,1 {url} true true true"),
            format!("ev,k,1,2 {url} true true true"),
            format!("ev,k,2,null {url} true true true"),
            format!("ev,z,null,9 {url} true true true"),
            format!("ev,null,null,null {url} true true true"),
        ]
    );
    c.pump_until(Duration::from_secs(5), |c| {
        c.host.borrow().logs().len() >= 5
    });
    assert_eq!(
        c.host.borrow().logs(),
        ["c k", "c k", "c k", "c z", "c null"]
    );
    a.pump_until(Duration::from_millis(50), |_| false);
    assert!(
        a.host.borrow().logs().is_empty(),
        "no event in the changing document"
    );
}

/// Openings of one database run one after another: the second waits for the
/// upgrade of the first and finds its stores.
#[test]
fn databases_open_in_turn() {
    let mut f = fixture();
    f.run(
        r#"for (const t of ['a', 'b', 'c']) {
             const req = indexedDB.open('same', 1);
             req.onblocked = () => console.log(t + ' blocked');
             req.onupgradeneeded = () => { console.log(t + ' upgrade'); req.result.createObjectStore('s'); };
             req.onsuccess = () => console.log(t + ' ' + [...req.result.objectStoreNames]);
           }"#,
    );
    let done = |f: &Fixture| f.host.borrow().logs().len() >= 4;
    assert!(
        f.pump_until(Duration::from_secs(10), done),
        "{:?}",
        f.errors()
    );
    assert_eq!(f.host.borrow().logs(), ["a upgrade", "a s", "b s", "c s"]);
}
