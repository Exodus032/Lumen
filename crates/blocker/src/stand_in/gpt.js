// Google Publisher Tag without adverts: every slot stays empty.
(function () {
    'use strict';
    var googletag = window.googletag = window.googletag || {};
    var self = function () { return this; };
    var nothing = function () {};
    var none = function () { return null; };
    var list = function () { return []; };
    var text = function () { return ''; };
    var make = function (chained, others) {
        var made = {};
        chained.split(' ').forEach(function (name) { made[name] = self; });
        for (var name in others) made[name] = others[name];
        return made;
    };
    var service = function () {
        return make('addEventListener removeEventListener clearCategoryExclusions clearTagForChildDirectedTreatment ' +
            'clearTargeting set setCategoryExclusion setCookieOptions setForceSafeFrame setLocation ' +
            'setPrivacySettings setPublisherProvidedId setRequestNonPersonalizedAds setSafeFrameConfig ' +
            'setTagForChildDirectedTreatment setTargeting setVideoContent', {
            clear: nothing, collapseEmptyDivs: nothing, defineOutOfPagePassback: function () { return slot('', ''); },
            definePassback: function () { return slot('', ''); }, disableInitialLoad: nothing, display: nothing,
            enable: nothing, enableAsyncRendering: nothing, enableLazyLoad: nothing, enableSingleRequest: nothing,
            enableSyncRendering: nothing, enableVideoAds: nothing, get: none, getAttributeKeys: list,
            getSlots: function () { return slots.slice(); }, getTargeting: list, getTargetingKeys: list,
            isInitialLoadDisabled: function () { return true; }, refresh: nothing, updateCorrelator: nothing
        });
    };
    var slots = [];
    var slot = function (path, id) {
        var made = make('addService clearCategoryExclusions clearTargeting defineSizeMapping set ' +
            'setCategoryExclusion setClickUrl setCollapseEmptyDiv setConfig setForceSafeFrame ' +
            'setSafeFrameConfig setTargeting updateTargetingFromMap', {
            get: none, getAdUnitPath: function () { return path; }, getAttributeKeys: list,
            getCategoryExclusions: list, getDomId: text, getResponseInformation: none,
            getSlotElementId: function () { return id; }, getSlotId: self, getTargeting: list, getTargetingKeys: list
        });
        slots.push(made);
        return made;
    };
    var pubads = service();
    var companion = service();
    var content = service();
    googletag.apiReady = true;
    googletag.pubadsReady = true;
    googletag.pubads = function () { return pubads; };
    googletag.companionAds = function () { return companion; };
    googletag.content = function () { return content; };
    googletag.defineSlot = function (path, size, id) { return slot(path, id || ''); };
    googletag.defineOutOfPageSlot = function (path, id) { return slot(path, id || ''); };
    googletag.defineUnit = googletag.defineSlot;
    googletag.destroySlots = function () { slots = []; return true; };
    googletag.disablePublisherConsole = nothing;
    googletag.display = nothing;
    googletag.enableServices = nothing;
    googletag.getVersion = text;
    googletag.openConsole = nothing;
    googletag.setAdIframeTitle = nothing;
    googletag.setConfig = nothing;
    googletag.sizeMapping = function () {
        return make('addSize', { build: none });
    };
    googletag.enums = googletag.enums || { OutOfPageFormat: {}, RewardedPayload: {}, TrafficSource: {} };
    var run = function (f) {
        try { f(); } catch (e) { console.error(e); }
    };
    var waiting = googletag.cmd;
    googletag.cmd = {
        push: function () {
            Array.prototype.forEach.call(arguments, run);
            return 1;
        }
    };
    if (Array.isArray(waiting)) waiting.forEach(run);
})();
