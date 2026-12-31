//! Media API acceptance: HTMLMediaElement state machine, autoplay policy,
//! MSE objects. A scripted `FakeMedia` supplies the player.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::geom::Point;
use lumen_common::media::{MediaErrorCode, PlayerEvent, ReadyState};
use lumen_common::msg::{EngineEvent, Modifiers, MouseButton, PictureInPictureNews};
use lumen_common::script::{DomEvent, EventDetail, EventTarget, MediaControl, MouseDetail};
use support::*;

fn click() -> DomEvent {
    DomEvent {
        event_type: "click",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Mouse(MouseDetail {
            pos: Point::new(15.0, 25.0),
            button: MouseButton::Left,
            buttons: 0,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 1,
            movement: lumen_common::geom::Point::ZERO,
        }),
    }
}

fn vnode(f: &Fixture) -> NodeId {
    f.host.borrow().doc.element_by_id("v").expect("video")
}

fn loaded(media: &Arc<FakeMedia>) {
    media.auto(vec![
        PlayerEvent::Duration(10.0),
        PlayerEvent::VideoSize(640, 360),
        PlayerEvent::ReadyState(ReadyState::HaveMetadata),
        PlayerEvent::ReadyState(ReadyState::HaveCurrentData),
        PlayerEvent::ReadyState(ReadyState::HaveFutureData),
        PlayerEvent::ReadyState(ReadyState::HaveEnoughData),
        PlayerEvent::Loaded,
    ]);
}

fn listen(f: &mut Fixture) {
    f.run(
        "var log = []; var v = document.getElementById('v'); window.v = v;
         for (const t of ['loadstart','durationchange','loadedmetadata','loadeddata',
                          'canplay','canplaythrough','suspend','playing','pause','play',
                          'timeupdate','seeking','seeked','ended','waiting','resize','progress'])
           v.addEventListener(t, () => log.push(t));",
    );
}

fn start(f: &mut Fixture) {
    let v = vnode(f);
    f.ctx.media_inserted(v);
    f.ctx.run_pending(Instant::now());
}

#[test]
fn can_play_type_and_mse_support() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media);
    listen(&mut f);
    assert_eq!(
        f.eval("v.canPlayType('video/mp4; codecs=\"avc1.64001f\"')"),
        "probably"
    );
    assert_eq!(f.eval("v.canPlayType('video/mp4')"), "maybe");
    assert_eq!(f.eval("v.canPlayType('video/webm; codecs=\"vp9\"')"), "");
    assert_eq!(f.eval("v.canPlayType('')"), "");
    assert_eq!(
        f.eval("MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.64001f\"')"),
        "true"
    );
    assert_eq!(f.eval("MediaSource.isTypeSupported('video/webm')"), "false");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn load_event_order_and_state() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    assert_eq!(
        f.eval("log.join(',')"),
        "loadstart,durationchange,resize,loadedmetadata,loadeddata,canplay,canplaythrough,suspend"
    );
    assert_eq!(f.eval("v.readyState"), "4");
    assert_eq!(f.eval("v.networkState"), "1");
    assert_eq!(f.eval("v.duration"), "10");
    assert_eq!(f.eval("v.videoWidth + 'x' + v.videoHeight"), "640x360");
    assert_eq!(f.eval("v.currentSrc"), "https://example.com/clip.mp4");
    // The request is a fresh, unbuffered subresource fetch.
    let request = media.request(0).expect("progressive player");
    assert_eq!(request.url.as_str(), "https://example.com/clip.mp4");
    assert_eq!(request.referrer.as_ref().map(|u| u.as_str()), Some(DOC_URL));
    assert_eq!(
        request.top_level.as_ref().map(|u| u.as_str()),
        Some(DOC_URL)
    );
    assert_eq!(request.cache, lumen_common::net::CacheMode::NoStore);
    assert_eq!(request.credentials, lumen_common::net::Credentials::Include);
    assert_eq!(request.destination, lumen_common::net::Destination::Other);
    // The host got the surface at creation.
    let changes = f.host.borrow().media_changes.clone();
    assert!(matches!(changes.first(), Some((_, Some(_)))));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn play_promises_follow_autoplay_policy() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);

    // Unmuted without activation: NotAllowedError, still paused.
    f.run(
        "window.r = 'pending'; v.play().then(() => window.r = 'resolved', e => window.r = e.name)",
    );
    assert_eq!(f.eval("r"), "NotAllowedError");
    assert_eq!(f.eval("v.paused"), "true");

    // A trusted click is sticky activation: the next play() resolves.
    let v = vnode(&f);
    f.ctx.dispatch_event(EventTarget::Node(v), &click());
    f.run(
        "window.r = 'pending'; v.play().then(() => window.r = 'resolved', e => window.r = e.name)",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("r"), "resolved");
    assert_eq!(f.eval("v.paused"), "false");
    assert!(media.player(0).calls().contains(&"play".to_string()));
    assert_eq!(f.eval("log.includes('play')"), "true");
    assert_eq!(f.eval("log.includes('playing')"), "true");
    // A playing player keeps the context polling (40 ms cadence).
    let wake = f.ctx.next_wakeup().expect("media poll");
    assert!(wake <= Instant::now() + Duration::from_millis(40));

    // pause() rejects nothing (no promise pending) and fires `pause`.
    f.run("v.pause()");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.includes('pause')"), "true");
    assert_eq!(f.eval("v.paused"), "true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn pause_rejects_a_pending_play_promise() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    f.run("v.muted = true; window.r = 'pending'; v.play().then(() => window.r = 'resolved', e => window.r = e.name); v.pause()");
    assert_eq!(f.eval("r"), "AbortError");
    assert_eq!(f.eval("v.paused"), "true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Asked again while it waits for data: that promise waits, too.
#[test]
fn every_play_promise_waits_for_playback() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    start(&mut f);
    f.run(
        "var v = document.getElementById('v'); v.muted = true; window.r = [];
         for (const n of [1, 2]) v.play().then(() => r.push(n));",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("r.join()"), "");
    media
        .player(0)
        .push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("r.join()"), "1,2");
}

#[test]
fn preload_none_defers_until_play() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    f.run("v.preload = 'none'");
    start(&mut f);
    assert_eq!(media.count(), 0);
    assert_eq!(f.eval("v.networkState"), "1");
    assert_eq!(f.eval("v.readyState"), "0");
    f.run("v.muted = true; v.play()");
    assert_eq!(media.count(), 1);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A `MediaSource` opens at once all the same: nothing is fetched for it
/// (hls.js on Bluesky waits for `sourceopen` before it loads anything).
#[test]
fn a_media_source_opens_despite_preload_none() {
    let mut f = media_fixture(FakeMedia::new());
    f.run(
        "v.preload = 'none'; var ms = new MediaSource(), opened = 0;
         ms.onsourceopen = () => opened++; v.src = URL.createObjectURL(ms)",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("opened + ms.readyState"), "1open");
}

/// An explicit `load()` fetches despite `preload="none"` (Chrome), and the
/// deferred load reports `suspend`.
#[test]
fn explicit_load_ignores_preload_none() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    f.run("v.preload = 'none'");
    start(&mut f);
    assert_eq!(media.count(), 0);
    assert_eq!(f.eval("log.includes('suspend')"), "true");
    f.run("v.load()");
    assert_eq!(media.count(), 1);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn timeupdate_runs_four_times_per_second() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    let base = Instant::now();
    f.run("v.muted = true; v.play()");
    f.run("log.length = 0");
    for i in 1..=4u32 {
        f.ctx
            .run_pending(base + Duration::from_millis(u64::from(i) * 300));
    }
    assert_eq!(f.eval("log.filter(t => t === 'timeupdate').length"), "4");
}

#[test]
fn seeking_seeked_ended_and_loop() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);

    // Nothing of the new position is there yet; the events come later.
    f.run("log.length = 0; v.currentTime = 5; log.push('set', v.readyState)");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.join(',')"), "set,1,seeking,timeupdate");
    assert_eq!(f.eval("v.currentTime"), "5");
    let player = media.player(0);
    f.run("v.addEventListener('seeked', () => { window.ready = v.readyState; })");
    player.push(PlayerEvent::Seeked);
    player.push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.seeking + ' ' + ready"), "false 4");
    assert_eq!(
        f.eval("log.slice(4).join(',')"),
        "timeupdate,seeked,canplay,canplaythrough"
    );

    // A paused element that was moved to its end has ended without an event
    // (as in Chrome).
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("v.ended + ' ' + log.includes('ended')"),
        "true false"
    );
    // `ended` stops one that plays; `loop` restarts from zero.
    f.run("v.muted = true; v.play()");
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("[v.ended, v.paused, log.includes('ended')].join()"),
        "true,true,true"
    );
    player.push(PlayerEvent::Seeked);
    player.push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.run("v.loop = true; v.play()");
    f.ctx.run_pending(Instant::now());
    f.run("log.length = 0");
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    player.push(PlayerEvent::Seeked);
    player.push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.ctx.run_pending(Instant::now());
    // (Pinterest's player loads the start again when it hears `seeking`.)
    assert_eq!(
        f.eval("v.ended + ' ' + log.join()"),
        "false seeking,waiting,timeupdate,seeked,canplay,playing,canplaythrough"
    );
    // The same if the player has the new position's media before its picture.
    f.run("log.length = 0; v.currentTime = 3");
    f.ctx.run_pending(Instant::now());
    player.push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.readyState + ' ' + log.join()"), "1 seeking,waiting");
    player.push(PlayerEvent::Seeked);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("ready + ' ' + log.join()"),
        "4 seeking,waiting,timeupdate,seeked,canplay,playing,canplaythrough"
    );
    assert!(
        player.calls().iter().any(|c| c == "seek 0"),
        "{:?}",
        player.calls()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn audio_playing_follows_audibility() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    let v = vnode(&f);
    f.ctx.dispatch_event(EventTarget::Node(v), &click());
    f.run("v.play()");
    f.ctx.run_pending(Instant::now());
    let evs = f.host.borrow().events.clone();
    assert!(evs.contains(&EngineEvent::AudioPlaying(true)), "{evs:?}");
    f.run("v.pause()");
    f.ctx.run_pending(Instant::now());
    let evs = f.host.borrow().events.clone();
    assert!(evs.contains(&EngineEvent::AudioPlaying(false)), "{evs:?}");
}

#[test]
fn mse_blob_url_sourcebuffer_lifecycle() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    f.run(
        "var ms = new MediaSource(); window.ms = ms;
         ms.addEventListener('sourceopen', () => log.push('sourceopen'));
         ms.addEventListener('sourceended', () => log.push('sourceended'));
         window.url = URL.createObjectURL(ms);
         window.isBlob = url.startsWith('blob:');
         v.src = url;",
    );
    assert_eq!(f.eval("isBlob"), "true");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("ms.readyState"), "open");
    assert_eq!(f.eval("log.join(',')"), "loadstart,sourceopen");

    // Buffered ranges come from the player.
    media.player(0).buffered.lock().unwrap().push((0.0, 2.0));
    f.run(
        "window.sbLog = [];
         try {
           window.sb = ms.addSourceBuffer('video/mp4; codecs=\"avc1.64001f\"');
           for (const t of ['updatestart','update','updateend','error']) sb.addEventListener(t, () => sbLog.push(t));
           sb.appendBuffer(new TextEncoder().encode('init'));
           window.updatingDuring = sb.updating;
           window.bufferedLen = sb.buffered.length;
           window.bufferedNow = sb.buffered.length + ':' + sb.buffered.start(0) + '-' + sb.buffered.end(0);
         } catch (e) { window.err = e.name + ': ' + e.message; }",
    );
    assert_eq!(
        f.eval("window.err === undefined ? '' : err"),
        "",
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("updatingDuring"), "true");
    assert_eq!(f.eval("bufferedNow"), "1:0-2");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("sbLog.join(',')"), "updatestart,update,updateend");
    assert_eq!(f.eval("sb.updating"), "false");

    // Unsupported MSE type.
    f.run("try { ms.addSourceBuffer('video/webm; codecs=\"vp9\"'); window.w = 'no'; } catch (e) { window.w = e.name; }");
    assert_eq!(f.eval("w"), "NotSupportedError");

    // QuotaExceededError from the player: thrown, and nothing else happens.
    media
        .player(0)
        .fail_append
        .store(1, std::sync::atomic::Ordering::SeqCst);
    f.run("try { sb.appendBuffer(new Uint8Array([9])); window.q = 'no'; } catch (e) { window.q = e.name; }");
    assert_eq!(f.eval("q"), "QuotaExceededError");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("sbLog.length + ',' + sb.updating"), "3,false");

    // endOfStream: sourceended, then the player's Ended.
    f.ctx.run_pending(Instant::now());
    f.run("ms.endOfStream()");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("ms.readyState"), "ended");
    assert_eq!(f.eval("log.includes('sourceended')"), "true");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.ended"), "true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn dropping_the_player_reports_surface_removal() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media);
    listen(&mut f);
    start(&mut f);
    f.run("v.src = 'other.mp4'");
    let changes = f.host.borrow().media_changes.clone();
    assert!(changes.len() >= 3, "{changes:?}");
    assert!(matches!(changes.last(), Some((_, Some(_)))));
    assert!(
        changes[..changes.len() - 1]
            .iter()
            .any(|(_, s)| s.is_none())
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn request_video_frame_callback_and_playback_quality() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    f.run("window.frameCount = 0; v.requestVideoFrameCallback((now, meta) => { frameCount++; window.meta = meta; }); v.muted = true; v.play()");
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(60));
    assert_eq!(f.eval("frameCount"), "1");
    assert_eq!(f.eval("meta.presentedFrames"), "9");
    assert_eq!(f.eval("v.getVideoPlaybackQuality().totalVideoFrames"), "10");
    assert_eq!(
        f.eval("v.getVideoPlaybackQuality().droppedVideoFrames"),
        "1"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Without a `src` attribute, resource selection walks the `<source>`
/// children and takes the first playable type.
#[test]
fn source_children_pick_the_first_playable_type() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut d = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("video", &[("id", "v")])
        .open("source", &[("src", "clip.webm"), ("type", "video/webm")])
        .close()
        .open("source", &[("src", "clip2.mp4"), ("type", "video/mp4")])
        .close()
        .close()
        .close()
        .close()
        .finish();
    d.set_change_tracking(true);
    let mut f = fixture_with_media(d, media.clone());
    listen(&mut f);
    start(&mut f);
    assert_eq!(f.eval("v.currentSrc"), "https://example.com/clip2.mp4");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// An active player is polled a poll interval after the last
/// `run_pending`, with nothing else waking the page: the poll used to be due
/// "40 ms from now" on every call, so a static `<video>` on a page without
/// timers never delivered its metadata.
#[test]
fn active_players_come_due_without_timers() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    let v = vnode(&f);
    f.ctx.media_inserted(v);
    let ran = Instant::now();
    f.ctx.run_pending(ran);
    media.player(0).push(PlayerEvent::Duration(10.0));
    let metadata = PlayerEvent::ReadyState(ReadyState::HaveMetadata);
    media.player(0).push(metadata);
    let due = f.ctx.next_wakeup().expect("an active player is polled");
    assert!(due <= ran + Duration::from_millis(40), "{:?}", due - ran);
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
    assert!(f.ctx.next_wakeup().is_some_and(|t| t <= Instant::now()));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.duration"), "10");
}

/// Whether the context still owns player `index`.
fn alive(media: &Arc<FakeMedia>, index: usize) -> bool {
    Arc::strong_count(&media.players.lock().unwrap()[index]) > 1
}

const DETACHED: &str = "var log = [];
    function sound(url) {
      const a = new Audio(url);
      for (const t of ['loadstart','loadedmetadata','canplay','canplaythrough','play','playing','pause','seeked','ended'])
        a.addEventListener(t, () => log.push(t));
      return a;
    }";

/// An `<audio>` outside the document loads by itself, plays to `ended` and
/// plays again, over one player.
#[test]
fn detached_audio_loads_plays_and_replays() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(DETACHED);
    f.run("var a = sound('s.mp4')");
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("log.join(',')"),
        "loadstart,loadedmetadata,canplay,canplaythrough"
    );
    assert_eq!(f.eval("a.duration + ' ' + a.preload"), "10 auto");

    // The autoplay policy is the one for elements in the page.
    f.run("a.play().catch(e => window.r = e.name)");
    assert_eq!(f.eval("r"), "NotAllowedError");
    let v = vnode(&f);
    f.ctx.dispatch_event(EventTarget::Node(v), &click());

    f.run("log = []; a.play()");
    let player = media.player(0);
    *player.current.lock().unwrap() = 10.0;
    f.ctx.run_pending(Instant::now());
    let events = f.host.borrow().events.clone();
    assert!(
        events.contains(&EngineEvent::AudioPlaying(true)),
        "{events:?}"
    );
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.join(',')"), "play,playing,pause,ended");
    assert_eq!(
        f.eval("[a.ended, a.paused, a.currentTime] + ''"),
        "true,true,10"
    );

    f.run("log = []; a.play()");
    player.push(PlayerEvent::Seeked);
    player.push(PlayerEvent::ReadyState(ReadyState::HaveEnoughData));
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("[a.ended, a.paused, a.currentTime] + ''"),
        "false,false,0"
    );
    assert_eq!(f.eval("log.includes('playing')"), "true");
    let calls = player.calls();
    assert_eq!(calls, ["rate 1", "play", "seek 0", "play"]);
    assert_eq!(media.count(), 1);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Resource selection waits for the script: attributes and a position set
/// after `src` count.
#[test]
fn attributes_set_after_src_count() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run("var a = new Audio(); a.src = 's.mp4'; a.crossOrigin = 'anonymous'; a.currentTime = 3");
    assert_eq!(f.eval("a.currentTime"), "3");
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        media.request(0).expect("progressive").credentials,
        lumen_common::net::Credentials::SameOrigin
    );
    assert_eq!(media.player(0).calls(), ["rate 1", "seek 3"]);

    f.run("var b = new Audio(); b.src = 's.mp4'; b.preload = 'none'");
    f.ctx.run_pending(Instant::now());
    assert_eq!(media.count(), 1);
    // `play()` in the same task does not wait.
    f.run("var c = new Audio(); c.src = 's.mp4'; c.muted = true; c.play(); window.was = c.paused");
    assert_eq!(f.eval("was"), "false");
    assert_eq!(media.count(), 2);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Script need not hold a playing element: it plays on, reports `ended` and
/// is freed with its player after that.
#[test]
fn unreferenced_audio_plays_to_the_end() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(DETACHED);
    f.run("{ const a = sound('s.mp4'); a.muted = true; a.onended = () => log.push('by ' + a.localName); a.play(); }");
    f.ctx.run_pending(Instant::now());
    f.ctx.collect_garbage();
    assert!(alive(&media, 0));
    media.player(0).push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.slice(-2).join(',')"), "ended,by audio");
    // The stopped `timeupdate` timer was the last to know it.
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(300));
    f.ctx.collect_garbage();
    assert!(!alive(&media, 0));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Paused elements keep their player while script can reach them, through
/// any node of their tree.
#[test]
fn paused_detached_elements_live_while_reachable() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(
        "var a = new Audio('a.mp4');
         var d = document.createElement('div');
         d.append(document.createElement('video'));
         d.firstChild.src = 'b.mp4';
         new Audio('c.mp4');",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.collect_garbage();
    let state = |media| [0, 1, 2].map(|i| alive(media, i));
    assert_eq!(state(&media), [true, true, false]);
    assert_eq!(f.eval("d.firstChild.readyState"), "4");
    f.run("a = null; d = null");
    f.ctx.collect_garbage();
    assert_eq!(state(&media), [false; 3]);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn removal_from_the_document_pauses() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    f.run("v.muted = true; v.play()");
    // Moved within a task: goes on.
    f.run("v.remove(); document.body.append(v)");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.paused"), "false");

    f.run("log.length = 0; v.remove()");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.paused"), "true");
    assert_eq!(f.eval("log.filter(t => t === 'pause').length"), "1");
    assert_eq!(media.player(0).calls(), ["rate 1", "play", "pause"]);

    // It keeps its media and may play outside.
    f.run("v.play()");
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(300));
    assert_eq!(f.eval("v.paused + ' ' + v.readyState"), "false 4");
    assert_eq!(media.count(), 1);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// The overlapping-sounds idiom: every clone loads, plays and is released.
#[test]
fn cloned_sounds_overlap_and_are_released() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run("var a = new Audio('s.mp4'); a.defaultMuted = true;");
    f.run(
        "for (let i = 0; i < 50; i++) {
           const c = a.cloneNode();
           c.onended = () => { window.last = c; };
           c.play();
         }",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.collect_garbage();
    assert_eq!(media.count(), 51);
    assert!((0..51).all(|i| alive(&media, i)));
    for i in 1..51 {
        media.player(i).push(PlayerEvent::Ended);
    }
    // Without a collection from outside: the original and `last` remain.
    let base = Instant::now();
    f.ctx.run_pending(base);
    for ms in [1_100, 1_200, 1_300] {
        f.ctx.run_pending(base + Duration::from_millis(ms));
    }
    assert_eq!((0..51).filter(|&i| alive(&media, i)).count(), 2);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Navigation and closing the tab drop the context.
#[test]
fn players_end_with_their_context() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run("{ const a = new Audio('s.mp4'); a.muted = true; a.loop = true; a.play(); }");
    f.ctx.run_pending(Instant::now());
    assert!(alive(&media, 0));
    drop(f);
    assert!(!alive(&media, 0));
}

/// The members are there before the first media element.
#[test]
fn media_members_exist_without_an_element() {
    let mut f = fixture();
    f.run(
        "const own = name => typeof Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, name);
         window.r = ['volume', 'play', 'currentTime'].map(own).join()",
    );
    assert_eq!(f.eval("r"), "object,object,object");
}

/// A MediaSource with one SourceBuffer, both listened to (`log`).
fn source(media: &Arc<FakeMedia>) -> Fixture {
    let mut f = media_fixture(media.clone());
    f.run(
        "var v = document.getElementById('v'); v.src = URL.createObjectURL(window.ms = new MediaSource());
         window.log = [];
         for (const t of ['sourceopen', 'sourceended', 'sourceclose']) ms.addEventListener(t, () => log.push(t));",
    );
    f.ctx.run_pending(Instant::now());
    f.run(
        "window.sb = ms.addSourceBuffer('video/mp4; codecs=\"avc1.64001f\"');
         for (const t of ['updatestart', 'update', 'updateend', 'abort', 'error'])
           sb.addEventListener(t, () => log.push(t + (sb.updating ? '*' : '')));
         window.attempt = what => { try { what(); return 'ok'; } catch (e) { return e.name; } };
         log.length = 0;",
    );
    f
}

#[test]
fn a_source_buffer_is_ready_when_it_says_so() {
    let mut f = source(&FakeMedia::new());
    f.run(
        "sb.addEventListener('updateend', () => { window.again = attempt(() => sb.appendBuffer(new Uint8Array(4))); }, { once: true });
         sb.appendBuffer(new Uint8Array(4)); log.push('returned');
         window.busy = attempt(() => sb.appendBuffer(new Uint8Array(4)));",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("busy + ' ' + again"), "InvalidStateError ok");
    assert_eq!(
        f.eval("log.join()"),
        "returned,updatestart*,update,updateend",
        "the later listener sees the next append"
    );
    // `abort()` ends the update under way.
    f.run("log.length = 0; sb.abort(); window.after = sb.updating;");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("after + ' ' + log.join()"), "false abort,updateend");
}

/// Seeking back or replaying appends to a source that had ended.
#[test]
fn an_ended_source_opens_again() {
    let media = FakeMedia::new();
    let mut f = source(&media);
    media.player(0).buffered.lock().unwrap().push((0.0, 7.5));
    f.run("sb.appendBuffer(new TextEncoder().encode('init'))");
    f.ctx.run_pending(Instant::now());
    f.run("ms.duration = 8; ms.endOfStream();");
    assert_eq!(f.eval("v.duration"), "NaN", "not before the metadata");
    let metadata = PlayerEvent::ReadyState(ReadyState::HaveMetadata);
    media.player(0).push(metadata);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("ms.duration + ' ' + v.duration"), "7.5 7.5");
    assert_eq!(f.eval("attempt(() => sb.abort())"), "InvalidStateError");
    assert_eq!(
        f.eval("attempt(() => sb.appendBuffer(new Uint8Array(4))) + ' ' + ms.readyState"),
        "ok open"
    );
    f.ctx.run_pending(Instant::now());
    f.run("ms.endOfStream()");
    assert_eq!(
        f.eval("attempt(() => sb.remove(0, 1)) + ' ' + ms.readyState"),
        "ok open"
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("log.filter(t => t.startsWith('source')).join()"),
        "sourceended,sourceopen,sourceopen"
    );
}

/// `mode`, `timestampOffset` and the duration, with Chrome's messages.
#[test]
fn append_modes_and_generated_timestamps() {
    let media = FakeMedia::new();
    let mut f = source(&media);
    let why = "window.why = what => { try { what(); return 'ok'; } catch (e) { return e.name + ': ' + e.message; } }; ";
    assert_eq!(f.eval("sb.mode + ' ' + ms.duration"), "segments NaN");
    f.run("sb.mode = 'sequence'; sb.timestampOffset = 3; sb.appendBuffer(new TextEncoder().encode('init half'));");
    // No duration stated: for ever.
    assert_eq!(
        f.eval("[sb.mode, sb.timestampOffset, ms.duration].join()"),
        "sequence,3,Infinity"
    );
    assert!(
        media
            .player(0)
            .calls()
            .contains(&"sequence true".to_owned())
    );
    f.ctx.run_pending(Instant::now());
    f.run(&format!(
        "{why} window.inside = [why(() => {{ sb.mode = 'segments'; }}), why(() => {{ sb.timestampOffset = 1; }}), sb.mode, sb.timestampOffset].join('|')"
    ));
    assert_eq!(
        f.eval("inside"),
        "InvalidStateError: Failed to set the 'mode' property on 'SourceBuffer': The mode may not be set while the SourceBuffer's append state is 'PARSING_MEDIA_SEGMENT'.\
         |InvalidStateError: Failed to set the 'timestampOffset' property on 'SourceBuffer': The timestamp offset may not be set while the SourceBuffer's append state is 'PARSING_MEDIA_SEGMENT'.\
         |sequence|3"
    );
    f.run("sb.abort(); sb.mode = 'segments'; sb.timestampOffset = 1;");
    assert_eq!(f.eval("sb.mode + sb.timestampOffset"), "segments1");

    f.run(&format!(
        "{why} var a = ms.addSourceBuffer('audio/mpeg');
         window.bare = [a.mode, why(() => {{ a.mode = 'segments'; }}), why(() => {{ a.mode = 'sequence'; }})].join('|')"
    ));
    assert_eq!(
        f.eval("bare"),
        "sequence|TypeError: Failed to set the 'mode' property on 'SourceBuffer': The mode value provided (segments) is invalid for a byte stream format that uses generated timestamps.|ok"
    );
}

#[test]
fn bytes_that_are_no_media_end_the_source() {
    let media = FakeMedia::new();
    let mut f = source(&media);
    media
        .player(0)
        .push(PlayerEvent::ReadyState(ReadyState::HaveMetadata));
    f.ctx.run_pending(Instant::now());
    media
        .player(0)
        .fail_append
        .store(2, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        f.eval("attempt(() => sb.appendBuffer(new Uint8Array(4)))"),
        "ok"
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("log.join()"),
        "updatestart*,error,updateend,sourceended"
    );
    assert_eq!(f.eval("ms.readyState + ' ' + v.error.code"), "ended 3");
}

/// The same before the metadata: the source never was one, and `play()` says
/// so. (BBC's player waits for that.)
#[test]
fn bytes_that_are_no_media_at_all_refuse_the_source() {
    let media = FakeMedia::new();
    let mut f = source(&media);
    f.run("v.muted = true; window.r = ''; v.play().catch(e => r = e.name); 0");
    media
        .player(0)
        .fail_append
        .store(2, std::sync::atomic::Ordering::SeqCst);
    f.run("sb.appendBuffer(new ArrayBuffer(100))");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("log.join()"),
        "updatestart*,error,updateend,sourceended,sourceclose"
    );
    assert_eq!(
        f.eval("[r, ms.readyState, v.error.code, v.networkState, ms.sourceBuffers.length].join()"),
        "NotSupportedError,closed,4,3,0"
    );
}

/// Loading something else closes the source; it can be attached again.
#[test]
fn a_detached_source_is_closed() {
    let mut f = source(&FakeMedia::new());
    f.run("v.removeAttribute('src'); v.load();");
    assert_eq!(
        f.eval("[ms.readyState, ms.sourceBuffers.length, attempt(() => sb.appendBuffer(new Uint8Array(4)))].join()"),
        "closed,0,InvalidStateError"
    );
    f.run("v.src = URL.createObjectURL(ms);");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("ms.readyState + ' ' + log.join()"),
        "open sourceclose,sourceopen"
    );
}

/// A video with these `<source>` children (`src`, `type`), and a log of the
/// events of all of them.
fn with_sources(media: &Arc<FakeMedia>, sources: &[(&str, &str)]) -> Fixture {
    let mut d = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("video", &[("id", "v"), ("muted", "")]);
    for (src, kind) in sources {
        d = d
            .open("source", &[("src", src), ("type", kind), ("class", src)])
            .close();
    }
    let mut d = d.close().close().close().finish();
    d.set_change_tracking(true);
    let mut f = fixture_with_media(d, media.clone());
    listen(&mut f);
    f.run(
        "v.addEventListener('error', () => log.push('error'));
         const hear = s => s.addEventListener('error', e => log.push(s.className + ' ' + e.bubbles + v.readyState));
         for (const s of v.children) hear(s);",
    );
    f
}

fn refuse(media: &Arc<FakeMedia>, player: usize) {
    let code = MediaErrorCode::SrcNotSupported;
    media
        .player(player)
        .push(PlayerEvent::Error(code, "no decoder".to_owned()));
}

/// Chromium's events for a source of an unsupported type, one whose file
/// turns out to be, and one that plays.
#[test]
fn the_next_source_is_tried_when_one_fails() {
    let media = FakeMedia::new();
    let mut f = with_sources(
        &media,
        &[
            ("a.webm", "video/webm"),
            ("b.mp4", "video/mp4"),
            ("c.mp4", "video/mp4"),
        ],
    );
    start(&mut f);
    f.run("var r = 'pending'; v.play().then(() => r = 'plays', e => r = e.name); 0");
    assert_eq!(f.eval("v.currentSrc"), "https://example.com/b.mp4");
    refuse(&media, 0);
    loaded(&media);
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.currentSrc"), "https://example.com/c.mp4");
    assert_eq!(
        f.eval("[r, v.paused, v.error, v.readyState].join()"),
        "plays,false,,4"
    );
    assert_eq!(
        f.eval("log.filter(e => e === 'loadstart' || / /.test(e) || e === 'error').join()"),
        "loadstart,a.webm false0,b.mp4 false0"
    );
    assert!(media.player(1).calls().contains(&"play".to_owned()));
    assert!(!alive(&media, 0));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// With every source refused the element has no error and `play()` waits: a
/// source added later is tried, the others not again.
#[test]
fn a_video_out_of_sources_waits_for_another() {
    let media = FakeMedia::new();
    let mut f = with_sources(&media, &[("a.webm", "video/webm"), ("b.mp4", "video/mp4")]);
    start(&mut f);
    refuse(&media, 0);
    f.ctx.run_pending(Instant::now());
    f.run("var r = 'pending'; v.play().then(() => r = 'plays', e => r = e.name); 0");
    f.ctx.run_pending(Instant::now());
    // (The page tells for each source of the parsed document.)
    let v = vnode(&f);
    f.ctx.media_inserted(v);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("[r, v.paused, v.error, v.networkState, v.readyState].join()"),
        "pending,false,,3,0"
    );
    assert_eq!(f.eval("log.includes('error')"), "false");
    assert_eq!(media.count(), 1);

    loaded(&media);
    f.run("log = []; const s = document.createElement('source'); s.src = 'c.mp4'; v.append(s); 0");
    f.ctx.media_inserted(v);
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.currentSrc"), "https://example.com/c.mp4");
    assert_eq!(f.eval("[r, v.readyState].join()"), "plays,4");
    assert_eq!(f.eval("log.some(e => / /.test(e))"), "false");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A `src` that does not play, and one that breaks while it does.
#[test]
fn a_src_fails_like_in_chrome() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    f.run("v.addEventListener('error', () => log.push('error')); v.muted = true;");
    start(&mut f);
    f.run("log = []; var r = ''; v.play().catch(e => r = e.name + ': ' + e.message); 0");
    refuse(&media, 0);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("[v.error.code, v.networkState, v.readyState, v.paused].join()"),
        "4,3,0,true"
    );
    assert_eq!(
        f.eval("r"),
        "NotSupportedError: Failed to load because no supported source was found."
    );
    assert_eq!(f.eval("log.join()"), "play,waiting,error,pause");
    // Its surface would cover the poster.
    assert!(!alive(&media, 0));
    f.run("v.play().catch(e => r = e.name + ': ' + e.message); 0");
    assert_eq!(
        f.eval("r"),
        "NotSupportedError: The element has no supported sources."
    );

    f.run("r = ''; v.load(); v.play().catch(e => r = e.name); 0");
    f.ctx.run_pending(Instant::now());
    let player = media.player(1);
    player.push(PlayerEvent::ReadyState(ReadyState::HaveCurrentData));
    player.push(PlayerEvent::Error(
        MediaErrorCode::Decode,
        "broken".to_owned(),
    ));
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("[r, v.error.code, v.networkState, v.readyState, v.paused].join()"),
        "AbortError,3,1,2,true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `decodingInfo` says what `canPlayType` and `isTypeSupported` say, of the
/// video and the audio.
#[test]
fn decoding_info_agrees_with_the_other_answers() {
    let mut f = media_fixture(FakeMedia::new());
    f.run(
        "var out = [];
         const size = { width: 640, height: 360, bitrate: 1e6, framerate: 30 };
         const good = { contentType: 'video/mp4; codecs=\"avc1.64001f\"', ...size }, bad = { contentType: 'video/mp4; codecs=\"av01.0.05M.08\"', ...size };
         const mute = { contentType: 'audio/webm; codecs=\"opus\"' };
         (async () => {
           for (const type of ['file', 'media-source'])
             for (const parts of [{ video: good }, { video: bad }, { video: good, audio: mute }])
               out.push((await navigator.mediaCapabilities.decodingInfo({ type, ...parts })).supported);
         })(); 0",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("out.join()"), "true,false,false,true,false,false");
}

/// A stream that ends before anything was known about it is an error, as in
/// Chromium.
#[test]
fn a_source_without_an_initialization_segment_fails_at_its_end() {
    let mut f = source(&FakeMedia::new());
    f.run("sb.appendBuffer(new Uint8Array(4));");
    f.ctx.run_pending(Instant::now());
    f.run("ms.endOfStream();");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.error.code + ' ' + ms.readyState"), "4 closed");
}

#[test]
fn media_source_objects_have_handler_attributes() {
    let mut f = source(&FakeMedia::new());
    f.run(
        "var got = [];
         ms.onsourceended = () => got.push('ended');
         sb.onupdatestart = sb.onupdateend = e => got.push(e.type);
         sb.appendBuffer(new TextEncoder().encode('init')); 0",
    );
    f.ctx.run_pending(Instant::now());
    f.run("ms.endOfStream(); 0");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("got.join()"), "updatestart,updateend,ended");
    assert_eq!(
        f.eval("ms.onsourceopen + typeof ms.onsourceended"),
        "nullfunction"
    );
}

/// The checks and defaults of Chromium.
#[test]
fn media_members_check_like_chromium() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(
        "var log = []; var v = document.createElement('video');
         var why = f => { try { return String(f()); } catch (e) { return e.name + ': ' + e.message; } };
         v.onratechange = () => log.push(v.playbackRate + ' ' + v.defaultPlaybackRate); 0",
    );
    let rate = "Failed to set the 'playbackRate' property on 'HTMLMediaElement'";
    for (js, want) in [
        ("v.playbackRate = 17".to_owned(), format!("NotSupportedError: {rate}: The provided playback rate (17) is not in the supported playback range.")),
        ("v.playbackRate = NaN".to_owned(), format!("TypeError: {rate}: The provided double value is non-finite.")),
        ("(v.defaultPlaybackRate = 20, v.defaultPlaybackRate)".to_owned(), "1".to_owned()),
        ("(v.currentTime = -1, v.currentTime)".to_owned(), "-1".to_owned()),
        ("v.buffered.start(0)".to_owned(), "IndexSizeError: Failed to execute 'start' on 'TimeRanges': The index provided (0) is greater than or equal to the maximum bound (0).".to_owned()),
        ("[v.webkitDecodedFrameCount, v.webkitDroppedFrameCount, v.webkitAudioDecodedByteCount, v.webkitVideoDecodedByteCount].join()".to_owned(), "0,0,0,0".to_owned()),
        ("new MediaSource().setLiveSeekableRange(0, 1)".to_owned(), "InvalidStateError: Failed to execute 'setLiveSeekableRange' on 'MediaSource': The MediaSource's readyState is not 'open'.".to_owned()),
        ("new MediaSource().addSourceBuffer('')".to_owned(), "TypeError: Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided is empty".to_owned()),
        ("Object.keys(Object.getOwnPropertyDescriptors(VideoPlaybackQuality.prototype)).includes('totalFrameDelay')".to_owned(), "false".to_owned()),
    ] {
        assert_eq!(f.eval(&format!("why(() => {js})")), want, "{js}");
    }
    f.run("v.playbackRate = 2; v.playbackRate = 2; v.defaultPlaybackRate = 3; 0");
    f.ctx.run_pending(Instant::now());
    f.run("v.src = '/clip.mp4'; 0");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.join()"), "2 3,2 3,3 3");
    assert_eq!(
        f.eval("[v.webkitDecodedFrameCount, v.webkitDroppedFrameCount, v.webkitAudioDecodedByteCount, v.webkitVideoDecodedByteCount].join()"),
        "10,1,3000,90000"
    );
    // At a rate of 0 the media stands, but is not paused.
    f.run("v.muted = true; v.play(); v.playbackRate = 0; 0");
    f.ctx.run_pending(Instant::now());
    let player = media.player(0);
    assert_eq!(f.eval("v.paused + ' ' + v.playbackRate"), "false 0");
    assert!(!player.playing.load(std::sync::atomic::Ordering::SeqCst));
    f.run("v.playbackRate = 1; 0");
    assert!(player.playing.load(std::sync::atomic::Ordering::SeqCst));
}

/// `enter`, `exit` and `cuechange` at the times of the cues; a list tells
/// about its tracks.
#[test]
fn text_track_cues_follow_the_media() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    f.run(
        "var got = []; v.muted = true;
         for (const type of ['change', 'addtrack', 'removetrack']) v.textTracks['on' + type] = e => got.push(type + (e.track ? ' ' + e.track.label : ''));
         var t = v.addTextTrack('metadata', 'A');
         t.oncuechange = () => got.push('cues ' + (t.activeCues && [...t.activeCues].map(c => c.text)));
         for (const [a, b, text] of [[1, 3, 'x'], [2, 4, 'y'], [8, 9, 'z']]) { const c = new VTTCue(a, b, text); c.onenter = c.onexit = e => got.push(e.type + ' ' + c.text); t.addCue(c); }
         var el = document.createElement('track'); el.label = 'B'; v.append(el); v.play(); 0",
    );
    let player = media.player(0);
    let mut clock = Instant::now();
    let mut at = |f: &mut Fixture, seconds: f64| {
        *player.current.lock().unwrap() = seconds;
        clock += Duration::from_secs(1);
        f.ctx.run_pending(clock);
        f.ctx.run_pending(clock);
        assert!(f.errors().is_empty(), "{:?}", f.errors());
        f.eval("got.splice(0).join('|')")
    };
    assert_eq!(at(&mut f, 0.5), "addtrack A|change|addtrack B");
    assert_eq!(at(&mut f, 2.5), "enter x|enter y|cues x,y");
    assert_eq!(at(&mut f, 3.5), "exit x|cues y");
    f.run("t.mode = 'disabled'; el.remove(); 0");
    assert_eq!(at(&mut f, 3.6), "change|exit y|cues null|removetrack B");
    assert_eq!(f.eval("String(t.activeCues)"), "null");
}

/// A `default` `<track>` loads its file, and the page gets the cues to draw
/// at their times, not before the first play; the caption button turns them
/// off.
#[test]
fn track_files_reach_the_page() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    f.run(
        "var got = []; v.muted = true;
         var el = document.createElement('track'); el.default = true;
         el.src = URL.createObjectURL(new Blob(['WEBVTT\\n\\nSTYLE\\n::cue{color:red}\\n\\na\\n00:00.000 --> 00:02.000 line:3,end\\n<b>x</b>']));
         el.onload = el.onerror = e => got.push(e.type + el.readyState + el.track.mode + el.track.cues.length);
         v.append(el); v.textTracks; 0",
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.eval("got.length") == "0" && Instant::now() < deadline {
        f.ctx.run_pending(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(f.eval("got.join()"), "load2showing1");
    assert!(f.host.borrow().cues.iter().all(|(_, s)| s.cues.is_empty()));

    *media.player(0).current.lock().unwrap() = 1.0;
    f.run("v.play(); 0");
    f.ctx.run_pending(Instant::now());
    let node = vnode(&f);
    {
        let host = f.host.borrow();
        let (element, shown) = host.cues.last().expect("cues");
        assert_eq!(*element, node);
        assert!(shown.on);
        assert_eq!(shown.styles, ["::cue{color:red}"]);
        assert_eq!(shown.cues.len(), 1);
        assert_eq!(shown.cues[0].text, "<b>x</b>");
        let settings = shown.cues[0].settings;
        assert_eq!(settings.line, Some(3.0));
        assert_eq!(settings.line_align, lumen_common::webvtt::Anchor::End);
        assert_eq!(settings.position, None);
    }
    f.ctx
        .media_control(node, lumen_common::script::MediaControl::NextCaptions);
    assert_eq!(f.eval("el.track.mode"), "disabled");
    let host = f.host.borrow();
    let (_, shown) = host.cues.last().expect("cues");
    assert!(!shown.on && shown.cues.is_empty());
}

/// `decodingInfo()` reads its dictionary as Web IDL says (Chromium's words).
#[test]
fn decoding_info_checks_its_configuration() {
    let mut f = media_fixture(FakeMedia::new());
    f.run(
        "var out = []; var ok = { contentType: 'video/mp4; codecs=\"avc1.64001f\"', width: 640, height: 360, bitrate: 1e6, framerate: 30 };
         (async () => {
           for (const c of [undefined, {}, { type: 'file' }, { type: 'x', video: ok }, { type: 'file', video: { ...ok, contentType: 'foo' } }, { type: 'file', video: { ...ok, framerate: 0 } },
             { type: 'file', video: { contentType: 'video/mp4' } }, { type: 'file', video: { ...ok, contentType: 'video/mp4' } }, { type: 'file', video: { ...ok, transferFunction: 'pq' } }, { type: 'file', video: ok }])
             out.push(await (c ? navigator.mediaCapabilities.decodingInfo(c) : navigator.mediaCapabilities.decodingInfo()).then(r => Object.keys(r)[0] + r.supported, e => e.message.replace(/^.*?'MediaCapabilities': /, '')));
         })(); 0",
    );
    f.ctx.run_pending(Instant::now());
    let want = [
        "1 argument required, but only 0 present.",
        "Failed to read the 'type' property from 'MediaDecodingConfiguration': Required member is undefined.",
        "The configuration dictionary has neither |video| nor |audio| specified and needs at least one of them.",
        "Failed to read the 'type' property from 'MediaDecodingConfiguration': The provided value 'x' is not a valid enum value of type MediaDecodingType.",
        "The video configuration dictionary is not valid.",
        "The video configuration dictionary is not valid.",
        "Failed to read the 'video' property from 'MediaConfiguration': Failed to read the 'bitrate' property from 'VideoConfiguration': Required member is undefined.",
        "powerEfficientfalse",
        "powerEfficientfalse",
        "powerEfficienttrue",
    ];
    assert_eq!(f.eval("out.join('\\n')"), want.join("\n"));
}

/// `abort()` is refused while a `remove()` runs, not after it.
#[test]
fn abort_is_allowed_after_a_remove() {
    let media = FakeMedia::new();
    let mut f = source(&media);
    f.run("sb.appendBuffer(new TextEncoder().encode('init'))");
    f.ctx.run_pending(Instant::now());
    f.run("ms.duration = 8; sb.remove(0, 1)");
    assert_eq!(f.eval("attempt(() => sb.abort())"), "InvalidStateError");
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("sb.updating + ' ' + attempt(() => sb.abort())"),
        "false ok"
    );
}

/// A `<source>` in a video that is in no document starts it.
#[test]
fn sources_start_a_detached_video() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(
        "window.d = document.createElement('video'); const s = document.createElement('source');
         s.src = 'https://example.com/d.mp4'; d.append(s); 0",
    );
    let videos = std::mem::take(&mut f.host.borrow_mut().detached_sources);
    assert_eq!(videos.len(), 1);
    f.ctx.media_inserted(videos[0]);
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("d.readyState + ' ' + d.currentSrc"),
        "4 https://example.com/d.mp4"
    );
}

/// Chromium's states and events: a `<source>` counts from its insertion, a
/// new load silences the events of the one before.
#[test]
fn loads_empty_what_was_just_given() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    f.run(
        "window.log = []; window.d = document.createElement('video');
         for (const t of ['loadstart', 'emptied', 'abort']) d.addEventListener(t, () => log.push(t));
         log.push(d.networkState); d.innerHTML = '<source src=\"https://example.com/d.mp4\">';
         log.push(d.networkState); d.load(); d.load(); log.push(d.networkState); 0",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("log.join()"), "0,3,3,emptied,loadstart");
    f.run(
        "log = []; let first = true;
         d.addEventListener('abort', () => { if (first) { first = false; log.push('again'); d.load(); } });
         d.load(); 0",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("log.join()"),
        "abort,again,abort,emptied,loadstart"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// What `preload="none"` held back starts with `play()` or another `preload`,
/// without the events of a new load.
#[test]
fn a_deferred_load_goes_on_quietly() {
    for start in [
        "d.play()",
        "d.preload = 'metadata'",
        "d.removeAttribute('preload')",
    ] {
        let media = FakeMedia::new();
        loaded(&media);
        let mut f = media_fixture(media.clone());
        f.run(
            "window.log = []; window.d = document.createElement('video'); d.muted = true;
             d.preload = 'none'; d.src = 'https://example.com/d.mp4';
             for (const t of ['loadstart', 'emptied', 'abort', 'suspend', 'loadedmetadata'])
               d.addEventListener(t, () => log.push(t)); 0",
        );
        f.ctx.run_pending(Instant::now());
        assert_eq!(f.eval("log.join() + d.networkState"), "loadstart,suspend1");
        assert_eq!(media.count(), 0);
        f.run(&format!("{start}; log.push(d.networkState); 0"));
        f.ctx.run_pending(Instant::now());
        f.ctx.run_pending(Instant::now());
        assert_eq!(
            f.eval("log.join()"),
            "loadstart,suspend,2,loadedmetadata,suspend",
            "{start}"
        );
        assert_eq!(media.count(), 1, "{start}");
    }
}

/// Without a source yet, `play()` waits for one.
#[test]
fn play_waits_for_a_source() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(
        "window.r = 'pending'; window.d = document.createElement('video'); d.muted = true;
         d.play().then(() => r = 'plays', e => r = e.name); 0",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("r + ' ' + d.paused"), "pending false");
    f.run("d.src = 'https://example.com/d.mp4'");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("r"), "plays");
}

/// What lets a page ask for more than usual.
fn gesture(f: &mut Fixture, node: NodeId) {
    let press = DomEvent {
        event_type: "mousedown",
        ..click()
    };
    f.ctx.dispatch_event(EventTarget::Node(node), &press);
}

const PICTURE: &str = "\
    window.said = []; window.v = document.getElementById('v');
    for (const type of ['enterpictureinpicture', 'leavepictureinpicture'])
      v.addEventListener(type, e => said.push([type.slice(0, 5), e instanceof PictureInPictureEvent, e.bubbles, e.isTrusted,
        e.pictureInPictureWindow.width, document.pictureInPictureElement === v].join(' ')));
    window.ask = () => v.requestPictureInPicture().then(w => { window.w = w; said.push('window ' + w.width + 'x' + w.height); }, e => said.push(e.name + ': ' + e.message.split(': ')[1]));
    window.told = () => said.splice(0).join();";

/// Picture-in-picture: who may have the window, and the order of what
/// happens (as measured in Chromium).
#[test]
fn picture_in_picture_goes_like_in_chrome() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    f.run(PICTURE);
    assert_eq!(f.eval("document.pictureInPictureEnabled"), "true");
    f.run("ask()");
    assert_eq!(
        f.eval("told()"),
        "InvalidStateError: Metadata for the video element are not loaded yet."
    );
    loaded(&media);
    start(&mut f);
    f.run("v.disablePictureInPicture = true; ask()");
    assert_eq!(
        f.eval("told()"),
        "InvalidStateError: \"disablePictureInPicture\" attribute is present."
    );
    f.run("v.disablePictureInPicture = false; ask()");
    assert_eq!(
        f.eval("told()"),
        "NotAllowedError: Must be handling a user gesture if there isn't already an element in Picture-in-Picture."
    );
    f.run("document.exitPictureInPicture().catch(e => said.push(e.name))");
    assert_eq!(f.eval("told()"), "InvalidStateError");
    assert!(f.host.borrow().pictures.is_empty());

    let v = vnode(&f);
    gesture(&mut f, v);
    // (The gesture is used up.)
    f.run("ask(); ask()");
    assert_eq!(f.host.borrow().pictures, [Some(v)]);
    assert!(f.eval("told()").starts_with("NotAllowedError: Must be"));
    let shown = |width, height| PictureInPictureNews::Shown { width, height };
    f.ctx.picture_in_picture(shown(400, 225));
    assert_eq!(
        f.eval("told()"),
        "enter true true true 400 true,window 400x225"
    );
    assert_eq!(
        f.eval("v.requestPictureInPicture() instanceof Promise"),
        "true"
    );
    f.run("w.onresize = () => said.push('resize ' + w.width)");
    f.ctx.picture_in_picture(shown(400, 225));
    f.ctx.picture_in_picture(shown(320, 180));
    assert_eq!(f.eval("told()"), "resize 320");

    f.run("document.exitPictureInPicture().then(() => said.push('left'))");
    assert_eq!(f.host.borrow().pictures, [Some(v), None]);
    assert_eq!(f.eval("told()"), "leave true true true 0 false,left");

    // Closed by the user, who wants no more of it.
    f.run("v.muted = true; v.play()");
    f.ctx.run_pending(Instant::now());
    gesture(&mut f, v);
    f.run("ask()");
    f.ctx.picture_in_picture(shown(400, 225));
    f.ctx.picture_in_picture(PictureInPictureNews::TogglePlay);
    assert_eq!(f.eval("v.paused"), "true");
    f.ctx.picture_in_picture(PictureInPictureNews::TogglePlay);
    assert_eq!(f.eval("v.paused"), "false");
    f.run("told()");
    f.ctx
        .picture_in_picture(PictureInPictureNews::Closed { pause: true });
    assert_eq!(
        f.eval("told() + ' ' + v.paused"),
        "leave true true true 0 false true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// The attribute ends it, and a shadow tree shows only its host.
#[test]
fn picture_in_picture_ends_with_the_attribute() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    f.run(PICTURE);
    let v = vnode(&f);
    f.run(
        "window.host = document.createElement('div'); document.body.append(host);
         window.root = host.attachShadow({ mode: 'open' }); root.append(v);",
    );
    f.ctx.media_inserted(v);
    f.ctx.run_pending(Instant::now());
    gesture(&mut f, v);
    f.run("ask()");
    f.ctx.picture_in_picture(PictureInPictureNews::Shown {
        width: 400,
        height: 225,
    });
    assert_eq!(
        f.eval(
            "[document.pictureInPictureElement === host, root.pictureInPictureElement === v].join()"
        ),
        "true,true"
    );
    f.run("said.length = 0; v.disablePictureInPicture = true");
    assert_eq!(f.eval("told()"), "leave true true true 0 false");
    assert_eq!(f.host.borrow().pictures.last(), Some(&None));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// The speed button of the controls goes through Chrome's speeds.
#[test]
fn the_speed_button_takes_the_next_speed() {
    let media = FakeMedia::new();
    loaded(&media);
    let mut f = media_fixture(media.clone());
    listen(&mut f);
    start(&mut f);
    let v = vnode(&f);
    let mut seen = Vec::new();
    for _ in 0..6 {
        f.ctx.media_control(v, MediaControl::NextSpeed);
        seen.push(f.eval("v.playbackRate"));
    }
    assert_eq!(seen, ["1.25", "1.5", "1.75", "2", "0.25", "0.5"]);
    f.run("v.playbackRate = 3");
    f.ctx.media_control(v, MediaControl::NextSpeed);
    assert_eq!(f.eval("v.playbackRate"), "0.25");
}

/// Chrome counts microseconds in 64 bits: what reaches the end of them never
/// ends (Twitch's live streams).
#[test]
fn the_longest_duration_is_endless() {
    let media = FakeMedia::new();
    let mut f = media_fixture(media.clone());
    start(&mut f);
    let player = media.player(0);
    player.push(PlayerEvent::Duration(9_223_372_036_854.775));
    player.push(PlayerEvent::ReadyState(ReadyState::HaveMetadata));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.duration"), "Infinity");
}
