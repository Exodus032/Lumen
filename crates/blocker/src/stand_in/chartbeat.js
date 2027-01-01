// Chartbeat that counts nothing.
(function () {
    'use strict';
    var nothing = function () {};
    window.pSUPERFLY = {
        activity: nothing, virtualPage: nothing, addEventListener: nothing,
        onDetectionComplete: function (done) { if (typeof done === 'function') setTimeout(done, 1); }
    };
    window.pSUPERFLY_mab = window.pSUPERFLY_mab || {};
    // The A/B test hides the page until it has chosen.
    document.querySelectorAll('style[id^=chartbeat-flicker-control]').forEach(function (style) { style.remove(); });
})();
