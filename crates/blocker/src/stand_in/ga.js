// Google Analytics' older ga.js that counts nothing.
(function () {
    'use strict';
    var nothing = function () {};
    var tracker = new Proxy({}, {
        get: function (_, name) {
            if (name === '_getLinkerUrl') return function (url) { return url; };
            if (name === '_link') return function (url) { location.assign(url); };
            return nothing;
        }
    });
    var run = function (item) {
        if (typeof item === 'function') {
            item();
        } else if (Array.isArray(item) && item[0] === '_link' && typeof item[1] === 'string') {
            location.assign(item[1]);
        } else if (Array.isArray(item) && item[0] === '_set' && item[1] === 'hitCallback' && typeof item[2] === 'function') {
            setTimeout(item[2], 1);
        }
    };
    var waiting = Array.isArray(window._gaq) ? window._gaq : [];
    window._gaq = { push: function () { Array.prototype.forEach.call(arguments, run); } };
    window._gat = {
        _getTracker: function () { return tracker; },
        _createTracker: function () { return tracker; },
        _getTrackerByName: function () { return tracker; },
        _anonymizeIp: nothing
    };
    waiting.forEach(run);
})();
