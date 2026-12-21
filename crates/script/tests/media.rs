//! Media API acceptance: HTMLMediaElement state machine, autoplay policy,
//! MSE objects. A scripted `FakeMedia` supplies the player.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::geom::Point;
use lumen_common::media::{PlayerEvent, ReadyState};
use lumen_common::msg::{EngineEvent, Modifiers, MouseButton};
use lumen_common::script::{DomEvent, EventDetail, EventTarget, MouseDetail};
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

    f.run("v.currentTime = 5");
    assert_eq!(
        f.eval("log.join(',')"),
        "loadstart,durationchange,resize,loadedmetadata,loadeddata,canplay,canplaythrough,suspend,seeking,timeupdate"
    );
    assert_eq!(f.eval("v.currentTime"), "5");
    let player = media.player(0);
    player.push(PlayerEvent::Seeked);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.seeking"), "false");
    assert_eq!(f.eval("log.slice(-2).join(',')"), "seeked,timeupdate");

    // `ended` stops the element; `loop` restarts from zero.
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.ended"), "true");
    assert_eq!(f.eval("log.includes('ended')"), "true");
    f.run("v.loop = true");
    player.push(PlayerEvent::Ended);
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.ended"), "false");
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
           sb.appendBuffer(new Uint8Array([1, 2, 3, 4]));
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

    // QuotaExceededError from the player: thrown, then error + updateend.
    media
        .player(0)
        .fail_append
        .store(1, std::sync::atomic::Ordering::SeqCst);
    f.run("try { sb.appendBuffer(new Uint8Array([9])); window.q = 'no'; } catch (e) { window.q = e.name; }");
    assert_eq!(f.eval("q"), "QuotaExceededError");
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("sbLog.slice(-2).join(',')"), "error,updateend");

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
    let due = f.ctx.next_wakeup().expect("an active player is polled");
    assert!(due <= ran + Duration::from_millis(40), "{:?}", due - ran);
    std::thread::sleep(due.saturating_duration_since(Instant::now()));
    assert!(f.ctx.next_wakeup().is_some_and(|t| t <= Instant::now()));
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("v.duration"), "10");
}
