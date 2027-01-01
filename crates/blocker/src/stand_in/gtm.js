// Google Tag Manager without tags: callbacks that wait for it run.
(function () {
    'use strict';
    var name = (window.google_tag_manager_layer || 'dataLayer');
    var layer = window[name] = window[name] || [];
    var nothing = function () {};
    window.ga = window.ga || nothing;
    window.google_tag_manager = window.google_tag_manager || {};
    var answer = function (item) {
        if (!item || typeof item !== 'object') return;
        // gtag() pushes its arguments: gtag('event', name, { event_callback }).
        var last = item.length ? item[item.length - 1] : item;
        var done = last && (last.event_callback || last.eventCallback);
        if (typeof done === 'function') setTimeout(done, 1);
    };
    if (!Array.isArray(layer)) return;
    layer.forEach(answer);
    var push = layer.push;
    layer.push = function () {
        var length = push.apply(layer, arguments);
        Array.prototype.forEach.call(arguments, answer);
        return length;
    };
    var hide = layer.hide;
    if (hide && typeof hide.end === 'function') hide.end();
})();
