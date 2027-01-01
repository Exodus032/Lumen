// Google Analytics (analytics.js) that counts nothing.
(function () {
    'use strict';
    var name = window.GoogleAnalyticsObject || 'ga';
    var waiting = window[name] && window[name].q;
    var nothing = function () {};
    var tracker = {
        get: nothing, set: nothing, send: nothing, requireSync: nothing,
        getName: function () { return 't0'; }
    };
    var ga = function () {
        var args = Array.prototype.slice.call(arguments);
        if (!args.length) return;
        var last = args[args.length - 1];
        if (typeof args[0] === 'function') {
            try { args[0](tracker); } catch (e) { console.error(e); }
            return;
        }
        // Pages leave only once the hit is out.
        var done = last && typeof last === 'object' && last.hitCallback;
        if (!done && args.indexOf('hitCallback') >= 0) done = args[args.indexOf('hitCallback') + 1];
        if (typeof done === 'function') setTimeout(done, 1);
    };
    ga.create = function () { return tracker; };
    ga.getByName = function () { return tracker; };
    ga.getAll = function () { return [tracker]; };
    ga.remove = nothing;
    ga.loaded = true;
    window[name] = ga;
    if (waiting && waiting.forEach) waiting.forEach(function (args) { ga.apply(null, args); });
    var layer = window.dataLayer;
    if (layer && layer.hide && typeof layer.hide.end === 'function') layer.hide.end();
})();
