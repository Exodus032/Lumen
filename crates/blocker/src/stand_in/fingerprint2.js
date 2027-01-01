// Fingerprint2 that knows nobody.
(function () {
    'use strict';
    var Fingerprint2 = function () {};
    Fingerprint2.get = function (options, done) {
        var answer = done || options;
        if (typeof answer === 'function') setTimeout(function () { answer([]); }, 1);
    };
    Fingerprint2.getPromise = function () { return Promise.resolve([]); };
    Fingerprint2.getV18 = function (options, done) {
        var answer = done || options;
        if (typeof answer === 'function') setTimeout(function () { answer('', []); }, 1);
    };
    Fingerprint2.x64hash128 = function () { return ''; };
    Fingerprint2.prototype.get = Fingerprint2.getV18;
    window.Fingerprint2 = window.Fingerprint = Fingerprint2;
})();
