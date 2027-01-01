// AdSense without adverts: each place says that none came.
(function () {
    'use strict';
    window.adsbygoogle = {
        loaded: true,
        push: function () {
            document.querySelectorAll('ins.adsbygoogle:not([data-adsbygoogle-status])').forEach(function (place) {
                place.setAttribute('data-adsbygoogle-status', 'done');
                place.setAttribute('data-ad-status', 'unfilled');
            });
        }
    };
})();
