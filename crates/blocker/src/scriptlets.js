function (calls) {
    'use strict';
    // Everything by its name: page script changes these later.
    var win = window;
    var doc = document;
    var apply = Reflect.apply;
    var define = Object.defineProperty;
    var nothing = function () {};

    var matcher = function (text) {
        if (!text) return function () { return true; };
        var not = text[0] === '!';
        if (not) text = text.slice(1);
        var parts = /^\/(.+)\/([a-z]*)$/.exec(text);
        var test;
        if (parts) {
            var regex;
            try { regex = new RegExp(parts[1], parts[2].replace('g', '')); } catch (e) { return function () { return false; }; }
            test = function (s) { return regex.test(s); };
        } else {
            test = function (s) { return String(s).includes(text); };
        }
        return not ? function (s) { return !test(s); } : test;
    };

    var constant = function (text) {
        switch (text) {
            case 'undefined': return undefined;
            case 'null': return null;
            case 'true': return true;
            case 'false': return false;
            case 'noopFunc': return function () {};
            case 'trueFunc': return function () { return true; };
            case 'falseFunc': return function () { return false; };
            case 'emptyObj': case '{}': return {};
            case 'emptyArr': case '[]': return [];
            case "''": case '': case '""': return '';
        }
        // (Nothing but these and small numbers: a list does not write scripts.)
        var n = Number(text);
        return text !== '' && Math.abs(n) <= 0x7fff ? n : null;
    };
    var known = function (text) {
        return constant(text) !== null || text === 'null';
    };

    // Calls found(owner, name) as soon as there is an object with the last
    // name of `chain`.
    var reach = function (chain, found) {
        var names = chain.split('.');
        var step = function (owner, i) {
            var name = names[i];
            if (i === names.length - 1) { found(owner, name); return; }
            var value = owner[name];
            if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
                step(value, i + 1);
                return;
            }
            var old = Object.getOwnPropertyDescriptor(owner, name);
            if (old && !old.configurable) return;
            try {
                define(owner, name, {
                    configurable: true,
                    enumerable: true,
                    get: function () { return value; },
                    set: function (v) {
                        value = v;
                        if (v !== null && (typeof v === 'object' || typeof v === 'function')) step(v, i + 1);
                    }
                });
            } catch (e) { /* It is not ours to change. */ }
        };
        step(win, 0);
    };

    var set = function (chain, text) {
        if (!known(text)) return;
        var value = constant(text);
        reach(chain, function (owner, name) {
            var old = Object.getOwnPropertyDescriptor(owner, name);
            if (old && !old.configurable) {
                try { owner[name] = value; } catch (e) { /* Read only. */ }
                return;
            }
            try {
                define(owner, name, { configurable: true, enumerable: true, get: function () { return value; }, set: nothing });
            } catch (e) { /* Sealed. */ }
        });
    };

    // The error that ends a script; its report goes nowhere.
    var stopping = Math.random().toString(36).slice(2);
    var heard = false;
    var abort = function () {
        if (!heard) {
            heard = true;
            win.addEventListener('error', function (event) {
                if (String(event.message).includes(stopping)) {
                    event.stopImmediatePropagation();
                    event.preventDefault();
                }
            }, true);
        }
        throw new ReferenceError(stopping);
    };

    // Runs `asked` whenever the property is read (or written, too).
    var guard = function (chain, asked, reads, writes) {
        reach(chain, function (owner, name) {
            var old = Object.getOwnPropertyDescriptor(owner, name);
            if (old && !old.configurable) return;
            var value = owner[name];
            try {
                define(owner, name, {
                    configurable: true,
                    enumerable: !old || old.enumerable,
                    get: function () {
                        if (reads) asked();
                        return old && old.get ? apply(old.get, this, []) : value;
                    },
                    set: function (v) {
                        if (writes) asked();
                        if (old && old.set) apply(old.set, this, [v]); else value = v;
                    }
                });
            } catch (e) { /* Sealed. */ }
        });
    };

    var own = doc.currentScript;
    var abortScript = function (chain, needle, source) {
        var wanted = matcher(needle);
        var from = source ? matcher(source) : null;
        guard(chain, function () {
            var script = doc.currentScript;
            if (!script || script === own) return;
            if (from ? !from(script.src) : script.src) return;
            if (wanted(script.textContent)) abort();
        }, true, true);
    };

    var abortStack = function (chain, needle) {
        var wanted = matcher(needle);
        guard(chain, function () {
            var lines = String(new Error().stack).split('\n').slice(2).join('\n');
            if (wanted(lines)) abort();
        }, true, true);
    };

    var wrap = function (owner, name, make) {
        var old = owner && owner[name];
        if (typeof old !== 'function') return;
        owner[name] = new Proxy(old, { apply: make });
    };

    var timer = function (name) {
        return function (needle, delay) {
            var wanted = matcher(needle);
            wrap(win, name, function (target, self, args) {
                var text = typeof args[0] === 'function' ? Function.prototype.toString.call(args[0]) : String(args[0]);
                var hit = wanted(text) && (!delay || Number(delay) === Number(args[1] || 0));
                return apply(target, self, hit ? [nothing].concat(args.slice(1)) : args);
            });
        };
    };

    var untilLoaded = function (work) {
        work();
        var watch = new MutationObserver(work);
        watch.observe(doc, { childList: true, subtree: true, attributes: true });
        return watch;
    };

    var removeAttribute = function (names, selector, options) {
        names = names.split(/\s*\|\s*/);
        selector = selector || names.map(function (n) { return '[' + n + ']'; }).join(',');
        var work = function () {
            try {
                doc.querySelectorAll(selector).forEach(function (el) {
                    names.forEach(function (n) { if (el.hasAttribute(n)) el.removeAttribute(n); });
                });
            } catch (e) { /* A selector of another browser. */ }
        };
        var stays = /\bstay\b/.test(options || '');
        var watch = untilLoaded(work);
        if (!stays) win.addEventListener('load', function () { work(); watch.disconnect(); });
    };

    var removeClass = function (names, selector) {
        names = names.split(/\s*\|\s*/);
        selector = selector || names.map(function (n) { return '.' + CSS.escape(n); }).join(',');
        untilLoaded(function () {
            doc.querySelectorAll(selector).forEach(function (el) {
                if (names.some(function (n) { return el.classList.contains(n); })) el.classList.remove.apply(el.classList, names);
            });
        });
    };

    // Scripts that the parser has not run yet lose their text.
    var removeText = function (tag, needle) {
        var wanted = matcher(needle);
        tag = tag.toLowerCase();
        new MutationObserver(function (records) {
            records.forEach(function (record) {
                record.addedNodes.forEach(function (node) {
                    var el = node.nodeType === 3 ? node.parentNode : node;
                    if (!el || !el.localName || el.localName !== tag || el === own) return;
                    if (el.textContent && wanted(el.textContent)) el.textContent = '';
                });
            });
        }).observe(doc, { childList: true, subtree: true });
    };

    var ignoreListener = function (type, needle) {
        var typed = matcher(type);
        var wanted = matcher(needle);
        wrap(EventTarget.prototype, 'addEventListener', function (target, self, args) {
            var handler = args[1];
            var text = '';
            try {
                text = typeof handler === 'function' ? Function.prototype.toString.call(handler)
                    : handler ? String(handler.handleEvent) : '';
            } catch (e) { /* A proxy. */ }
            if (typed(String(args[0])) && wanted(text)) return undefined;
            return apply(target, self, args);
        });
    };

    var safe = /^(?:true|false|yes|no|y|n|ok|on|off|accept(?:ed)?|reject(?:ed)?|allowed|denied|necessary|required|all|none|hide|hidden|done|closed|essential|\d{1,5})?$/i;
    var setCookie = function (name, value, path) {
        if (!safe.test(value)) return false;
        var pair = encodeURIComponent(name) + '=' + encodeURIComponent(value);
        if (doc.cookie.split(/;\s*/).includes(pair)) return false;
        doc.cookie = pair + '; path=' + (path && path[0] === '/' ? path : '/');
        return doc.cookie.split(/;\s*/).includes(pair);
    };
    var setCookieReload = function (name, value, path) {
        if (setCookie(name, value, path)) win.location.reload();
    };
    var removeCookies = function (needle) {
        var wanted = matcher(needle);
        var work = function () {
            doc.cookie.split(/;\s*/).forEach(function (pair) {
                var name = pair.split('=')[0].trim();
                if (!name || !wanted(name)) return;
                var end = '=; max-age=0; path=/';
                doc.cookie = name + end;
                var labels = doc.location.hostname.split('.');
                for (var i = 0; i < labels.length - 1; i++) doc.cookie = name + end + '; domain=' + labels.slice(i).join('.');
            });
        };
        work();
        win.addEventListener('beforeunload', work);
    };

    var setStored = function (name, value) {
        try {
            if (value === '$remove$') { win.localStorage.removeItem(name); return; }
            if (value === "''") value = '';
            if (safe.test(value) || value === '{}' || value === '[]' || value === 'null' || value === 'undefined') {
                win.localStorage.setItem(name, value);
            }
        } catch (e) { /* No storage here. */ }
    };

    // "a b:c" : every word has to be there; the first is of the address.
    var requests = function (text) {
        var tests = (text || '').split(/\s+/).filter(Boolean).map(function (word) {
            var colon = /^(url|method|body|mode|credentials|cache|redirect|referrer):(.*)$/.exec(word);
            return { key: colon ? colon[1] : 'url', test: matcher(colon ? colon[2] : word) };
        });
        return function (request) {
            return tests.length > 0 && tests.every(function (t) { return t.test(String(request[t.key] || '')); });
        };
    };
    var noFetch = function (text) {
        var wanted = requests(text);
        wrap(win, 'fetch', function (target, self, args) {
            var asked = Object.assign({ method: 'GET' }, args[0] instanceof Request ? { url: args[0].url, method: args[0].method } : { url: String(args[0]) }, args[1]);
            return wanted(asked) ? Promise.resolve(new Response('', { status: 200, statusText: 'OK' })) : apply(target, self, args);
        });
    };
    var noXhr = function (text) {
        var wanted = requests(text);
        var held = new WeakSet();
        wrap(XMLHttpRequest.prototype, 'open', function (target, self, args) {
            if (wanted({ method: args[0], url: String(args[1]) })) held.add(self); else held.delete(self);
            return apply(target, self, args);
        });
        wrap(XMLHttpRequest.prototype, 'send', function (target, self, args) {
            if (!held.has(self)) return apply(target, self, args);
            var fixed = { readyState: 4, status: 200, statusText: 'OK', responseText: '', response: '' };
            Object.keys(fixed).forEach(function (k) { define(self, k, { configurable: true, value: fixed[k] }); });
            setTimeout(function () {
                ['readystatechange', 'load', 'loadend'].forEach(function (type) { self.dispatchEvent(new Event(type)); });
            }, 1);
        });
    };

    var all = {
        'set': set, 'set-constant': set,
        'acs': abortScript, 'acis': abortScript, 'abort-current-script': abortScript, 'abort-current-inline-script': abortScript,
        'aopr': function (chain) { guard(chain, abort, true, false); },
        'abort-on-property-read': function (chain) { guard(chain, abort, true, false); },
        'aopw': function (chain) { guard(chain, abort, false, true); },
        'abort-on-property-write': function (chain) { guard(chain, abort, false, true); },
        'aost': abortStack, 'abort-on-stack-trace': abortStack,
        'nostif': timer('setTimeout'), 'no-setTimeout-if': timer('setTimeout'), 'prevent-setTimeout': timer('setTimeout'),
        'nosiif': timer('setInterval'), 'no-setInterval-if': timer('setInterval'), 'prevent-setInterval': timer('setInterval'),
        'ra': removeAttribute, 'remove-attr': removeAttribute,
        'rc': removeClass, 'remove-class': removeClass,
        'rmnt': removeText, 'remove-node-text': removeText,
        'aeld': ignoreListener, 'addEventListener-defuser': ignoreListener, 'prevent-addEventListener': ignoreListener,
        'set-cookie': setCookie, 'set-cookie-reload': setCookieReload,
        'cookie-remover': removeCookies, 'remove-cookie': removeCookies,
        'set-local-storage-item': setStored,
        'no-fetch-if': noFetch, 'prevent-fetch': noFetch,
        'no-xhr-if': noXhr, 'prevent-xhr': noXhr
    };
    calls.forEach(function (call) {
        var name = call[0].replace(/\.js$/, '');
        if (!Object.prototype.hasOwnProperty.call(all, name)) return;
        try { all[name].apply(null, call.slice(1)); } catch (e) { /* The page goes on without it. */ }
    });
}
