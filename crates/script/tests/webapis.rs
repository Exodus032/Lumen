//! IndexedDB, SVG DOM interfaces, FileList and `window.event` (the 2026-12-11
//! web-platform wave) against the test-local host fakes.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use support::*;

#[test]
fn idb_open_upgrade_put_get_and_transaction_complete() {
    let mut f = fixture();
    f.run(
        r#"window.out = [];
           const req = indexedDB.open('db1', 3);
           req.onupgradeneeded = e => {
             out.push('upgrade ' + e.oldVersion + '>' + e.newVersion);
             const db = e.target.result;
             const s = db.createObjectStore('kv', { keyPath: 'id' });
             s.createIndex('byName', 'name', { unique: false });
           };
           req.onsuccess = e => {
             const db = e.target.result;
             out.push('open ' + db.version + ' ' + [...db.objectStoreNames].join(','));
             const tx = db.transaction('kv', 'readwrite');
             const s = tx.objectStore('kv');
             s.put({ id: 2, name: 'b' });
             s.put({ id: 1, name: 'a' });
             tx.oncomplete = () => {
               out.push('complete');
               const tx2 = db.transaction('kv');
               const g = tx2.objectStore('kv').getAll();
               g.onsuccess = () => console.log(out.join('|') + '|' + g.result.map(v => v.id + v.name).join(','));
             };
           };
           req.onerror = e => console.log('open error ' + e.target.error.name);
        "#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.ends_with("|1a,2b"))),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["upgrade 0>3|open 3 kv|complete|1a,2b"]
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Blob, File and the other structured-clone types survive the IndexedDB
/// clone in and out as real platform objects (a stored Blob used to come
/// back as `{}`, so `blob.arrayBuffer` was not a function).
#[test]
fn idb_blob_file_and_structured_values_round_trip() {
    let mut f = fixture();
    f.run(
        r#"const req = indexedDB.open('dbblob', 1);
           req.onupgradeneeded = e => e.target.result.createObjectStore('s', { keyPath: 'id' });
           req.onsuccess = e => {
             const db = e.target.result;
             const tx = db.transaction('s', 'readwrite');
             tx.objectStore('s').put({
               id: 1,
               blob: new Blob(['ABC'], { type: 'Text/Plain' }),
               file: new File(['hello'], 'a.txt', { type: 'text/plain', lastModified: 123 }),
               bytes: new Uint32Array([1, 2]),
               buffer: new Uint8Array([9, 8]).buffer,
               dv: new DataView(new Uint8Array([7, 6]).buffer),
               map: new Map([['a', new Date(5)]]),
               set: new Set([1, 2]),
               re: /ab+/gi,
             });
             tx.oncomplete = () => {
               const g = db.transaction('s').objectStore('s').get(1);
               g.onsuccess = async () => {
                 const v = g.result;
                 try {
                   const b = v.blob;
                   const parts = [];
                   parts.push('blob ' + (b instanceof Blob) + ' ' + b.size + ' ' + b.type + ' ' + (await b.text()) + ' ' + (await b.slice(1).text()));
                   const ab = await b.arrayBuffer();
                   parts.push('ab ' + ab.byteLength);
                   const chunk = await b.stream().getReader().read();
                   parts.push('stream ' + chunk.value.byteLength);
                   parts.push('file ' + (v.file instanceof File) + ' ' + v.file.name + ' ' + v.file.lastModified + ' ' + (await v.file.text()));
                   parts.push('bytes ' + (v.bytes instanceof Uint32Array) + ' ' + Array.from(v.bytes).join(','));
                   parts.push('buffer ' + (v.buffer instanceof ArrayBuffer) + ' ' + new Uint8Array(v.buffer).join(','));
                   parts.push('dv ' + (v.dv instanceof DataView) + ' ' + v.dv.getUint8(0) + v.dv.getUint8(1));
                   parts.push('map ' + (v.map instanceof Map) + ' ' + (v.map.get('a') instanceof Date) + ' ' + v.map.get('a').getTime());
                   parts.push('set ' + (v.set instanceof Set) + ' ' + [...v.set].join(','));
                   parts.push('re ' + (v.re instanceof RegExp) + ' ' + v.re.source + ' ' + v.re.flags);
                   console.log(parts.join('|'));
                 } catch (err) { console.log('fail ' + err); }
               };
               g.onerror = () => console.log('get-error ' + g.error.name);
             };
           };
           req.onerror = () => console.log('open-error ' + req.error.name);"#,
    );
    let want = "blob true 3 text/plain ABC BC|ab 3|stream 3|file true a.txt 123 hello|\
                bytes true 1,2|buffer true 9,8|dv true 76|map true true 5|set true 1,2|re true ab+ gi";
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == want)
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn idb_index_cursor_order_and_key_ranges() {
    let mut f = fixture();
    f.run(
        r#"window.out = [];
           const open = indexedDB.open('db2', 1);
           open.onupgradeneeded = e => {
             const s = e.target.result.createObjectStore('items', { autoIncrement: true });
             s.createIndex('byName', 'name');
           };
           open.onsuccess = e => {
             const db = e.target.result;
             const tx = db.transaction('items', 'readwrite');
             const s = tx.objectStore('items');
             for (const name of ['b', 'a', 'c', 'a']) s.add({ name });
             tx.oncomplete = () => {
               const r = db.transaction('items').objectStore('items').index('byName').openCursor(IDBKeyRange.lowerBound('b'));
               r.onsuccess = () => {
                 const c = r.result;
                 if (!c) return console.log(out.join(','));
                 out.push(c.key + ':' + c.primaryKey);
                 c.continue();
               };
             };
           };
        "#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| {
            let logs = f.host.borrow().logs();
            logs.iter().any(|l| l == "b:1,c:3")
        }),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Chromium's answers: what is a key, what comes back of it, which ranges
/// there are. (Dexie's smallest key is `-Infinity`.)
#[test]
fn idb_keys_are_chromiums() {
    let mut f = fixture();
    f.run(
        r#"window.out = [];
           const show = v => v instanceof ArrayBuffer ? 'ab' + new Uint8Array(v) : Array.isArray(v) ? '[' + v.map(show) + ']' : String(v);
           const t = make => { try { const r = make(); out.push(show(r.lower) + '..' + show(r.upper)); } catch (e) { out.push(e.name + ' ' + e.message.split(': ').pop()); } };
           const ring = []; ring.push(ring);
           const gone = new ArrayBuffer(4); structuredClone(gone, { transfer: [gone] });
           const R = IDBKeyRange, one = [1];
           t(() => R.bound(-Infinity, [[]]));
           t(() => R.only(NaN));
           t(() => R.only(undefined));
           t(() => R.only(ring));
           t(() => R.only([one, one]));
           t(() => R.only(gone));
           t(() => R.lowerBound(new Uint8Array([1, 2])));
           t(() => R.bound(2, 1));
           t(() => R.bound(1, 1, true));
           const open = indexedDB.open('keys', 1);
           open.onupgradeneeded = () => open.result.createObjectStore('s', { autoIncrement: true });
           open.onsuccess = () => {
             const s = open.result.transaction('s', 'readwrite').objectStore('s');
             for (const k of [Infinity, 'x', -Infinity, 0]) s.put('v' + k, k);
             s.put('more').onerror = e => { e.preventDefault(); out.push(e.target.error.name); };
             s.getAll(R.bound(-Infinity, Infinity)).onsuccess = e => console.log(out.concat(e.target.result).join('|'));
           };
        "#,
    );
    let want = "-Infinity..[[]]|DataError The parameter is not a valid key.|\
                DataError The parameter is not a valid key.|DataError The parameter is not a valid key.|\
                [[1],[1]]..[[1],[1]]|DataError The ArrayBuffer is detached.|ab1,2..undefined|\
                DataError The lower key is greater than the upper key.|\
                DataError The lower key and upper key are equal and one of the bounds is open.|\
                ConstraintError|v-Infinity|v0|vInfinity";
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == want)
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

/// Scripts that guard themselves fix members of the browser's objects
/// (Confiant's: `navigator.sendBeacon`) or freeze them.
#[test]
fn host_objects_take_fixed_properties() {
    let mut f = fixture();
    f.run(
        "for (const o of [navigator, performance, console]) {
           Object.defineProperty(o, 'sendBeacon', { writable: false, configurable: false });
           Object.defineProperty(o, 'one', { value: 1 });
           const d = Object.getOwnPropertyDescriptor(o, 'one');
           Object.freeze(o);
           console.log([typeof o.sendBeacon, o.one, d.value, d.writable, d.configurable, Object.isFrozen(o),
             Reflect.set(o, 'two', 2), Reflect.defineProperty(o, 'one', { value: 3 }), 'two' in o, delete o.nothing].join());
         }
         console.log(typeof navigator.userAgent, performance.now() > 0);",
    );
    let logs = f.host.borrow().logs();
    let one = "undefined,1,1,false,false,true,false,false,false,true";
    assert_eq!(logs, [one, one, one, "string true"], "{:?}", f.errors());
}

/// Properties defined on a storage area are items, as in Chromium.
#[test]
fn storage_properties_are_items() {
    let mut f = fixture();
    f.run(
        "Object.defineProperty(localStorage, 'a', { value: 1 });
         Object.defineProperty(localStorage, 'e', { enumerable: false });
         try { Object.defineProperty(localStorage, 'c', { get() {} }); } catch (e) { console.log(e.message); }
         console.log(localStorage.a, localStorage.getItem('e'), localStorage.length, Object.keys(localStorage));
         Object.defineProperty(localStorage, 'getItem', { value: () => 'mine' });
         localStorage.toString = 'x';
         console.log(localStorage.getItem('a'), typeof localStorage.toString, localStorage.length, delete localStorage.a, 'a' in localStorage);",
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "Failed to set a named property 'c' on 'Storage': Accessor properties are not allowed.",
            "1 undefined 2 [\"a\", \"e\"]",
            "mine string 3 true false",
        ],
        "{:?}",
        f.errors()
    );
}

#[test]
fn idb_transaction_abort_rolls_back_writes() {
    let mut f = fixture();
    f.run(
        r#"window.out = [];
           const open = indexedDB.open('db3', 1);
           open.onupgradeneeded = e => e.target.result.createObjectStore('kv');
           open.onsuccess = e => {
             const db = e.target.result;
             const tx = db.transaction('kv', 'readwrite');
             tx.objectStore('kv').put('kept', 'a');
             const tx2 = db.transaction('kv', 'readwrite');
             tx2.objectStore('kv').put('gone', 'b');
             tx2.abort();
             tx.oncomplete = () => {
               const g = db.transaction('kv').objectStore('kv').getAll();
               g.onsuccess = () => {
                 const c = db.transaction('kv').objectStore('kv').count();
                 c.onsuccess = () => console.log(g.result.join(',') + '|' + c.result);
               };
             };
           };
        "#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "kept|1")),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn svg_classes_bbox_and_viewbox() {
    let mut f = fixture();
    f.run(
        r#"const NS = 'http://www.w3.org/2000/svg';
           const svg = document.createElementNS(NS, 'svg');
           svg.setAttribute('viewBox', '0 0 100 50');
           const g = document.createElementNS(NS, 'g');
           const rect = document.createElementNS(NS, 'rect');
           rect.setAttribute('x', '10'); rect.setAttribute('y', '5');
           rect.setAttribute('width', '30'); rect.setAttribute('height', '20');
           const circle = document.createElementNS(NS, 'circle');
           circle.setAttribute('cx', '50'); circle.setAttribute('cy', '25'); circle.setAttribute('r', '5');
           g.appendChild(rect); g.appendChild(circle); svg.appendChild(g);
           document.body.appendChild(svg);
           const b = g.getBBox();
           console.log([
             svg instanceof SVGSVGElement, rect instanceof SVGRectElement,
             circle instanceof SVGCircleElement, g instanceof SVGGElement,
             rect instanceof SVGGeometryElement, rect instanceof SVGGraphicsElement,
             svg.viewBox.baseVal.width, svg.viewBox.baseVal.x,
             rect.getBBox().x, rect.getBBox().y, rect.getBBox().width, rect.getBBox().height,
             [b.x, b.y, b.width, b.height].join(' '),
             typeof svg.createSVGPoint().matrixTransform(svg.getScreenCTM()).x,
           ].join('|'));
        "#,
    );
    let logs = f.host.borrow().logs();
    let line = logs
        .iter()
        .find(|l| l.starts_with("true|"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        line,
        "true|true|true|true|true|true|100|0|10|5|30|20|10 5 45 25|number",
        "logs {:?} errors {:?}",
        logs,
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn file_list_is_exposed_by_file_inputs() {
    let mut f = fixture();
    f.run(
        r#"const input = document.createElement('input');
           input.type = 'file';
           document.body.appendChild(input);
           console.log([
             input.files instanceof FileList, input.files.length,
             input.files.item(0) === null, typeof FileList, new DataTransfer().files.length,
           ].join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["true|0|true|function|0"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn window_event_is_set_during_dispatch_only() {
    let mut f = fixture();
    f.run(
        r#"const el = document.getElementById('a');
           el.addEventListener('click', ev => console.log(
             (window.event === ev) + '|' + (event === ev) + '|' + (event.target === el)));
           el.dispatchEvent(new Event('click'));
           console.log(String(window.event));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["true|true|true", "undefined"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Chrome allows ≈10k React-sized frames; the default QuickJS budget must be
/// comparable (tab threads reserve 16 MiB, so 4 MiB is safe).
#[test]
fn default_js_stack_budget_is_chrome_comparable() {
    assert!(lumen_script::ScriptLimits::default().max_stack >= 4 << 20);
}

/// Script evaluation gets its own (longer) budget, but a runaway script is
/// still interrupted — the tab thread is busy, not the UI thread.
#[test]
fn runaway_script_evaluation_is_interrupted() {
    let engine = lumen_script::ScriptEngine::with_limits(lumen_script::ScriptLimits {
        entry_timeout: Duration::from_secs(5),
        script_timeout: Duration::from_millis(100),
        ..lumen_script::ScriptLimits::default()
    });
    let mut f = fixture_with(&engine, doc(), lumen_common::fakes::MapFetcher::new());
    let start = std::time::Instant::now();
    f.run("while (true) {}");
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(
        f.errors().iter().any(|e| e.contains("aborted")),
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("1 + 1"), "2", "context stays usable");
}

/// Deep (finite) recursion runs; runaway recursion throws QuickJS's
/// `RangeError` instead of overflowing the native stack or aborting.
#[test]
fn deep_recursion_succeeds_and_runaway_overflows() {
    let engine = lumen_script::ScriptEngine::with_limits(lumen_script::ScriptLimits {
        max_stack: 256 << 10,
        ..lumen_script::ScriptLimits::default()
    });
    let mut f = fixture_with(&engine, doc(), lumen_common::fakes::MapFetcher::new());
    f.run(
        "function d(n) { return n === 0 ? 0 : 1 + d(n - 1); }
         window.ok = String(d(100));",
    );
    assert_eq!(f.eval("ok"), "100", "{:?}", f.errors());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    f.run(
        "window.msg = (() => { try { (function f() { f(); })(); } catch (e) { return e.name + ': ' + e.message; } })();",
    );
    assert_eq!(
        f.eval("msg"),
        "RangeError: Maximum call stack size exceeded",
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("1 + 1"), "2", "context stays usable");
}

#[test]
fn dom_wrappers_have_chrome_string_tags() {
    let mut f = fixture();
    f.run(
        r#"const t = x => Object.prototype.toString.call(x);
           const input = document.createElement('input');
           const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
           console.log([
             String(document.body), t(document), t(input), t(input.classList), t(input.style),
             t(document.createRange()), t(document.querySelectorAll('div')), t(new Event('x')),
             t(new MouseEvent('x')), t(navigator), t(localStorage), t(location), t(history),
             t(document.createTextNode('x')), t(svg), String(document.documentElement),
           ].join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "[object HTMLBodyElement]|[object HTMLDocument]|[object HTMLInputElement]|[object DOMTokenList]|[object CSSStyleDeclaration]|[object Range]|[object NodeList]|[object Event]|[object MouseEvent]|[object Navigator]|[object Storage]|[object Location]|[object History]|[object Text]|[object SVGSVGElement]|[object HTMLHtmlElement]"
        ]
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn idb_key_ordering_and_cmp() {
    let mut f = fixture();
    f.run(
        r#"const keys = [3, 1, new Date(5), 'a', 'B', [1, 2], [1, 1]];
           const sorted = keys.slice().sort((a, b) => indexedDB.cmp(a, b));
           console.log(sorted.map(k => Array.isArray(k) ? '[' + k.join(',') + ']' : k instanceof Date ? 'D' + k.getTime() : String(k)).join(','));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["1,3,D5,B,a,[1,1],[1,2]"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// RFC/NIST known-answer vectors for the CNG-backed `crypto.subtle`.
#[test]
fn web_crypto_known_answer_vectors() {
    let mut f = fixture();
    f.run(
        r#"const hexb = s => new Uint8Array(s.match(/../g).map(h => parseInt(h, 16)));
           const hex = u8 => [...new Uint8Array(u8)].map(x => x.toString(16).padStart(2, '0')).join('');
           const enc = s => new Uint8Array([...s].map(c => c.charCodeAt(0)));
           (async () => {
             const out = [];
             try {
               out.push(hex(await crypto.subtle.digest('SHA-256', enc('abc'))));
               const hk = await crypto.subtle.importKey('raw', enc('Jefe'), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
               const sig = await crypto.subtle.sign('HMAC', hk, enc('what do ya want for nothing?'));
               out.push(hex(sig));
               out.push(String(await crypto.subtle.verify('HMAC', hk, sig, enc('what do ya want for nothing?'))));
               out.push(hex(await crypto.subtle.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt: enc('salt'), iterations: 1 }, await crypto.subtle.importKey('raw', enc('password'), 'PBKDF2', false, ['deriveBits']), 256)));
               const gcmKey = await crypto.subtle.importKey('raw', hexb('00000000000000000000000000000000'), { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
               out.push(hex(await crypto.subtle.encrypt({ name: 'AES-GCM', iv: hexb('000000000000000000000000') }, gcmKey, new Uint8Array(0))));
               const cbcKey = await crypto.subtle.importKey('raw', hexb('2b7e151628aed2a6abf7158809cf4f3c'), { name: 'AES-CBC' }, false, ['encrypt']);
               out.push(hex(await crypto.subtle.encrypt({ name: 'AES-CBC', iv: hexb('000102030405060708090a0b0c0d0e0f') }, cbcKey, hexb('6bc1bee22e409f96e93d7e117393172a'))).slice(0, 32));
               const ctrKey = await crypto.subtle.importKey('raw', hexb('2b7e151628aed2a6abf7158809cf4f3c'), { name: 'AES-CTR' }, false, ['encrypt']);
               out.push(hex(await crypto.subtle.encrypt({ name: 'AES-CTR', counter: hexb('f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff'), length: 64 }, ctrKey, hexb('6bc1bee22e409f96e93d7e117393172a'))));
               const kwKey = await crypto.subtle.importKey('raw', hexb('000102030405060708090a0b0c0d0e0f'), { name: 'AES-KW' }, false, ['wrapKey', 'unwrapKey']);
               const wrapped = await crypto.subtle.wrapKey('raw', await crypto.subtle.importKey('raw', hexb('00112233445566778899aabbccddeeff'), { name: 'AES-CTR' }, true, ['encrypt']), kwKey, { name: 'AES-KW' });
               out.push(hex(wrapped));
               out.push(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID()) ? 'uuid-ok' : 'uuid-bad');
               console.log('KAT ' + out.join('|'));
             } catch (e) { console.log('KAT-ERR ' + e.name + ': ' + e.message); }
           })();"#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("KAT"))),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let line = f
        .host
        .borrow()
        .logs()
        .into_iter()
        .find(|l| l.starts_with("KAT"))
        .unwrap_or_default();
    assert_eq!(
        line.replacen("KAT ", "KAT", 1),
        "KAT ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad|\
         5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843|true|\
         120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b|\
         58e2fccefa7e3061367f1d57a4e7455a|7649abac8119b246cee98e9b12e9197d|\
         874d6191b620e3261bef6864990db6ce|\
         1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5|uuid-ok"
            .replace(['\n', ' '], ""),
        "errors {:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A key that is not extractable gives its material to nobody: not through
/// the state behind its symbols, whatever is written there, nor through
/// builtins the page replaced. It works all the same, also when cloned.
#[test]
fn keys_that_are_not_extractable_stay_inside() {
    let mut f = fixture();
    f.reveal_state();
    f.run(
        "globalThis.seen = false; globalThis.out = [];
         const { apply } = Reflect, latin = String.fromCharCode, plain = 'SECRETSECRETSECR';
         const look = (v, depth = 0, all = new Set()) => {
           if (typeof v === 'string') { if (v.includes('SECRETSE') || v.includes('U0VDUkVU')) seen = true; return; }
           if (v === null || typeof v !== 'object' || all.has(v) || depth > 5) return;
           all.add(v);
           if (v instanceof ArrayBuffer) return look(new Uint8Array(v), depth, all);
           if (v instanceof Uint8Array) { let s = ''; for (const b of v) s += latin(b); return look(s); }
           for (const k of [...Reflect.ownKeys(v), ...hidden(v)]) look(v[k], depth + 1, all);
         };
         const k_usages = k => { k.usages = ['encrypt', 'decrypt']; k.algorithm = { name: 'AES-CTR' }; };
         (async () => {
           const S = crypto.subtle, enc = s => new TextEncoder().encode(s);
           const wrapping = await S.importKey('raw', new Uint8Array(16), 'AES-KW', true, ['wrapKey', 'unwrapKey']);
           const open = await S.importKey('raw', enc(plain), 'AES-CBC', true, ['encrypt']);
           const wrapped = await S.wrapKey('raw', open, wrapping, 'AES-KW');
           const base = await S.importKey('raw', enc('password'), 'PBKDF2', false, ['deriveKey']);
           for (const [o, names] of [[Uint8Array.prototype, ['slice', 'set', 'subarray']], [Array.prototype, ['map', 'push', 'includes', 'slice']], [String.prototype, ['replace', 'charCodeAt', 'slice']], [S.constructor.prototype, ['importKey']]])
             for (const k of names) { const g = o[k]; o[k] = function (...a) { const r = apply(g, this, a); look(this); look(a); look(r); return r; }; }
           const key = await S.unwrapKey('raw', wrapped, wrapping, 'AES-KW', 'AES-CBC', false, ['encrypt']);
           look(key);
           out.push(seen, key.extractable, '_derive' in S);
           const copy = structuredClone(key);
           for (const k of [key, copy]) {
             k.algorithm;
             for (const s of hidden(k)) { k[s].extractable = true; k[s].type = 'public'; k[s].algorithm.name = 'HMAC'; }
             for (const format of ['raw', 'jwk']) out.push(await S.exportKey(format, k).then(v => (look(v), 'exported'), e => e.name));
             for (const s of hidden(k)) k[s].algorithm.name = 'AES-CBC';
             const iv = new Uint8Array(16);
             const [a, b] = [await S.encrypt({ name: 'AES-CBC', iv }, k, iv), await S.encrypt({ name: 'AES-CBC', iv }, open, iv)];
             out.push(String(new Uint8Array(a)) === String(new Uint8Array(b)));
           }
           out.push(copy.extractable, copy.type, seen);
           // The usages and the algorithm of what the key is for are native.
           for (const s of hidden(key)) { k_usages(key[s]); k_usages(copy[s]); }
           const zero = new Uint8Array(16);
           for (const k of [key, copy]) out.push(k.usages.join('+'), await S.decrypt({ name: 'AES-CBC', iv: zero }, k, zero).catch(e => e.name), await S.encrypt({ name: 'AES-CTR', counter: zero, length: 64 }, k, zero).catch(e => e.name));
           out.push(await S.deriveBits({ name: 'PBKDF2', hash: 'SHA-256', salt: zero, iterations: 1 }, base, 128).catch(e => e.name));
           const pair = await S.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
           out.push(pair.publicKey.extractable, pair.privateKey.extractable, await S.exportKey('pkcs8', pair.privateKey).catch(e => e.name));
           const derived = await S.deriveKey({ name: 'PBKDF2', hash: 'SHA-256', salt: enc('salt'), iterations: 1 }, base, { name: 'AES-GCM', length: 128 }, false, ['encrypt']);
           out.push(derived.type, await S.importKey('raw', 'not bytes', 'AES-CBC', true, ['encrypt']).catch(e => e.name));
         })().catch(e => out.push(String(e), e.stack)).then(() => console.log('done'));",
    );
    f.pump_until(Duration::from_secs(60), |f| {
        f.host.borrow().logs().last().is_some_and(|l| l == "done")
    });
    assert_eq!(
        f.eval("out.join()"),
        "false,false,false,\
         InvalidAccessError,InvalidAccessError,true,\
         InvalidAccessError,InvalidAccessError,true,\
         false,secret,false,\
         encrypt,InvalidAccessError,InvalidAccessError,\
         encrypt,InvalidAccessError,InvalidAccessError,InvalidAccessError,\
         true,false,InvalidAccessError,secret,TypeError"
    );
}

/// `crypto.subtle.digest` accepts every BufferSource (ArrayBuffer, typed
/// arrays with byte offsets, DataView), as WebIDL's BufferSource requires.
#[test]
fn web_crypto_digest_accepts_buffer_sources() {
    let mut f = fixture();
    f.run(
        r#"const hex = u8 => [...new Uint8Array(u8)].map(x => x.toString(16).padStart(2, '0')).join('');
           const enc = s => new Uint8Array([...s].map(c => c.charCodeAt(0)));
           const abc = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad';
           const backing = new Uint8Array(8);
           backing.set(enc('abc'), 2);
           const even = new Uint8Array([0x62, 0x61, 0x63, 0x00]);
           (async () => {
             const out = [];
             try {
               out.push('ab=' + (hex(await crypto.subtle.digest('SHA-256', enc('abc').buffer)) === abc));
               out.push('view=' + (hex(await crypto.subtle.digest('SHA-256', enc('abc'))) === abc));
               out.push('offset=' + (hex(await crypto.subtle.digest('SHA-256', backing.subarray(2, 5))) === abc));
               out.push('dv=' + (hex(await crypto.subtle.digest('SHA-256', new DataView(backing.buffer, 2, 3))) === abc));
               out.push('u16=' + (hex(await crypto.subtle.digest('SHA-256', new Uint16Array(even.buffer))) === hex(await crypto.subtle.digest('SHA-256', even))));
               try { await crypto.subtle.digest('SHA-256', {}); out.push('bad=none'); }
               catch (e) { out.push('bad=' + e.name); }
               console.log('BS ' + out.join('|'));
             } catch (e) { console.log('BS-ERR ' + e.name + ': ' + e.message); }
           })();"#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("BS"))),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let line = f
        .host
        .borrow()
        .logs()
        .into_iter()
        .find(|l| l.starts_with("BS"))
        .unwrap_or_default();
    assert_eq!(
        line,
        "BS ab=true|view=true|offset=true|dv=true|u16=true|bad=TypeError",
        "errors {:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A same-origin child frame is a separate realm: its ArrayBuffer is not an
/// `instanceof` the parent's, but WebCrypto must still take it.
#[test]
fn web_crypto_digest_accepts_cross_realm_array_buffer() {
    use lumen_common::Url;
    use lumen_common::script::FrameInfo;
    let parent_doc = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("iframe", &[("id", "f"), ("src", "child.html")])
        .close()
        .close()
        .finish();
    let child_doc = lumen_common::fakes::DocBuilder::new("https://example.com/child.html")
        .open("html", &[])
        .open("body", &[])
        .text("child")
        .close()
        .close()
        .finish();
    let mut f = fixture_with(
        &lumen_script::ScriptEngine::new(),
        parent_doc,
        lumen_common::fakes::MapFetcher::new(),
    );
    let iframe = f.host.borrow().doc.element_by_id("f").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: String::new(),
        url: Url::parse("https://example.com/child.html").unwrap(),
        origin: "https://example.com".to_owned(),
        same_origin: true,
        loaded: true,
        context: None,
    });
    let child_host = Rc::new(RefCell::new(TestHost::new(child_doc)));
    let mut child = f
        .ctx
        .child_realms()
        .and_then(|r| r.create(iframe, "", child_host, &f.services))
        .expect("same-runtime child realm");
    let child_url = Url::parse("https://example.com/child.html").unwrap();
    child.run_classic("var __childBuffer = 1", &child_url, None);
    f.run(
        r#"const hex = u8 => [...new Uint8Array(u8)].map(x => x.toString(16).padStart(2, '0')).join('');
           (async () => {
             try {
               const frame = document.getElementById('f').contentWindow;
               const CrossArrayBuffer = frame.eval('ArrayBuffer');
               const ab = new CrossArrayBuffer(3);
               new Uint8Array(ab).set([0x61, 0x62, 0x63]);
               const own = ab instanceof ArrayBuffer;
               const out = hex(await crypto.subtle.digest('SHA-256', ab));
               console.log('XBS own=' + own + ' ok=' + (out === 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'));
             } catch (e) { console.log('XBS-ERR ' + e.name + ': ' + e.message); }
           })();"#,
    );
    assert!(
        f.pump_until(Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("XBS"))),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let line = f
        .host
        .borrow()
        .logs()
        .into_iter()
        .find(|l| l.starts_with("XBS"))
        .unwrap_or_default();
    assert_eq!(line, "XBS own=false ok=true", "errors {:?}", f.errors());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// (A page could end its engine with one.)
#[test]
fn keys_without_a_curve_are_refused() {
    let mut f = fixture();
    f.run(
        "const der = new Uint8Array([0x30, 5, 0x30, 0, 3, 1, 0]);
         crypto.subtle.importKey('spki', der, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']).then(() => console.log('a key'), e => console.log(e.name));",
    );
    f.pump_until(Duration::from_secs(15), |f| {
        !f.host.borrow().logs().is_empty()
    });
    assert_eq!(f.host.borrow().logs(), ["DataError"]);
}

/// Asymmetric WebCrypto: fixed P-256/RSA PEM key pairs (OpenSSL), a known
/// ECDSA raw r||s signature, a known PKCS#1 v1.5 signature, an OAEP
/// ciphertext, plus generate/roundtrip/JWK/raw checks.
#[test]
fn web_crypto_asymmetric_keys() {
    let engine = lumen_script::ScriptEngine::with_limits(lumen_script::ScriptLimits {
        max_stack: 512 << 10,
        ..lumen_script::ScriptLimits::default()
    });
    let mut f = fixture_with(&engine, doc(), lumen_common::fakes::MapFetcher::new());
    f.run(
        r#"const pem = s => {
             const b = s.replace(/-----[^-]+-----/g, '').replace(/\s+/g, '');
             const bin = atob(b);
             return new Uint8Array([...bin].map(c => c.charCodeAt(0)));
           };
           const hexb = s => new Uint8Array(s.match(/../g).map(h => parseInt(h, 16)));
           const hex = u8 => [...new Uint8Array(u8)].map(x => x.toString(16).padStart(2, '0')).join('');
           const msg = new Uint8Array([...'hello world'].map(c => c.charCodeAt(0)));
           const EC_SPKI = 'MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEh7VGmoeMO8FoBT+m1hu2v8Y/0jT9qbwYQzwOijPeNHd1zvHt6hJjChHVQ6eB7j70UHbDrphwP6A+REiP0+suYw==';
           const EC_PK8 = 'MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgF0W0tMYYfABzW6X7SAkqtBei+JewxS1V1ES91H5ZN2WhRANCAASHtUaah4w7wWgFP6bWG7a/xj/SNP2pvBhDPA6KM940d3XO8e3qEmMKEdVDp4HuPvRQdsOumHA/oD5ESI/T6y5j';
           const EC_SIG = 'd5dc25d2283a13bbcde1aa8759c4e8b15e75beb9c7cc2398f44f48606a2a79396cf13afdac465d4d4280f5c032ae37d20191d06db58b55ead960ee1a4486683c';
           const RSA_SPKI = 'MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA1rAsuzzPze33RKUaQLJCtVYVt2n85FqCz4rmrhf89XQ/VeJ9gI0GKiGqirZnP35nigIUsU19HF+txPDyq+ToGLclNcNn9qx5+EyfhMimF7tfdHYKgzhVHNT09py5XRRYaxQ8nC0lWTcgmx3NtibODES2RBo0dvPTYS2QMdGKx8gsugxwi7Ojh7kJqMy3IgHP/mzaOsTouU57BECuGq1U7ECKV/R6dW6+y9bHI4BUIYvvHhFTLYAY30enDbI6k32dC8HJmW1I4ZFOixuADmqN1HCdeF2NxAK6Ze/fvdSyvpO/KLkhb++ku9LgVk2zK3kGKX8SbdfEXnGr1NbgNzORhQIDAQAB';
           const RSA_PK8 = 'MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDWsCy7PM/N7fdEpRpAskK1VhW3afzkWoLPiuauF/z1dD9V4n2AjQYqIaqKtmc/fmeKAhSxTX0cX63E8PKr5OgYtyU1w2f2rHn4TJ+EyKYXu190dgqDOFUc1PT2nLldFFhrFDycLSVZNyCbHc22Js4MRLZEGjR289NhLZAx0YrHyCy6DHCLs6OHuQmozLciAc/+bNo6xOi5TnsEQK4arVTsQIpX9Hp1br7L1scjgFQhi+8eEVMtgBjfR6cNsjqTfZ0LwcmZbUjhkU6LG4AOao3UcJ14XY3EArpl79+91LK+k78ouSFv76S70uBWTbMreQYpfxJt18RecavU1uA3M5GFAgMBAAECggEAA+h3F/12ZvBDBQvgW3cjQbvMb2dNhDallPOZWWf0Yd94265gzHtEtnWgbh/95yj854U8LTIU6fRP7HraYAittO14ju78sH/ZRIzYholEhMATb8JKVLMs0XaK8wZNVYVuSpy2sb0cpfAb9tbnDL7OF2kUzE6Rz+yGV4mFy3JeDV7t6JcQWlfJchVB/U1394KD6EgM7dmAEKr2XCg1AFzxyR5yzGC7/gmaBAmC2cm3RAeK7lNZeLianNNd7QrZrYz0gteHIj6cXnN9iFlgK18bff0rNtnUMsaUGYY7AujId6Y8icYAeBXz/U5ulJ+APLzvSG3TdW33Ww5TpzEUrpiDzQKBgQD/PDGnrAg3hSZjoD5wOAxLm4uDdoikLp6ONep5TqXNMGvexyNKkTbRxKgE/sPtzXhWq7K46UkHKDD+guyj37AFY2mvBLlzLhmStqeqX4RRrD/vcguvS4Pu4gg94Z5hM2GjpIx+ill2Y7mQsp9t/TlxFeWgKFH09bxy/0iYn/ZmcwKBgQDXVN/yannl7BrlAE2hC1S0EVjRUOk92oHIg/f4KWKybCthW0VpqfA+N/63Iq7ejPuSCZeC3I3nkHe0QaV1/9hO9PFSout+x+Ir4LQZVO3GVEC65UOyIux5hYz2YHDRxddMOZjzIgJQ1i85GJy0SNHsw4kpeO6S5CmW7QCuO1qyJwKBgHb4Q9z4H0xh0CcYBoKgXXrQohNBKSf+YwG+t/CbbEVckKti/1w+m+LjW74YUpOB9tnPZpsygkvHvC6mME+icJXSZOyjsx2xG1J7uWN86lx3gcXGzxOCi5jJ2zWc+QotvRFeHe7N5i19Bn4gBJhsNF416rbglHMuKA0iWWBrD5tpAoGACBlgJv0MQrKjvFNLmDAV6oPwhEb3zuTGFuWn0QS1eqKI6yuEq9nBeIWgpgC+9Q32dGK5+SkUiU4swnHpqEuMNkQOQ55vHyCjiCT2gTFplBkdKipvZmbb4CI+0BGGjM1VML/F2fdAgQvdUNd1JW7Lvo0IPrAWwR2l1tBpQyRmX+cCgYEA00JzagxGruPjRvt+IUruwUtCREQnP0ZMCpngrbOgTLsRkeFM2+ter75Hx6KCTpgSVtG8o+FMP8neQIV2OkvifKmbA+jtNrt8jf79ldqX1qblNMSHx+iHpS8Ee2cGhMM3P2X6276VQkVvBDherSterU1recQQfxGLP0hgtpkIR9w=';
           const RSA_SIG = '5c6fc2ef669274a8c5c7adce122af92bd0e5769e7f71dabea1d25616b94f45e4d606247a9b4c9b519761e0d16cc5a50391554bbb6d1e40bf2c452b5f6af0be87ac47a9aa633440a73ebc88b4eab23a79c12a14edbf51aaffbd55f21cef2be2be083da4be04e49bd8e79f758be1a50db09366ae234b983b3cdaca75af7d8cc314cbaa94b990c447b1a3974637a9b1fc2588014ae8a92f38411e4e8a5709646741426d34d4f7a66e4deaac8acd43d6d4b020311252477afeb640c288368047dfce993d46853bb6f5b72f1964d1491d6041174b5270329ba08d43dac9924bf72c405c1a2f7e4d95a6e9ded7ce4dd71dcb8af7b4ac531911e2edd5c0c0e1680b4c1b';
           const RSA_OAEP = '38e9c77b2036dab9355ede4d42c0f109ecdba7b055a8627a2a375e75dab8848d6534e06d551fcd633174ba8bdf9ce6ed01750f1ac63ed0e04c4517e5b8657b97b052b33993b349ebe1f1c24cf23e7a95bdac9ceb1f0437b8a32dca218fa31163a3a37e209bc59951020e93647335b5dcefc10bb6a279e2543d67b7a2720bad68acb2c9ffe0bb432d4511b2c0374dfc111b22e6afdda302b500d1f22251e847805bd47000bb4b576fb640440970d46f530e079aeb2565f5e9d5ad5146ecff9651d8f81ee0c53901b33f8a2fa33440230005aea85a6e9d719833fc07d5b0e0ae7972e0ff6810914ca200c5918a15b7ddef5c49189e6b5ec8488a5387da9da6d0ea';
           (async () => {
             const out = [];
             try {
               const ecPub = await crypto.subtle.importKey('spki', pem(EC_SPKI), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']);
               const ecPriv = await crypto.subtle.importKey('pkcs8', pem(EC_PK8), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign']);
               out.push('ecsig=' + await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ecPub, hexb(EC_SIG), msg));
               const s2 = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, ecPriv, msg);
               out.push('ecround=' + await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ecPub, s2, msg));
               out.push('ecraw=' + (new Uint8Array(await crypto.subtle.exportKey('raw', ecPub)).length === 65));
               const jwkPriv = await crypto.subtle.exportKey('jwk', ecPriv);
               const ecImported = await crypto.subtle.importKey('jwk', jwkPriv, { name: 'ECDSA', namedCurve: 'P-256' }, true, ['sign']);
               const s3 = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, ecImported, msg);
               out.push('ecjwk=' + await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ecPub, s3, msg));
               const a = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
               const b = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
               const z1 = await crypto.subtle.deriveBits({ name: 'ECDH', public: a.publicKey }, b.privateKey, 256);
               const z2 = await crypto.subtle.deriveBits({ name: 'ECDH', public: b.publicKey }, a.privateKey, 256);
               out.push('ecdh=' + (hex(z1) === hex(z2)) + ':' + hex(z1).length);
               const rsaPub = await crypto.subtle.importKey('spki', pem(RSA_SPKI), { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, true, ['verify']);
               const rsaPriv = await crypto.subtle.importKey('pkcs8', pem(RSA_PK8), { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, true, ['sign']);
               out.push('rsasig=' + await crypto.subtle.verify({ name: 'RSASSA-PKCS1-v1_5' }, rsaPub, hexb(RSA_SIG), msg));
               const rs2 = await crypto.subtle.sign({ name: 'RSASSA-PKCS1-v1_5' }, rsaPriv, msg);
               out.push('rsaround=' + await crypto.subtle.verify({ name: 'RSASSA-PKCS1-v1_5' }, rsaPub, rs2, msg));
               const pssPriv = await crypto.subtle.importKey('pkcs8', pem(RSA_PK8), { name: 'RSA-PSS', hash: 'SHA-256' }, true, ['sign']);
               const pssPub = await crypto.subtle.importKey('spki', pem(RSA_SPKI), { name: 'RSA-PSS', hash: 'SHA-256' }, true, ['verify']);
               const ps = await crypto.subtle.sign({ name: 'RSA-PSS', saltLength: 32 }, pssPriv, msg);
               out.push('pss=' + await crypto.subtle.verify({ name: 'RSA-PSS', saltLength: 32 }, pssPub, ps, msg));
               const oaepPriv = await crypto.subtle.importKey('pkcs8', pem(RSA_PK8), { name: 'RSA-OAEP', hash: 'SHA-256' }, true, ['decrypt']);
               const dec = new Uint8Array(await crypto.subtle.decrypt({ name: 'RSA-OAEP' }, oaepPriv, hexb(RSA_OAEP)));
               out.push('oaep=' + (hex(dec) === hex(msg)));
               const g = await crypto.subtle.generateKey({ name: 'RSA-OAEP', modulusLength: 1024, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['encrypt', 'decrypt']);
               const ct = await crypto.subtle.encrypt({ name: 'RSA-OAEP' }, g.publicKey, msg);
               const pt = new Uint8Array(await crypto.subtle.decrypt({ name: 'RSA-OAEP' }, g.privateKey, ct));
               out.push('rsagen=' + (hex(pt) === hex(msg)));
               const jwk = await crypto.subtle.exportKey('jwk', rsaPriv);
               const rj = await crypto.subtle.importKey('jwk', jwk, { name: 'RSASSA-PKCS1-v1_5', hash: 'SHA-256' }, true, ['sign']);
               const rs3 = await crypto.subtle.sign({ name: 'RSASSA-PKCS1-v1_5' }, rj, msg);
               out.push('rsajwk=' + await crypto.subtle.verify({ name: 'RSASSA-PKCS1-v1_5' }, rsaPub, rs3, msg));
               console.log('ASYM ' + out.join('|'));
             } catch (e) { console.log('ASYM-ERR ' + e.name + ': ' + e.message + ' after ' + out.join('|')); }
           })();"#,
    );
    assert!(
        f.pump_until(Duration::from_secs(15), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("ASYM"))),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let line = f
        .host
        .borrow()
        .logs()
        .into_iter()
        .find(|l| l.starts_with("ASYM"))
        .unwrap_or_default();
    assert_eq!(
        line,
        "ASYM ecsig=true|ecround=true|ecraw=true|ecjwk=true|ecdh=true:64|rsasig=true|rsaround=true|pss=true|oaep=true|rsagen=true|rsajwk=true",
        "errors {:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// TreeWalker/NodeIterator follow DOM §6: REJECT prunes a subtree for the
/// walker but not for the iterator, SKIP descends; the iterator starts
/// before its root; both are real interfaces.
#[test]
fn tree_walker_and_node_iterator_semantics() {
    let mut f = fixture();
    f.run(
        r#"const body = document.body;
           const names = list => list.map(n => n.nodeName).join(',');
           const reject = { acceptNode: n => n.id === 'a' ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT };
           const w = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, reject);
           const seen = []; for (let n = w.nextNode(); n; n = w.nextNode()) seen.push(n);
           console.log(names(seen));
           const it = document.createNodeIterator(body, NodeFilter.SHOW_ELEMENT, reject);
           const all = []; for (let n = it.nextNode(); n; n = it.nextNode()) all.push(n);
           console.log(names(all));
           const skip = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, n => n.id === 'a' ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_ACCEPT);
           console.log(skip.firstChild().id + '|' + skip.nextSibling().id + '|' + (skip.parentNode() === body));
           console.log((w instanceof TreeWalker) + '|' + (it instanceof NodeIterator) + '|' + (typeof TreeWalker));
           const back = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT);
           back.currentNode = document.getElementById('c');
           console.log(back.previousNode().id + '|' + back.previousNode().id);
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "SPAN",
            "BODY,P,SPAN",
            "b|c|true",
            "true|true|function",
            "b|a"
        ],
        "{:?}",
        f.errors()
    );
}

/// `Intl.*Format#format` is a bound getter (pages pass it unbound), and
/// errors accept any `stack` value as V8 does.
#[test]
fn intl_format_is_bound_and_error_stack_is_assignable() {
    let mut f = fixture();
    f.run(
        r#"const fmt = new Intl.NumberFormat('en-US').format;
           const dfmt = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', year: 'numeric' }).format;
           console.log(fmt(1234.5) + '|' + dfmt(0) + '|' + [1, 22].map(new Intl.NumberFormat('en-US').format).join(';'));
           const e = new Error('x'); e.stack = ['frame']; console.log(Array.isArray(e.stack));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["1,234.5|1970|1;22", "true"],
        "{:?}",
        f.errors()
    );
}

/// User timing: marks/measures are recorded, ordered and cleared; the
/// window singletons are instances of their interface objects.
#[test]
fn performance_timeline_and_singleton_interfaces() {
    let mut f = fixture();
    f.run(
        r#"const a = performance.mark('a', { startTime: 10, detail: { k: 1 } });
           performance.mark('b', { startTime: 25 });
           const m = performance.measure('ab', 'a', 'b');
           const o = performance.measure('opt', { start: 5, duration: 3 });
           console.log([a instanceof PerformanceMark, a.detail.k, m.duration, m.startTime, o.duration,
             performance.getEntriesByType('mark').map(e => e.name).join(),
             performance.getEntries().map(e => e.name).join(),
             performance.getEntriesByName('ab', 'measure').length].join('|'));
           performance.clearMarks('a');
           let err = '';
           try { performance.measure('x', 'a'); } catch (e) { err = e.name; }
           console.log(performance.getEntriesByType('mark').length + '|' + err);
           console.log([navigator instanceof Navigator, performance instanceof Performance,
             screen instanceof Screen, crypto instanceof Crypto,
             document.implementation instanceof DOMImplementation,
             Object.prototype.toString.call(navigator)].join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "true|1|15|10|3|a,b|https://example.com/page.html,visible,opt,a,ab,b|1",
            "1|SyntaxError",
            "true|true|true|true|true|[object Navigator]"
        ],
        "{:?}",
        f.errors()
    );
}

/// Permission queries answer, requests are denied, scheduling runs tasks.
#[test]
fn permissions_notifications_and_scheduler() {
    let mut f = fixture();
    f.run(
        r#"navigator.permissions.query({ name: 'notifications' }).then(s => console.log('perm ' + s.state));
           Notification.requestPermission().then(r => console.log('notify ' + r + ' ' + Notification.permission));
           scheduler.postTask(() => 7, { priority: 'background' }).then(v => console.log('task ' + v));
           const tc = new TaskController({ priority: 'background' });
           console.log(tc.signal.priority + ' ' + (tc.signal instanceof AbortSignal));
           navigator.mediaDevices.getUserMedia({ video: true }).catch(e => console.log('media ' + e.name));
           const pt = new DOMPoint(1, 2).matrixTransform(new DOMMatrix([2, 0, 0, 2, 10, 0]));
           console.log(pt.x + ',' + pt.y + ' ' + DOMQuad.fromRect({ x: 1, y: 2, width: 3, height: 4 }).getBounds().right);
        "#,
    );
    f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() >= 6
    });
    let logs = f.host.borrow().logs();
    for want in [
        "background true",
        "12,4 4",
        "perm prompt",
        // No prompt in the fixture: settled like a dismissed prompt; the
        // default engine reports no capture devices (Chrome on a machine
        // without a camera: NotFoundError before any prompt).
        "notify default default",
        "media NotFoundError",
        "task 7",
    ] {
        assert!(
            logs.iter().any(|l| l == want),
            "missing {want}: {logs:?} {:?}",
            f.errors()
        );
    }
}

/// jQuery 1.x reads `el.attributes[name]`; loggers wrap methods on
/// `Object.create(console)` without replacing the real console's.
#[test]
fn named_attribute_access_and_console_as_prototype() {
    let mut f = fixture();
    f.run(
        r#"const d = document.createElement('div'); d.setAttribute('onfocusin', 't'); d.id = 'q';
           console.log(String(d.attributes.onfocusin.expando === false) + ' ' + d.attributes.id.value + ' ' + Object.keys(d.attributes).join());
           const x = Object.create(console); let n = 0; const orig = x.log;
           x.log = function () { if (++n > 5) throw new Error('loop'); return orig.apply(this, arguments); };
           x.log('wrapped'); console.log('plain ' + n + ' ' + (console.log === orig));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["false q 0,1", "wrapped", "plain 1 true"],
        "{:?}",
        f.errors()
    );
}

/// `el.attributes` is one live map per element, not an Array, with no own
/// `length`, and its Attr nodes keep their identity (as in Chrome).
#[test]
fn attributes_map_is_live_and_stable() {
    let mut f = fixture();
    f.run(
        r#"const d = document.createElement('div'); const m = d.attributes; d.id = 'a';
           const first = m[0];
           d.setAttribute('title', 't');
           console.log([m === d.attributes, Array.isArray(m), Object.getOwnPropertyNames(m).join('|'), m.length,
             first === d.attributes[0], m.title.value, [...m].map(a => a.name).join()].join());
           d.removeAttribute('id');
           console.log([m.length, m[0].name, 'id' in m, m.item(1)].join());
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "true,false,0|1|id|title,2,true,t,id,title",
            "1,title,false,"
        ],
        "{:?}",
        f.errors()
    );
}

/// Samsung's resize nudge: `createEvent('UIEvents').initUIEvent('resize',
/// true, false, window, 0)` then `dispatchEvent`; the mouse and keyboard
/// initializers convert like WebIDL.
#[test]
fn legacy_event_initializers() {
    let mut f = fixture();
    f.run(
        r#"const e = document.createEvent('UIEvents'); e.initUIEvent('resize', true, false, window, 3);
           let seen = ''; window.addEventListener('resize', ev => { seen = [ev.type, ev.bubbles, ev.cancelable, ev.view === window, ev.detail].join(); });
           window.dispatchEvent(e);
           const m = document.createEvent('MouseEvents'); m.initMouseEvent('click', true, true, window, 1, 0, 0, 5, 6, true);
           const k = document.createEvent('KeyboardEvent'); k.initKeyboardEvent('keydown', true, true, window, 'a');
           console.log([seen, m.clientX, m.clientY, m.ctrlKey, m.shiftKey, m.button, m.relatedTarget, k.key, k.location].join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["resize,true,false,true,3|5|6|true|false|0||a|0"],
        "{:?}",
        f.errors()
    );
}

/// Fox News' ad proxy wraps the `innerHTML` setter and parses the markup
/// with `DOMParser` inside it: the parser's own writes must not reach the
/// page's accessor (Lumen recursed until the stack overflowed).
#[test]
fn dom_parser_does_not_call_a_wrapped_inner_html_setter() {
    let mut f = fixture();
    f.run(
        r#"const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML');
           let calls = 0;
           Object.defineProperty(Element.prototype, 'innerHTML', { configurable: true, get: desc.get, set(v) {
             calls++;
             const doc = new DOMParser().parseFromString('<p>' + v + '</p>', 'text/html');
             desc.set.call(this, doc.documentElement.innerHTML);
           } });
           const d = document.createElement('div'); d.innerHTML = 'x';
           const frag = document.createRange().createContextualFragment('<b>y</b>');
           console.log([calls, d.innerHTML, frag.firstChild.outerHTML].join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["1|<p>x</p>|<b>y</b>"],
        "{:?}",
        f.errors()
    );
}

/// Sky's GTM snippet: `j.setAttributeNode(d.createAttribute('data-ot-ignore'))`.
/// Detached Attr nodes hold their own value; attaching, replacing and
/// removing move them as in Chrome.
#[test]
fn attr_nodes_attach_and_detach() {
    let mut f = fixture();
    f.run(
        r#"const d = document.createElement('div'); const a = document.createAttribute('Data-X');
           const before = [a.name, a.ownerElement, a.value];
           a.value = 'v';
           console.log([...before, d.setAttributeNode(a), d.getAttribute('data-x'), a.ownerElement === d, d.getAttributeNode('data-x') === a, d.attributes[0] === a].join());
           const b = document.createAttribute('data-x'); b.value = 'w';
           const old = d.setAttributeNode(b);
           console.log([old === a, a.ownerElement, a.value, d.getAttribute('data-x')].join());
           let e; try { document.createElement('p').setAttributeNode(b); } catch (x) { e = x.name; }
           console.log([e, d.removeAttributeNode(b) === b, d.hasAttribute('data-x'), b.value, b.ownerElement].join());
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "data-x,,,,v,true,true,true",
            "true,,v,w",
            "InUseAttributeError,true,false,w,"
        ],
        "{:?}",
        f.errors()
    );
}

/// Web Audio with silent output: graphs build, time advances, sources end
/// on schedule, decoding yields buffers, offline rendering completes.
#[test]
fn web_audio_graph_runs_silently() {
    let mut f = fixture();
    f.run(
        r#"const ctx = new AudioContext();
           const gain = ctx.createGain(); gain.gain.setValueAtTime(0.5, 0).linearRampToValueAtTime(0.25, 1);
           const osc = ctx.createOscillator(); osc.type = 'square'; osc.frequency.value = 220;
           console.log([ctx.state, ctx.sampleRate, osc.connect(gain) === gain, gain.connect(ctx.destination) === ctx.destination,
             gain.gain.value, osc.type, ctx instanceof BaseAudioContext, ctx.renderQuantumSize].join());
           osc.onended = () => { console.log('ended ' + (ctx.currentTime > 0)); ctx.suspend().then(() => console.log('state ' + ctx.state)); };
           osc.start(); osc.stop(ctx.currentTime + 0.01);
           const an = ctx.createAnalyser(); const bins = new Uint8Array(an.frequencyBinCount); an.getByteFrequencyData(bins);
           console.log(an.fftSize + ' ' + bins.length + ' ' + bins[0]);
           const wav = new Uint8Array(44 + 9600); const dv = new DataView(wav.buffer);
           [...'RIFF'].forEach((c, i) => wav[i] = c.charCodeAt(0)); [...'WAVEfmt '].forEach((c, i) => wav[8 + i] = c.charCodeAt(0));
           dv.setUint32(16, 16, true); dv.setUint16(20, 1, true); dv.setUint16(22, 1, true); dv.setUint32(24, 48000, true); dv.setUint16(34, 16, true);
           [...'data'].forEach((c, i) => wav[36 + i] = c.charCodeAt(0)); dv.setUint32(40, 9600, true);
           ctx.decodeAudioData(wav.buffer).then(b => console.log('decoded ' + b.duration + ' ' + b.numberOfChannels));
           new OfflineAudioContext(2, 4800, 48000).startRendering().then(b => console.log('offline ' + b.length + ' ' + b.getChannelData(1)[7]));
        "#,
    );
    f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() >= 6
    });
    let logs = f.host.borrow().logs();
    for want in [
        "running,48000,true,true,1,square,true,128",
        "2048 1024 0",
        "decoded 0.1 1",
        "offline 4800 0",
        "state suspended",
        "ended true",
    ] {
        assert!(
            logs.iter().any(|l| l == want),
            "missing {want}: {logs:?} {:?}",
            f.errors()
        );
    }
}

/// Cache API (in memory) round-trips responses; `classList = …` forwards.
#[test]
fn cache_storage_and_class_list_assignment() {
    let mut f = fixture();
    f.run(
        r#"caches.open('v1').then(c => c.put('/a?x=1', new Response('hello', { headers: { 'x-k': 'v' } })).then(() => c))
             .then(c => Promise.all([c.match('/a?x=1'), c.match('/a', { ignoreSearch: true }), c.match('/b'), caches.has('v1'), caches.match('/a?x=1')]))
             .then(([a, b, none, has, any]) => Promise.all([a.text(), b.text(), any.text()]).then(t => console.log(t.join() + ' ' + (none === undefined) + ' ' + has + ' ' + a.headers.get('x-k'))))
             .catch(e => console.log('ERR ' + e));
           const s = document.createElement('span'); s.classList = 'a b'; console.log(s.className + ' ' + s.classList.length);
        "#,
    );
    f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() >= 2
    });
    assert_eq!(
        f.host.borrow().logs(),
        ["a b 2", "hello,hello,hello true true v"],
        "{:?}",
        f.errors()
    );
}

/// Reading only a clone (or one tee branch) must not wait for the other.
#[test]
fn reading_only_the_clone_completes() {
    let mut f = fixture();
    f.run(
        r#"new Response('abc').clone().text().then(t => console.log('clone ' + t));
           const [a] = new Response('xy').body.tee();
           new Response(a).text().then(t => console.log('branch ' + t));
        "#,
    );
    f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() >= 2
    });
    let mut logs = f.host.borrow().logs();
    logs.sort();
    assert_eq!(logs, ["branch xy", "clone abc"], "{:?}", f.errors());
}

/// `DOMParser` XML: the feed's own root, case-preserving names, entities,
/// CDATA, namespaces; malformed input gives a `<parsererror>` document.
#[test]
fn dom_parser_parses_xml_documents() {
    let mut f = fixture();
    f.run(
        r#"const xml = '<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><entry><title>A &amp; B</title><link rel="alternate" href="https://x/1"/><pubDate>Mon</pubDate></entry><entry><title><![CDATA[<b>C</b>]]></title></entry></feed>';
           const d = new DOMParser().parseFromString(xml, 'application/xml');
           const entries = [...d.documentElement.children];
           console.log([d.documentElement.nodeName, entries.length, entries[0].getElementsByTagName('title')[0].textContent,
             entries[0].getElementsByTagName('link')[0].getAttribute('href'),
             entries[0].getElementsByTagName('pubDate').length, entries[0].lastChild.tagName, entries[1].firstChild.textContent,
             d.querySelector('parsererror') === null].join('|'));
           const bad = new DOMParser().parseFromString('<a><b></a>', 'text/xml');
           console.log(bad.querySelector('parsererror') !== null);
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["feed|2|A & B|https://x/1|1|pubDate|<b>C</b>|true", "true"],
        "{:?}",
        f.errors()
    );
}

/// `implementation.createDocument` gives an empty XML document (no `<html>`
/// skeleton) whose `createElement` keeps the name's case: draw.io builds
/// its diagram models this way ("Not a diagram file" otherwise).
#[test]
fn create_document_makes_xml_documents() {
    let mut f = fixture();
    f.run(
        r#"const d = document.implementation.createDocument('', '', null);
           const before = [d.documentElement === null, d.childNodes.length, d.contentType].join(' ');
           const parsed = new DOMParser().parseFromString('<mxfile><diagram><mxGraphModel dx="1"/></diagram></mxfile>', 'text/xml');
           d.appendChild(d.importNode(parsed.documentElement.firstChild.firstChild, true));
           const m = d.createElement('mxCell');
           d.documentElement.appendChild(m);
           const r = document.implementation.createDocument(null, 'root', null);
           console.log([before, d.documentElement.nodeName, m.nodeName, parsed.contentType, r.documentElement.nodeName,
             document.createElement('DIV').nodeName, document.createElementNS(null, 'mxCell').nodeName].join('|'));
           // Nodes know their document, attached or not; `ownerDocument.createElement`
           // then makes more XML elements (draw.io's file data).
           const loose = d.createElement('diagram');
           const moved = d.createElement('x');
           document.body.appendChild(moved);
           console.log([m.ownerDocument === d, loose.ownerDocument === d, loose.cloneNode(true).ownerDocument === d,
             parsed.documentElement.firstChild.ownerDocument === parsed, moved.ownerDocument === document,
             document.createElement('p').ownerDocument === document, document.importNode(loose, true).ownerDocument === document,
             loose.ownerDocument.createElement('mxfile').nodeName].join(' '));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "true 0 application/xml|mxGraphModel|mxCell|text/xml|root|DIV|mxCell",
            "true true true true true true true mxfile"
        ],
        "{:?}",
        f.errors()
    );
}

/// A deleted window member stays gone (Discord deletes `sessionStorage`)
/// instead of recursing through the lazy loader.
#[test]
fn deleted_lazy_global_reads_undefined() {
    let mut f = fixture();
    f.run(
        r#"sessionStorage.setItem('a', '1');
           console.log(String(delete window.sessionStorage) + ' ' + typeof window.sessionStorage + ' ' + typeof localStorage);
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["true undefined object"],
        "{:?}",
        f.errors()
    );
}

/// `document.<form name>` reaches the form; own and prototype properties
/// still win.
#[test]
fn document_named_properties() {
    let mut f = fixture();
    f.run(
        r#"document.body.innerHTML = '<form name="fmHF" id="f1"><input name="q" value="7"></form><div id="box"></div><div id="title"></div>';
           console.log([document.fmHF.id, document.fmHF.q.value, 'fmHF' in document,
                        typeof document.title, typeof document.nothingHere].join(' '));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["f1 7 true string undefined"],
        "{:?}",
        f.errors()
    );
}

/// Elements with an `id` are reachable as bare globals in later scripts
/// (hackertyper's `speed_range`); real globals win and assignment
/// replaces the element binding; undeclared names still throw.
#[test]
fn window_named_elements() {
    let mut f = fixture();
    f.run(r#"document.body.innerHTML = '<input id="speed_range" value="3"><div id="location"></div><img name="logo">';"#);
    f.run(
        r#"let out = [speed_range.value, typeof window.speed_range, typeof location.href, logo.localName];
           speed_range = 5; out.push(speed_range);
           try { notDeclaredAnywhere; } catch (e) { out.push(e.name); }
           console.log(out.join(' '));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["3 object string img 5 ReferenceError"],
        "{:?}",
        f.errors()
    );
}

/// Inline style values read back serialized like Chrome (`.55` → `0.55`);
/// `performance.measure` treats an empty options object as no start.
#[test]
fn inline_style_numbers_and_empty_measure_options() {
    let mut f = fixture();
    f.run(
        r#"const d = document.createElement('div');
           d.innerHTML = '<a style="top:1px;float:left;opacity:.55;transform:translate(-.5em,0)">a</a>';
           const a = d.firstChild;
           a.style.marginTop = '.5px';
           performance.mark('x');
           const m = performance.measure('m', {}, 'x');
           console.log([a.style.opacity, a.style.cssFloat, a.style.transform, a.style.marginTop, m.name].join(' '));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["0.55 left translate(-0.5em, 0px) 0.5px m"],
        "{:?}",
        f.errors()
    );
}

/// `structuredClone` copies DataViews; a failing transform (bad gzip)
/// rejects the reader instead of hanging it, with no unhandled rejection.
#[test]
fn dataview_clone_and_failed_decompression_rejects() {
    let mut f = fixture();
    f.run(
        r#"const dv = structuredClone(new DataView(new Uint8Array([1, 2, 3]).buffer, 1, 2));
           console.log(dv.constructor.name + ' ' + dv.byteLength + ' ' + dv.getUint8(0));
           new Response(new Blob([new Uint8Array(12)]).stream().pipeThrough(new DecompressionStream('gzip')))
             .arrayBuffer().then(() => console.log('resolved'), e => console.log('rejected ' + e.name));
        "#,
    );
    f.pump_until(std::time::Duration::from_secs(3), |f| {
        f.host.borrow().logs().len() >= 2
    });
    assert_eq!(
        f.host.borrow().logs(),
        ["DataView 2 2", "rejected TypeError"]
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `performance.now()` advances inside a timer callback (busy-wait loops,
/// schedulers' yield deadlines).
#[test]
fn performance_now_advances_within_a_task() {
    let mut f = fixture();
    f.run(
        r#"setTimeout(() => {
             const t = performance.now(); let n = 0;
             while (performance.now() - t < 2 && n < 5e6) n++;
             console.log(n < 5e6 ? 'advanced' : 'frozen');
           }, 0);
        "#,
    );
    f.pump_until(Duration::from_secs(5), |f| {
        !f.host.borrow().logs().is_empty()
    });
    assert_eq!(f.host.borrow().logs(), ["advanced"], "{:?}", f.errors());
}

/// Inline style lists: a repeated property keeps the last value in the
/// last position; many custom properties set one by one all stay.
#[test]
fn inline_style_declarations_dedupe_and_accumulate() {
    let mut f = fixture();
    f.run(
        r#"const el = document.createElement('div');
           el.style.cssText = 'color: red; width: 1px; color: blue';
           console.log(el.style.length + ' ' + el.style.item(1) + ' ' + el.style.getPropertyValue('color'));
           for (let i = 0; i < 2000; i++) el.style.setProperty('--v' + i, String(i));
           el.style.setProperty('--v5', 'x');
           console.log(el.style.length + ' ' + el.style.getPropertyValue('--v1999') + ' ' + el.style.getPropertyValue('--v5'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["2 color blue", "2002 1999 x"],
        "{:?}",
        f.errors()
    );
}

/// URLSearchParams iteration follows the live list (core-js's native-URL
/// check deletes during `forEach` and replaces `URL`, dropping
/// `URL.canParse`, unless the deleted pair is skipped); `checkVisibility`
/// is a method on every element.
#[test]
fn url_search_params_iterate_live() {
    let mut f = fixture();
    f.run(
        r#"const p = new URL('b?a=1&b=2&c=3', 'https://a').searchParams;
           let seen = '';
           p.forEach((v, k) => { p.delete('b'); seen += k + v; });
           const q = new URLSearchParams('x=1&y=2&z=3');
           const keys = [];
           for (const [k] of q) { keys.push(k); if (k === 'x') q.delete('y'); }
           const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
           console.log([seen, keys.join(''), typeof Element.prototype.checkVisibility, svg.checkVisibility()].join(' '));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["a1c3 xz function false"],
        "{:?}",
        f.errors()
    );
}

/// core-js's native checks pass, so it keeps the engine's functions:
/// `Object.assign` skips a key a getter made non-enumerable, `btoa()`
/// without an argument throws.
#[test]
fn core_js_native_checks_pass() {
    let mut f = fixture();
    f.run(
        r#"const dp = Object.defineProperty;
           const src = Object.assign(dp({}, 'a', { enumerable: true, get() { dp(this, 'b', { value: 3, enumerable: false }); } }), { b: 2 });
           const b = Object.assign({ b: 1 }, src).b;
           let thrown = '';
           try { btoa(); } catch (e) { thrown = e.constructor.name; }
           console.log(b + ' ' + thrown + ' ' + btoa(null));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["1 TypeError bnVsbA=="],
        "{:?}",
        f.errors()
    );
}

/// Specified colors and `url()`s in inline styles read back as Chrome
/// serializes them (hex and `hsl()` → `rgb()`/`rgba()`, quoted URLs).
#[test]
fn inline_style_colors_serialize_like_chrome() {
    let mut f = fixture();
    f.run(
        r#"const el = document.createElement('div');
           const out = [['color', '#1234'], ['border', '1px solid #abc'], ['color', 'hsla(120 100% 50% / .3)'],
             ['color', 'rgb(100% 0% 50%)'], ['color', 'RED'], ['background-image', "url('a.png')"],
             ['--x', '#fff']].map(([p, v]) => { el.style.setProperty(p, v); return el.style.getPropertyValue(p); });
           el.style.cssText = 'background: #ff000080';
           out.push(el.getAttribute('style'));
           console.log(out.join('|'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "rgba(17, 34, 51, 0.267)|1px solid rgb(170, 187, 204)|rgba(0, 255, 0, 0.3)|rgb(255, 0, 128)|red|url(\"a.png\")|#fff|background: rgba(255, 0, 0, 0.5);"
        ],
        "{:?}",
        f.errors()
    );
}

/// Inline and rule declaration blocks behave like Chrome's: setters expand
/// shorthands into longhands (replaced in place), serialization folds them
/// back, shorthand reads fold or give `''`, `var()` shorthands read back
/// verbatim, unknown properties are dropped. Expected strings recorded from
/// headless Chromium.
#[test]
fn cssom_blocks_expand_and_fold_like_chrome() {
    let mut f = fixture();
    f.run(
        r#"const el = document.createElement('div'), s = el.style, out = [];
           s.margin = '1px'; s.marginLeft = '2px'; out.push(el.getAttribute('style'));
           s.cssText = 'border: 1px solid red'; s.borderTopWidth = '2px'; out.push(s.cssText);
           out.push(s.length + ' ' + s.item(0) + ' ' + s.borderImage + ' ' + s.border + '/' + s.borderStyle);
           s.cssText = 'background: url(a.png) red'; out.push(s.backgroundRepeat + ' ' + s.background);
           s.cssText = 'margin: var(--m)'; out.push(s.marginTop + '|' + s.margin);
           s.cssText = 'margin: 1px 2px'; out.push(s.removeProperty('margin-top') + '|' + s.removeProperty('margin') + '|' + s.cssText);
           s.setProperty('padding', '1px', 'important'); out.push(s.getPropertyPriority('padding') + ' ' + s.cssText);
           s.cssText = 'foo: 1; -moz-thing: 2; width: 0; WIDTH: .5EM; flex: 1; transition: all 1s'; out.push(s.cssText);
           const st = document.createElement('style'); document.head.appendChild(st);
           st.sheet.insertRule('.a { margin: 0; margin-left: auto; font: bold 12px/1.5 Arial, sans-serif }');
           const r = st.sheet.cssRules[0]; out.push(r.cssText);
           r.style.setProperty('margin-left', '0'); out.push(r.style.cssText + ' ' + r.style.getPropertyValue('margin'));
           console.log(out.join('\n'));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [[
            "margin: 1px 1px 1px 2px;",
            "border-width: 2px 1px 1px; border-style: solid; border-color: red; border-image: none;",
            "17 border-top-width none /solid",
            "initial url(\"a.png\") red",
            "|var(--m)",
            "1px||",
            "important padding: 1px !important;",
            "width: 0.5em; flex: 1 1 0%; transition: 1s;",
            ".a { margin: 0px 0px 0px auto; font: bold 12px / 1.5 Arial, sans-serif; }",
            "margin: 0px; font: bold 12px / 1.5 Arial, sans-serif; 0px",
        ]
        .join("\n")],
        "{:?}",
        f.errors()
    );
}

/// Platform functions defined by the prelude/lazy chunks stringify as native
/// code (with the accessor `get`/`set` prefix), while page functions keep
/// their source; `Function.prototype.toString` itself looks native.
#[test]
fn platform_functions_stringify_as_native() {
    let mut f = fixture();
    f.run(
        r#"const d = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType');
           console.log(JSON.stringify([
             d.get.name,
             Function.prototype.toString.call(d.get),
             Function.prototype.toString.call(setTimeout),
             Function.prototype.toString.call(function named(){ return 1; }),
             Function.prototype.toString.call(Function.prototype.toString),
           ]));
           void document.body.style;
           const s = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'style');
           console.log(JSON.stringify([s.get.name, Function.prototype.toString.call(s.get), s.set.name]));"#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "[\"get nodeType\",\"function get nodeType() { [native code] }\",\"function setTimeout() { [native code] }\",\"function named(){ return 1; }\",\"function toString() { [native code] }\"]",
            "[\"get style\",\"function get style() { [native code] }\",\"set style\"]"
        ],
        "{:?}",
        f.errors()
    );
}

/// IndexedDB also works inside worker realms (its chunk builds its event
/// classes from the worker internals).
#[test]
fn worker_indexed_db_opens_and_stores() {
    let mut f = fixture();
    f.run(
        r#"const src = URL.createObjectURL(new Blob([`const req = indexedDB.open('wd', 1);
           req.onupgradeneeded = e => e.target.result.createObjectStore('s', { keyPath: 'id' });
           req.onsuccess = e => {
             const db = e.target.result;
             const tx = db.transaction('s', 'readwrite');
             tx.objectStore('s').put({ id: 1, v: 'ok' });
             tx.oncomplete = () => {
               const g = db.transaction('s').objectStore('s').get(1);
               g.onsuccess = () => postMessage('idb ' + g.result.v);
             };
           };
           req.onerror = () => postMessage('idb-error ' + req.error.name);`], { type: 'text/javascript' }));
           new Worker(src).onmessage = e => console.log(e.data);"#,
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "idb ok" || l.starts_with("idb-error"))
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert!(
        f.host.borrow().logs().iter().any(|l| l == "idb ok"),
        "{:?} {:?}",
        f.errors(),
        f.host.borrow().logs()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A Blob stored in worker-realm IndexedDB comes back as a real Blob.
#[test]
fn worker_indexed_db_blob_round_trip() {
    let mut f = fixture();
    f.run(
        r#"const src = URL.createObjectURL(new Blob([`const req = indexedDB.open('wb', 1);
           req.onupgradeneeded = e => e.target.result.createObjectStore('s', { keyPath: 'id' });
           req.onsuccess = e => {
             const db = e.target.result;
             const tx = db.transaction('s', 'readwrite');
             tx.objectStore('s').put({ id: 1, blob: new Blob(['hi'], { type: 'Text/Plain' }) });
             tx.oncomplete = () => {
               const g = db.transaction('s').objectStore('s').get(1);
               g.onsuccess = async () => {
                 const b = g.result.blob;
                 postMessage('wblob ' + (b instanceof Blob) + ' ' + b.size + ' ' + b.type + ' ' + (await b.text()) + ' ' + (await b.arrayBuffer()).byteLength);
               };
             };
           };
           req.onerror = () => postMessage('wblob-error ' + req.error.name);`], { type: 'text/javascript' }));
           new Worker(src).onmessage = e => console.log(e.data);"#,
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("wblob ") || l.starts_with("wblob-error"))
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert_eq!(
        f.host.borrow().logs(),
        ["wblob true 2 text/plain hi 2"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// ARIA attributes reflect as nullable strings (`ariaCurrent`, `role`);
/// assigning `null` removes the attribute.
#[test]
fn aria_attributes_reflect() {
    let mut f = fixture();
    f.run(
        r#"const a = document.createElement('a');
           const out = [a.ariaCurrent, a.role];
           a.ariaCurrent = 'true'; a.role = 'tab'; a.setAttribute('aria-colindextext', 'x');
           out.push(a.getAttribute('aria-current'), a.getAttribute('role'), a.ariaColIndexText);
           a.ariaCurrent = null;
           out.push(a.hasAttribute('aria-current'), Object.keys(Object.getOwnPropertyDescriptors(Element.prototype)).includes('ariaLabel'));
           console.log(JSON.stringify(out));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [r#"[null,null,"true","tab","x",false,true]"#]
    );
}

/// `draggable` is a boolean (links and images default to true) and a
/// script-made `DataTransfer` is read/write.
#[test]
fn draggable_and_script_data_transfer() {
    let mut f = fixture();
    f.run(
        r#"const a = document.createElement('a'), d = document.createElement('div'), img = document.createElement('img');
           a.href = '/x';
           const out = [a.draggable, d.draggable, img.draggable];
           d.draggable = true; a.draggable = false;
           out.push(d.getAttribute('draggable'), a.draggable);
           const dt = new DataTransfer(); dt.setData('text', 'hi'); dt.items.add('<b>x</b>', 'text/html');
           out.push(dt.getData('text/plain'), dt.types.join(), dt.items.length, dt.dropEffect, dt.effectAllowed);
           console.log(JSON.stringify(out));
        "#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [r#"[true,false,true,"true",false,"hi","text/plain,text/html",2,"none","none"]"#]
    );
}

/// `a.click()` on an `<a download>` saves same-origin, `blob:` and `data:`
/// targets (sanitized names) and follows cross-origin ones.
#[test]
fn download_links_clicked_by_script() {
    let mut f = fixture();
    f.run(
        r#"for (const [href, name] of [['data:text/plain,hi', 'a/b:c.txt'], ['/files/report.pdf', ''], ['https://other.example/x.zip', 'x.zip']]) {
             const a = document.createElement('a'); a.href = href; a.setAttribute('download', name); a.click();
           }"#,
    );
    let events = std::mem::take(&mut f.host.borrow_mut().events);
    let summary: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            lumen_common::msg::EngineEvent::Download(d) => {
                Some(format!("save {} as {}", d.url, d.filename))
            }
            lumen_common::msg::EngineEvent::OpenUrl { url, .. } => Some(format!("open {url}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        summary,
        [
            "save data:text/plain,hi as b_c.txt",
            "save https://example.com/files/report.pdf as report.pdf",
            "open https://other.example/x.zip",
        ]
    );
}

/// `crossOrigin` is an enumerated, nullable attribute: null without it,
/// `anonymous` for unknown values, and assigning null removes it.
#[test]
fn cross_origin_reflects_its_states() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "['img', 'video', 'script', 'link'].map(t => { \
               const e = document.createElement(t), out = [e.crossOrigin]; \
               for (const v of ['', 'USE-credentials', 'x', null]) { \
                 e.crossOrigin = v; out.push(e.crossOrigin, e.getAttribute('crossorigin')); } \
               return JSON.stringify(out); }).filter((v, i, a) => a.indexOf(v) === i).join()"
        ),
        r#"[null,"anonymous","","use-credentials","USE-credentials","anonymous","x",null,null]"#
    );
}

/// Scripts that replace `addEventListener` (consent managers do) see the
/// page's own calls, not those the engine makes for its objects.
#[test]
fn replaced_add_event_listener_sees_only_the_page() {
    let mut f = fixture();
    f.run(
        "var seen = []; const real = EventTarget.prototype.addEventListener;
         EventTarget.prototype.addEventListener = function (type, ...rest) { seen.push(type); return real.call(this, type, ...rest); };
         const c = new AbortController(); AbortSignal.any([c.signal]); new ReadableStream().pipeTo(new WritableStream(), { signal: c.signal });
         document.body.addEventListener('click', () => {});",
    );
    assert_eq!(f.eval("seen.join()"), "click");
}

/// Live lists follow the nodes (and classes, where they ask for them), and a
/// loop over one that writes attributes does not search the tree each time.
#[test]
fn live_lists_outlive_attribute_changes() {
    let mut f = fixture();
    f.run(
        "var t = document.createElement('table'); document.body.append(t);
         t.innerHTML = '<tfoot><tr id=c></tr></tfoot><tbody><tr id=b><td><table><tr id=x></tr></table></td><td></td></tr></tbody><thead><tr id=a></tr></thead>';
         const ids = l => [...l].map(e => e.id).join('');
         var out = [ids(t.rows), t.rows === t.rows, ids(t.tFoot.rows)];
         var b = t.rows[1], cells = b.cells, named = t.getElementsByClassName('n');
         out.push(cells.length, named.length);
         b.insertCell().className = 'n'; b.setAttribute('CLASS', 'n');
         out.push(cells.length, named.length, b.rowIndex);
         b.classList.remove('n'); t.tHead.remove();
         out.push(named.length, b.rowIndex, ids(t.rows));",
    );
    assert_eq!(f.eval("out.join()"), "abc,true,c,2,0,3,2,1,1,0,bc");
    f.run(
        "t.innerHTML = '<tbody>' + '<tr class=n><td></td></tr>'.repeat(1500) + '</tbody>';
         const time = l => {
           let best = 1e9;
           for (let i = 0; i < 3; i++) {
             const s = performance.now();
             for (const r of l) r.title = i;
             best = Math.min(best, performance.now() - s);
           }
           return best;
         };
         const plain = time([...t.rows]);
         var slower = Math.max(time(t.rows), time(named), time(t.tBodies[0].rows)) / plain;",
    );
    let slower: f64 = f.eval("String(slower)").parse().unwrap();
    assert!(slower < 12.0, "{slower}");
}

/// What leaves an observed tree is watched until the observers are told, also
/// what leaves it in turn; a task that takes thousands of nodes out does not
/// look through all of them at each change.
#[test]
fn observers_of_many_removed_nodes() {
    let mut f = fixture();
    f.run(
        "var box = document.createElement('div'), told = []; document.body.append(box);
         box.innerHTML = '<p><b><i></i></b></p><p id=q></p>';
         const p = box.firstChild, b = p.firstChild, i = b.firstChild;
         new MutationObserver(l => told.push(l.map(r => r.target.localName + ':' + (r.attributeName || r.addedNodes.length + '-' + r.removedNodes.length)).join()))
           .observe(box, { subtree: true, childList: true, attributes: true, attributeFilter: ['title'] });
         p.remove(); b.title = 1; b.lang = 1; b.remove(); i.title = 1; box.append(b); i.title = 2; b.remove();
         document.createElement('u').title = 1;",
    );
    f.run("i.title = 3;");
    assert_eq!(
        f.eval("told.join('|')"),
        "div:0-1,b:title,p:0-1,i:title,div:1-0,i:title,div:0-1"
    );
    f.run(
        "const time = n => { const s = performance.now();
           for (let k = 0; k < n; k++) { const e = document.createElement('p'); box.append(e); e.title = k; e.remove(); }
           return performance.now() - s; };
         time(300); var few = Math.min(time(300), time(300), time(300)), many = time(6000);",
    );
    // (Twenty times as many: with a search through all it was four hundred.)
    let times: f64 = f.eval("String(many / few)").parse().unwrap();
    assert!(times < 120.0, "{times}");
}

/// Pages have an observer for each of hundreds of buttons: a change asks only
/// those that watch its node or one around it.
#[test]
fn many_observers_on_nodes_of_their_own() {
    let mut f = fixture();
    f.run(
        "var told = [], box = document.createElement('div'); document.body.append(box);
         const a = document.createElement('a'), c = document.createElement('b'); box.append(a); a.append(c);
         const make = n => new MutationObserver(l => told.push(n + l.length));
         const one = make('one'), two = make('two');
         one.observe(a, { attributes: true }); one.observe(c, { attributes: true }); two.observe(box, { attributes: true, subtree: true });
         a.title = 1; c.title = 1; box.title = 1;",
    );
    // (Another `observe` of the same node replaces its options.)
    f.run("told.push('|'); two.observe(box, { attributes: true }); one.observe(a, { attributes: true, subtree: true }); a.title = 2; c.title = 2; box.title = 2;");
    f.run("told.push('|'); one.disconnect(); a.title = 3; c.title = 3; box.title = 3;");
    f.run("told.push('|'); one.observe(a, { attributes: true, subtree: true }); two.disconnect(); c.title = 4; box.title = 4;");
    f.run("told.push('|'); one.disconnect(); a.title = 5; c.title = 5; box.title = 5;");
    assert_eq!(
        f.eval("told.join()"),
        "one2,two3,|,one2,two1,|,two1,|,one1,|"
    );
    f.run(
        "const time = () => { let best = 1e9;
           for (let i = 0; i < 5; i++) { const s = performance.now(); for (let k = 0; k < 300; k++) box.title = k; best = Math.min(best, performance.now() - s); }
           return best; };
         new MutationObserver(() => {}).observe(a, { attributes: true });
         const alone = time();
         for (let k = 0; k < 1500; k++) new MutationObserver(() => {}).observe(document.createElement('i'), { attributes: true });
         var slower = time() / alone;",
    );
    let slower: f64 = f.eval("String(slower)").parse().unwrap();
    assert!(slower < 5.0, "{slower}");
}
