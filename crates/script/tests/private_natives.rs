//! Page script must never get hold of the prelude's internals object, the
//! native objects or anything derived from them, however it tampers with
//! globals and builtins before a lazy chunk loads.

mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use support::*;

/// Own members that identify a private object: the internals, the main
/// native object of a document or worker realm, and each chunk's natives.
const MARKERS: &str = "loadChunk chunk __initN bitmapFromPixels texData createMse checkedAmong \
     readClipboard wavShape sheetOwners portPair sendBinary asciiCompare numResolved \
     memoryGeneration registrations swInfo importScript doctypeIds rejects \
     captureCanvas recorderDo wrapTrack dropCertificate keyMaterial";

/// Every member name platform scripts use on a capitalised (private) object:
/// a page accessor on `Object.prototype` for such a name would see that
/// object as `this` if the lookup or assignment ever got there.
fn member_names() -> String {
    let sources = [
        include_str!("../src/prelude.js"),
        include_str!("../src/lazy.js"),
        include_str!("../src/messaging.js"),
        include_str!("../src/canvas.js"),
        include_str!("../src/elements.js"),
        include_str!("../src/webapis.js"),
        include_str!("../src/motion.js"),
        include_str!("../src/interfaces.js"),
        include_str!("../src/streams.js"),
        include_str!("../src/sw.js"),
        include_str!("../src/wasm.js"),
        include_str!("../src/ws.js"),
        include_str!("../src/rtc.js"),
        include_str!("../src/webgl.js"),
        include_str!("../src/mstream.js"),
        include_str!("../src/worker.js"),
        include_str!("../src/inspect.js"),
    ];
    let mut names = BTreeSet::new();
    names.insert("__lumenChunk".to_owned());
    for source in sources {
        for object in [
            "I.", "N.", "W.", "C.", "CV.", "X.", "T.", "P.", "M.", "A.", "F.", "S.",
        ] {
            for (at, _) in source.match_indices(object) {
                let before = source[..at].chars().next_back().unwrap_or(' ');
                if before.is_alphanumeric() || matches!(before, '_' | '.' | '$') {
                    continue;
                }
                let name: String = source[at + object.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    names.insert(name);
                }
            }
        }
    }
    // Accessors for these would break property descriptors themselves.
    for name in [
        "get",
        "set",
        "value",
        "writable",
        "enumerable",
        "configurable",
    ] {
        names.remove(name);
    }
    assert!(names.len() > 300, "{}", names.len());
    names.into_iter().collect::<Vec<_>>().join(" ")
}

/// Records every private object that reaches page code in `leaks`: accessors
/// on `Object.prototype` and the global, and wrappers around the builtins
/// (which see their receiver, arguments and one level of array elements).
fn spy() -> String {
    format!(
        "globalThis.leaks = [];\n\
         {{\n\
         const markers = {markers:?}.split(/ +/), names = {names:?}.split(' ');\n\
         const {{ apply, construct, defineProperty, getOwnPropertyDescriptor: gopd }} = Reflect;\n\
         const {{ create }} = Object, isArray = Array.isArray, leaks = globalThis.leaks;\n\
         let busy = false, count = 0;\n\
         const own = (o, k) => {{ try {{ return gopd(o, k); }} catch (_) {{ return undefined; }} }};\n\
         const secret = v => {{\n\
           if (v === null || v === Object.prototype || (typeof v !== 'object' && typeof v !== 'function')) return false;\n\
           for (let i = 0; i < markers.length; i++) if (own(v, markers[i])) return markers[i];\n\
           return false;\n\
         }};\n\
         const see = (where, v, deep) => {{\n\
           if (busy) return;\n\
           busy = true;\n\
           const s = secret(v);\n\
           if (s && count < 40) leaks[count++] = where + ' saw ' + s;\n\
           if (deep && isArray(v)) for (let i = 0; i < v.length && i < 8; i++) {{\n\
             const t = secret(v[i]);\n\
             if (t && count < 40) leaks[count++] = where + ' saw [' + i + '] ' + t;\n\
           }}\n\
           busy = false;\n\
         }};\n\
         const data = v => {{ const d = create(null); d.value = v; d.writable = d.enumerable = d.configurable = true; return d; }};\n\
         for (let i = 0; i < names.length; i++) {{\n\
           const k = names[i];\n\
           for (const o of k === '__lumenChunk' ? [globalThis, Object.prototype] : [Object.prototype]) {{\n\
             if (k in o) continue;\n\
             const d = create(null);\n\
             d.configurable = true;\n\
             d.get = function () {{ see('get ' + k, this, false); return undefined; }};\n\
             d.set = function (v) {{ see('set ' + k, this, false); see('set ' + k, v, true); defineProperty(this, k, data(v)); }};\n\
             defineProperty(o, k, d);\n\
           }}\n\
         }}\n\
         const wrap = (label, o, k) => {{\n\
           const d = gopd(o, k), f = d && d.value;\n\
           if (typeof f !== 'function' || !d.configurable) return;\n\
           const w = function (...a) {{\n\
             see(label + ' this', this, true);\n\
             for (let i = 0; i < a.length; i++) see(label, a[i], true);\n\
             return new.target ? construct(f, a, new.target === w ? f : new.target) : apply(f, this, a);\n\
           }};\n\
           defineProperty(w, 'name', data(String(f.name)));\n\
           if (f.prototype) w.prototype = f.prototype;\n\
           d.value = w;\n\
           defineProperty(o, k, d);\n\
         }};\n\
         const iter = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));\n\
         const holders = {{ Object, Reflect, JSON, Symbol, Array, Promise, Number, String,\n\
           'Function.prototype': Function.prototype, 'Array.prototype': Array.prototype,\n\
           'String.prototype': String.prototype, 'RegExp.prototype': RegExp.prototype,\n\
           'Map.prototype': Map.prototype, 'Set.prototype': Set.prototype,\n\
           'WeakMap.prototype': WeakMap.prototype, 'WeakSet.prototype': WeakSet.prototype,\n\
           'Promise.prototype': Promise.prototype, 'Object.prototype': Object.prototype,\n\
           'Iterator.prototype': iter, 'ArrayIterator': Object.getPrototypeOf([][Symbol.iterator]()) }};\n\
         const skip = new Set(['constructor', '__defineGetter__', '__defineSetter__']);\n\
         const list = [];\n\
         for (const label of Object.keys(holders)) for (const k of Reflect.ownKeys(holders[label]))\n\
           if (!skip.has(k)) list.push([label + '.' + String(k), holders[label], k]);\n\
         for (const k of ['Proxy', 'WeakMap', 'WeakSet', 'Map', 'Set']) list.push([k, globalThis, k]);\n\
         for (let i = 0; i < list.length; i++) wrap(list[i][0], list[i][1], list[i][2]);\n\
         }}\n",
        markers = MARKERS,
        names = member_names(),
    )
}

/// One global of every lazily loaded chunk, plus calls that reach the
/// natives behind them.
const TOUCH_DOCUMENT: &str = "\
    const chunks = 'ReadableStream AudioParam caches URL MutationObserver customElements Intl \
      ImageData WebAssembly Range Worker DOMRect MediaError RadioNodeList PermissionStatus CSS \
      SVGRect XPathResult trustedTypes URLPattern Touch SVGAngle indexedDB WebSocket WebGLRenderingContext ServiceWorker RTCPeerConnection MediaStream MediaRecorder MediaKeys'.split(/ +/); \
    globalThis.kinds = ''; \
    for (let i = 0; i < chunks.length; i++) kinds += typeof globalThis[chunks[i]] + ' '; \
    document.queryCommandSupported('copy'); \
    navigator.serviceWorker; navigator.permissions.query({ name: 'camera' }); \
    navigator.mediaDevices.enumerateDevices(); \
    const cv = document.createElement('canvas'), c2 = cv.getContext('2d'); \
    c2.fillStyle = 'red'; c2.fillRect(0, 0, 4, 4); c2.getImageData(0, 0, 1, 1); cv.toDataURL(); \
    const gl = document.createElement('canvas').getContext('webgl'); if (gl) gl.clear(gl.COLOR_BUFFER_BIT); \
    const inp = document.createElement('input'); inp.value = 'x'; inp.checkValidity(); \
    document.body.append(inp); inp.focus(); inp.setAttribute('onclick', '1'); inp.click(); \
    localStorage.setItem('a', '1'); (12.5).toLocaleString(); new Date(0).toLocaleDateString(); \
    new MessageChannel().port1.postMessage({ a: [1] }); structuredClone({ a: new Map([[1, 2]]) }); \
    try { new WebSocket('wss://example.com/x'); } catch (_) {} \
    try { const pc = new RTCPeerConnection({ iceServers: [{ urls: 'stun:x' }] }); pc.createDataChannel('x'); \
      pc.addTransceiver('audio'); pc.setLocalDescription(); pc.getStats(); } catch (_) {} \
    RTCPeerConnection.generateCertificate({ name: 'ECDSA', namedCurve: 'P-256' }).catch(() => {}); RTCRtpSender.getCapabilities('audio'); \
    document.createElement('video').canPlayType('video/mp4'); \
    try { new AudioContext(); } catch (_) {} \
    const cap = cv.captureStream(), tr = cap.getTracks()[0]; tr.enabled = false; tr.getSettings(); tr.applyConstraints({ width: 2 }); tr.clone().stop(); \
    MediaRecorder.isTypeSupported('video/mp4'); document.createElement('video').srcObject = cap; \
    navigator.requestMediaKeySystemAccess('org.w3.clearkey', [{ audioCapabilities: [{ contentType: 'audio/mp4; codecs=mp4a.40.2' }] }]).then(a => a.createMediaKeys()) \
      .then(k => { k.createSession().generateRequest('webm', new Uint8Array(2)); document.createElement('video').setMediaKeys(k); }); navigator.mediaDevices.ondevicechange = () => {}; \
    navigator.mediaDevices.getUserMedia({ video: true }).catch(() => {}); \
    fetch('/none').catch(() => {}); new Blob(['x']).text(); crypto.getRandomValues(new Uint8Array(4)); \
    new DOMParser().parseFromString('<a>1</a>', 'text/xml').evaluate('/a', document, null, 0, null); \
    trustedTypes.createPolicy('p', { createHTML: s => s }).createHTML('x'); \
    new URLPattern({ pathname: '/:a' }).exec('https://x.test/b'); \
    indexedDB.open('x');";

#[test]
fn tampered_builtins_never_see_the_document_natives() {
    let mut f = fixture_waking();
    f.run(&spy());
    f.run(TOUCH_DOCUMENT);
    f.pump_until(Duration::from_millis(200), |_| false);
    assert_eq!(f.eval("leaks.join('\\n')"), "");
    let kinds = f.eval("kinds");
    assert!(!kinds.contains("undefined"), "{kinds}");
}

#[test]
fn tampered_builtins_never_see_the_worker_natives() {
    let mut f = fixture_waking();
    let worker = format!(
        "{}\nlet kinds = '', error = '';\n\
         try {{\n\
         for (const k of ['WebAssembly', 'indexedDB', 'OffscreenCanvas', 'Intl', 'URL', 'ReadableStream', 'caches', 'crypto', 'performance', 'PerformanceObserver', 'DOMRect', 'LockManager', 'NetworkInformation', 'StorageManager', 'NavigatorUAData', 'WebSocket', 'MessageChannel']) kinds += typeof globalThis[k] + ' ';\n\
         const c = new OffscreenCanvas(4, 4).getContext('2d'); c.fillRect(0, 0, 2, 2); c.getImageData(0, 0, 1, 1);\n\
         (12.5).toLocaleString(); structuredClone({{ a: [1] }}); fetch('/none').catch(() => {{}});\n\
         new Worker(URL.createObjectURL(new Blob([''])));\n\
         }} catch (e) {{ error = String(e && e.stack || e); }}\n\
         postMessage('done ' + kinds + error + '|' + leaks.join('\\n'));",
        spy()
    );
    f.run(&format!(
        "const w = new Worker(URL.createObjectURL(new Blob([{worker:?}], {{ type: 'text/javascript' }})));\
         w.onmessage = e => console.log(e.data); w.onerror = e => console.log('failed ' + e.message);"
    ));
    f.pump_until(Duration::from_secs(10), |f| {
        !f.host.borrow().logs().is_empty()
    });
    let logs = f.host.borrow().logs();
    assert_eq!(
        logs.first().map(String::as_str),
        Some(
            "done object object function object function function object object object \
              function function function function function function function function |"
        )
    );
}
