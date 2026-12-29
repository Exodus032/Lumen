//! Media streams from script, over the real media engine with the fake
//! capture devices: devices, constraints and settings as Chrome's fake
//! devices have them, tracks and streams, `srcObject`, canvas capture, Web
//! Audio nodes and recordings, and what releases a device.
//!
//! Everything waits for an outcome, never for a time; elements stay muted.

mod support;

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::EngineServices;
use lumen_common::fakes::MapFetcher;
use lumen_common::permissions::{
    Answer, CaptureCallback, CaptureRequest, ClipboardCallback, DeviceServices, DevicesCallback,
    FormatsCallback, GeoError, MediaDevice, MediaKind, PermissionName, PermissionStore,
    PositionCallback,
};
use lumen_common::script::ScriptService as _;
use lumen_common::tracks::TrackSource;
use lumen_media::capture::fake;
use lumen_script::ScriptEngine;
use support::*;

const ORIGIN: &str = "https://example.com";

type Listener = Arc<dyn Fn() + Send + Sync>;

/// The fake devices of `lumen_media`, with what the page opened and a second
/// microphone that can be plugged in.
#[derive(Default)]
struct Devices {
    opened: Mutex<Vec<Arc<TrackSource>>>,
    more: Mutex<Vec<MediaDevice>>,
    listener: Mutex<Option<Listener>>,
    formats: AtomicUsize,
}

impl Devices {
    fn in_use(&self) -> usize {
        let opened = self.opened.lock().unwrap();
        opened.iter().filter(|s| s.in_use()).count()
    }
}

impl DeviceServices for Devices {
    fn locate(&self, _: bool, _: Option<Duration>, done: PositionCallback) {
        done(Err(GeoError::Timeout));
    }

    fn media_devices(&self, done: DevicesCallback) {
        let mut list = fake::devices();
        list.extend(self.more.lock().unwrap().iter().cloned());
        done(list);
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        done(None);
    }

    fn camera_formats(&self, id: &str, done: FormatsCallback) {
        self.formats.fetch_add(1, Ordering::SeqCst);
        done(fake::camera_formats(id));
    }

    fn capture(&self, request: CaptureRequest, done: CaptureCallback) {
        let result = fake::open(request);
        if let Ok(source) = &result {
            self.opened.lock().unwrap().push(Arc::clone(source));
        }
        done(result);
    }

    fn watch_media_devices(&self, changed: Listener) -> Option<Box<dyn Any + Send>> {
        *self.listener.lock().unwrap() = Some(changed);
        Some(Box::new(()))
    }
}

struct Page {
    f: Fixture,
    devices: Arc<Devices>,
    store: Arc<PermissionStore>,
}

/// A document that may use the camera and microphone.
fn page() -> Page {
    let p = page_undecided();
    let names = [PermissionName::Camera, PermissionName::Microphone];
    p.store.answer(ORIGIN, &names, Answer::Allow, 0);
    p
}

fn page_undecided() -> Page {
    let devices = Arc::new(Devices::default());
    let store = PermissionStore::in_memory();
    let engine = ScriptEngine::new()
        .with_permissions(store.clone())
        .with_devices(devices.clone());
    const CLIP: &[u8] = include_bytes!("../../media/tests/data/late-video.mp4");
    let fetcher = MapFetcher::new()
        .with("https://example.com/clip.mp4", "video/mp4", CLIP)
        .with("https://other.example/clip.mp4", "video/mp4", CLIP);
    let mut f = fixture_with(&engine, doc(), fetcher);
    let canvas = f.canvas.clone();
    let services = EngineServices {
        media: Arc::new(lumen_media::MediaEngine::new()),
        canvas: canvas.clone(),
        ..services(f.style.clone(), f.fetcher.clone())
    };
    f.host.borrow_mut().canvas = Some(canvas);
    f.host.borrow_mut().prompts = true;
    f.ctx = engine.create_context(f.host.clone(), &services);
    f.services = services;
    f.run(
        "const J = JSON.stringify, md = navigator.mediaDevices;\n\
         const err = e => e.name + ':' + (e.constraint ?? '') + ':' + e.message;\n\
         const sleep = ms => new Promise(r => setTimeout(r, ms));",
    );
    Page { f, devices, store }
}

impl Page {
    /// Run `body` (of an async function) and wait for what it returns.
    fn answer(&mut self, body: &str) -> String {
        self.f.run(&format!(
            "globalThis.__out = undefined;\n\
             (async () => {{ {body} }})().then(v => {{ __out = '=' + (typeof v === 'string' ? v : J(v)); }}, e => {{ __out = '!' + err(e); }});"
        ));
        self.wait("globalThis.__out !== undefined");
        self.f.eval("__out").split_off(1)
    }

    /// [`Self::answer`] of a body that must end well.
    fn setup(&mut self, body: &str) {
        assert_eq!(self.answer(&format!("{body}; return ''")), "");
    }

    /// Run pending work until `expr` holds.
    fn wait(&mut self, expr: &str) {
        for _ in 0..400 {
            for _ in 0..10 {
                self.f.ctx.run_pending(Instant::now());
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.f.eval(expr) == "true" {
                return;
            }
        }
        panic!("never: {expr}; errors: {:?}", self.f.errors());
    }
}

#[test]
fn devices_have_chromes_order_names_and_groups_after_the_grant() {
    let mut p = page_undecided();
    assert_eq!(
        p.answer("return (await md.enumerateDevices()).map(d => [d.kind, d.deviceId, d.label, d.groupId].join())"),
        r#"["audioinput,,,","videoinput,,,","audiooutput,,,"]"#
    );
    assert_eq!(
        p.devices.formats.load(Ordering::SeqCst),
        0,
        "no camera is asked before the grant"
    );
    let mut p = page();
    assert_eq!(
        p.answer("return (await md.enumerateDevices()).map(d => d.kind + ':' + d.label)"),
        r#"["audioinput:Fake Default Audio Input","audioinput:Fake Audio Input 1","audioinput:Fake Audio Input 2","videoinput:fake_device_0","audiooutput:Fake Default Audio Output","audiooutput:Fake Audio Output 1","audiooutput:Fake Audio Output 2"]"#
    );
    assert_eq!(
        p.answer(
            "const d = await md.enumerateDevices(), v = d[3], c = v.getCapabilities();\n\
             return [d[0].deviceId, v.deviceId.length, v.groupId.length, new Set(d.map(x => x.groupId)).size, c.deviceId === v.deviceId, c.groupId === v.groupId, c.width, c.frameRate, c.resizeMode]"
        ),
        r#"["default",64,64,7,true,true,{"max":3840,"min":1},{"max":20,"min":0},["none","crop-and-scale"]]"#
    );
}

/// The outcomes of `ref1.js` in headless Chromium with its fake devices.
#[test]
fn constraints_choose_what_chrome_chooses() {
    let mut p = page();
    let mut settings = |constraints: &str| {
        p.answer(&format!(
            "const s = await md.getUserMedia({constraints}), t = s.getTracks()[0], g = t.getSettings();\n\
             t.stop(); return [g.width, g.height, g.frameRate, g.resizeMode].join()"
        ))
    };
    for (video, want) in [
        ("true", "640,480,20,none"),
        ("{ width: 1280, height: 720 }", "1280,720,20,none"),
        ("{ width: { exact: 641 } }", "641,361,20,crop-and-scale"),
        ("{ width: { max: 100 } }", "96,96,20,none"),
        (
            "{ width: { min: 1000 }, height: { ideal: 100 } }",
            "1000,100,20,crop-and-scale",
        ),
        ("{ frameRate: { max: 5 } }", "640,480,5,none"),
        ("{ aspectRatio: 1 }", "480,480,20,crop-and-scale"),
        ("{ width: 100, height: 700 }", "100,700,20,crop-and-scale"),
        ("{ resizeMode: 'none', width: 500 }", "640,480,20,none"),
        (
            "{ resizeMode: 'crop-and-scale', width: 500 }",
            "500,375,20,crop-and-scale",
        ),
        (
            "{ advanced: [{ width: 5000 }, { height: 240 }] }",
            "320,240,20,none",
        ),
        ("{ width: -5 }", "3840,2160,20,none"),
        ("{ height: 200 }", "267,200,20,crop-and-scale"),
    ] {
        assert_eq!(settings(&format!("{{ video: {video} }}")), want, "{video}");
    }
    for (constraints, constraint) in [
        ("{ video: { width: { min: 9000 } } }", "width"),
        ("{ video: { frameRate: { min: 90 } } }", "frameRate"),
        ("{ video: { deviceId: { exact: 'nope' } } }", "deviceId"),
        ("{ video: { facingMode: { exact: 'user' } } }", "facingMode"),
        ("{ audio: { sampleSize: { exact: 8 } } }", "sampleSize"),
    ] {
        assert_eq!(
            settings(constraints),
            format!("OverconstrainedError:{constraint}:")
        );
    }
    assert_eq!(
        p.devices.in_use(),
        0,
        "a request that fails or stops leaves no device open"
    );
}

#[test]
fn requests_fail_like_chromes() {
    let mut p = page();
    let mut error = |c: &str| p.answer(&format!("await md.getUserMedia({c})"));
    let what = "TypeError::Failed to execute 'getUserMedia' on 'MediaDevices': ";
    assert_eq!(
        error(""),
        format!("{what}At least one of audio and video must be requested")
    );
    assert_eq!(
        error("3"),
        format!("{what}The provided value is not of type 'UserMediaStreamConstraints'.")
    );
    assert_eq!(
        error("{ video: { pan: { exact: 1 } } }"),
        format!("{what}Mandatory pan constraints are not supported")
    );
    let mut p = page_undecided();
    p.f.run("md.getUserMedia({ video: true }).catch(e => { globalThis.no = err(e); });");
    for _ in 0..4 {
        p.f.ctx.run_pending(Instant::now());
    }
    p.store
        .answer(ORIGIN, &[PermissionName::Camera], Answer::Block, 0);
    p.wait("globalThis.no !== undefined");
    assert_eq!(p.f.eval("no"), "NotAllowedError::Permission denied");
    assert!(p.devices.opened.lock().unwrap().is_empty());
}

/// Whatever a page does to its builtins, it learns of devices only what it
/// may at that moment.
#[test]
fn a_request_shows_no_device_before_the_grant() {
    const SPY: &str = "{ const { apply } = Reflect, isArray = Array.isArray;\n\
         globalThis.seen = ''; let busy = false;\n\
         const note = (v, deep) => { if (typeof v === 'string') seen += v + '|'; else if (v && typeof v === 'object' && deep < 3) for (const k in v) note(v[k], deep + 1); };\n\
         const look = (...all) => { if (busy) return; busy = true; try { for (let i = 0; i < all.length; i++) note(all[i], 0); } finally { busy = false; } };\n\
         for (const [o, names] of [[Array.prototype, ['map', 'some', 'filter', 'push', 'forEach', 'includes']], [Promise.prototype, ['then']]]) for (const k of names) {\n\
           const f = o[k]; o[k] = function (...a) { look(this, a); const r = apply(f, this, a); look(r); return r; }; }\n\
         const then = Promise.prototype.then;\n\
         Promise.prototype.then = function (f, g) { return apply(then, this, [typeof f === 'function' ? v => { look(v); return f(v); } : f, g]); };\n\
         for (let i = 0; i < 8; i++) Object.defineProperty(Array.prototype, i, { configurable: true, get() {}, set(v) { look(v); Object.defineProperty(this, i, { value: v, writable: true, enumerable: true, configurable: true }); } });\n\
       }";
    let mut p = page_undecided();
    p.f.run(SPY);
    p.f.run(
        "md.getUserMedia({ audio: true, video: true }).catch(e => { globalThis.no = err(e); });",
    );
    for _ in 0..8 {
        p.f.ctx.run_pending(Instant::now());
    }
    let names = "[/fake/i.test(seen), /[0-9a-f]{64}/.test(seen)].join()";
    assert_eq!(p.f.eval(names), "false,false", "{}", p.f.eval("seen"));
    let both = [PermissionName::Camera, PermissionName::Microphone];
    p.store.answer(ORIGIN, &both, Answer::Block, 0);
    p.wait("globalThis.no !== undefined");
    assert_eq!(p.f.eval("no"), "NotAllowedError::Permission denied");
    assert_eq!(p.f.eval(names), "false,false", "{}", p.f.eval("seen"));
    // One kind allowed says nothing of the other.
    p.store
        .answer(ORIGIN, &[PermissionName::Microphone], Answer::Allow, 0);
    p.f.run(
        "md.getUserMedia({ audio: true }).then(s => { globalThis.got = s.getTracks()[0].label; });",
    );
    p.wait("globalThis.got !== undefined");
    assert_eq!(p.f.eval("got"), "Fake Default Audio Input");
    assert_eq!(p.f.eval("/fake_device/.test(seen)"), "false");
}

#[test]
fn a_device_closes_with_its_last_track_its_permission_and_its_document() {
    let mut p = page();
    p.setup(
        "globalThis.s = await md.getUserMedia({ audio: true, video: true });\n\
         globalThis.log = [];\n\
         s.oninactive = () => log.push('inactive');\n\
         for (const t of s.getTracks()) t.onended = () => log.push('ended ' + t.kind);\n\
         globalThis.copy = s.getVideoTracks()[0].clone()",
    );
    assert_eq!(p.devices.in_use(), 2);
    p.f.run("s.getVideoTracks()[0].stop();");
    assert_eq!(p.devices.in_use(), 2, "the clone still runs");
    p.f.run("copy.stop();");
    assert_eq!(p.devices.in_use(), 1);
    // Taken back by the user: the microphone's track ends by itself.
    p.store
        .answer(ORIGIN, &[PermissionName::Microphone], Answer::Block, 0);
    p.wait("log.includes('inactive')");
    assert_eq!(p.f.eval("log.join()"), "ended audio,inactive");
    assert_eq!(p.devices.in_use(), 0);
    // A document that goes takes its devices along.
    p.store
        .answer(ORIGIN, &[PermissionName::Microphone], Answer::Allow, 0);
    p.setup("globalThis.keep = await md.getUserMedia({ audio: true })");
    assert_eq!(p.devices.in_use(), 1);
    drop(p.f);
    assert_eq!(p.devices.in_use(), 0);
}

#[test]
fn applied_constraints_change_the_pictures() {
    let mut p = page();
    let got = p.answer(
        "const t = (await md.getUserMedia({ video: { width: 320, height: 240 } })).getVideoTracks()[0];\n\
         const out = [];\n\
         for (const c of [{ width: 160 }, { width: { exact: 200 }, height: { exact: 100 } }, { width: { exact: 5000 } }, { aspectRatio: 2 }, {}, { frameRate: 5 }]) {\n\
           await t.applyConstraints(c).catch(e => out.push(err(e)));\n\
           const g = t.getSettings(); out.push([g.width, g.height, g.frameRate, g.resizeMode, J(t.getConstraints())].join());\n\
         }\n\
         t.stop();\n\
         await t.applyConstraints({}).catch(e => out.push(err(e)));\n\
         return out.join('\\n')",
    );
    let want = r#"160,120,20,crop-and-scale,{"width":160}
200,100,20,crop-and-scale,{"height":{"exact":100},"width":{"exact":200}}
OverconstrainedError:width:Cannot satisfy constraints
200,100,20,crop-and-scale,{"height":{"exact":100},"width":{"exact":200}}
320,160,20,crop-and-scale,{"aspectRatio":2}
320,160,20,crop-and-scale,{}
320,240,5,none,{"frameRate":5}
OverconstrainedError::The track is not connected to any source"#;
    assert_eq!(got, want);
}

#[test]
fn an_element_plays_a_stream_and_follows_its_tracks() {
    let mut p = page();
    p.setup(
        "globalThis.ev = []; globalThis.v = document.createElement('video'); v.muted = true;\n\
         for (const n of ['loadstart', 'durationchange', 'resize', 'loadedmetadata', 'loadeddata', 'canplay', 'canplaythrough', 'play', 'playing', 'suspend', 'ended', 'seeking']) v.addEventListener(n, () => ev.push(n));\n\
         globalThis.s = await md.getUserMedia({ video: { width: 320, height: 240 } });\n\
         v.srcObject = s",
    );
    p.wait("v.readyState === 4");
    assert_eq!(
        p.f.eval("ev.join()"),
        "loadstart,durationchange,resize,loadedmetadata,loadeddata,canplay,canplaythrough"
    );
    assert_eq!(
        p.f.eval("[v.srcObject === s, v.videoWidth, v.videoHeight, v.duration, v.paused, v.networkState, v.currentSrc === '', v.seekable.length].join()"),
        "true,320,240,Infinity,true,2,true,0"
    );
    p.setup("ev.length = 0; await v.play(); v.currentTime = 50; v.playbackRate = 2");
    assert_eq!(p.f.eval("ev.join() + v.playbackRate"), "play,playing1");
    // The picture is the camera's, and readable.
    p.setup(
        "const c = document.createElement('canvas'), x = c.getContext('2d'); x.drawImage(v, 0, 0)",
    );
    p.f.run("s.getTracks()[0].stop();");
    p.wait("ev.includes('suspend')");
    assert_eq!(
        p.f.eval("[v.paused, v.ended, v.networkState].join()"),
        "false,false,1"
    );
    assert_eq!(
        p.answer("try { v.srcObject = {}; } catch (e) { return err(e) }"),
        "TypeError::Failed to set the 'srcObject' property on 'HTMLMediaElement': The provided value is not of type '(MediaSourceHandle or MediaStream)'."
    );
    p.f.run("v.srcObject = null;");
    assert_eq!(p.f.eval("v.srcObject + ',' + v.readyState"), "null,0");
}

#[test]
fn devicechange_tells_of_what_the_page_may_see() {
    let microphone = MediaDevice {
        kind: MediaKind::AudioInput,
        id: "3".into(),
        label: "Late".into(),
        group: "late".into(),
    };
    for (granted, want) in [(true, "1"), (false, "0")] {
        let mut p = if granted { page() } else { page_undecided() };
        p.setup("globalThis.n = 0; md.ondevicechange = () => n++; await md.enumerateDevices(); await sleep(0)");
        p.devices.more.lock().unwrap().push(microphone.clone());
        let changed = p.devices.listener.lock().unwrap().clone().unwrap();
        changed();
        // Twice: one change is one event.
        changed();
        for _ in 0..3 {
            p.setup("await md.enumerateDevices()");
        }
        assert_eq!(p.f.eval("n"), want);
    }
}

#[test]
fn a_canvas_capture_shows_what_is_drawn_until_it_is_tainted() {
    let mut p = page();
    p.setup(
        "globalThis.c = document.createElement('canvas'); c.width = 64; c.height = 48;\n\
         globalThis.x = c.getContext('2d'); x.fillStyle = 'rgb(255,0,0)'; x.fillRect(0, 0, 64, 48);\n\
         globalThis.s = c.captureStream(); globalThis.v = document.createElement('video'); v.muted = true; v.srcObject = s; await v.play()",
    );
    assert_eq!(
        p.f.eval(
            "[s.getTracks()[0], s.getTracks()[0].canvas === c, v.videoWidth, v.videoHeight].join()"
        ),
        "[object CanvasCaptureMediaStreamTrack],true,64,48"
    );
    for (value, message) in [
        (
            "-1",
            "NotSupportedError::Failed to execute 'captureStream' on 'HTMLCanvasElement': Given frame rate is not supported.",
        ),
        (
            "NaN",
            "TypeError::Failed to execute 'captureStream' on 'HTMLCanvasElement': The provided double value is non-finite.",
        ),
    ] {
        assert_eq!(p.answer(&format!("c.captureStream({value})")), message);
    }
    // While nothing is drawn it looks now and then, not all the time.
    std::thread::sleep(Duration::from_millis(100));
    let again = (0..40).filter(|_| {
        let now = Instant::now();
        p.f.ctx.run_pending(now);
        p.f.ctx.next_wakeup().is_some_and(|t| t <= now)
    });
    let again = again.count();
    assert!(again < 20, "at once again {again} times of 40");
    p.f.run("c.width = 100;");
    p.wait("v.videoWidth === 100");
}

/// The size a page gives a canvas or asks for is not the size of a buffer.
#[test]
fn a_giant_canvas_gives_ordinary_pictures() {
    let mut p = page();
    let got = p.answer(
        "globalThis.c = document.createElement('canvas'); c.width = 100000; c.height = 100000;\n\
         globalThis.s = c.captureStream(); const t = s.getTracks()[0], g = t.getSettings();\n\
         const no = await t.applyConstraints({ width: { exact: 50000 }, height: { exact: 50000 } }).catch(e => e.constraint);\n\
         return [g.width, g.height, no].join()",
    );
    assert_eq!(got, "4096,4096,width");
    p.setup("globalThis.v = document.createElement('video'); v.muted = true; v.srcObject = s; await v.play()");
    p.wait("v.videoWidth === 4096");
}

#[test]
fn web_audio_nodes_carry_streams() {
    let mut p = page();
    let got = p.answer(
        "const ac = new AudioContext(), out = [];\n\
         const dest = ac.createMediaStreamDestination(), t = dest.stream.getAudioTracks()[0], g = t.getSettings();\n\
         out.push([dest.stream.getTracks().length, dest.numberOfInputs, dest.numberOfOutputs, dest.channelCountMode, t.readyState, g.sampleRate, g.channelCount].join());\n\
         const video = await md.getUserMedia({ video: true });\n\
         for (const f of [() => ac.createMediaStreamSource(video), () => ac.createMediaStreamSource({}), () => new MediaStreamAudioSourceNode(ac, {})]) try { f(); } catch (e) { out.push(err(e)); }\n\
         const src = ac.createMediaStreamSource(dest.stream);\n\
         out.push([src.mediaStream === dest.stream, src.numberOfInputs, src.numberOfOutputs].join());\n\
         video.getTracks()[0].stop(); await ac.close();\n\
         return out.join('\\n')",
    );
    let want = "1,1,0,explicit,live,48000,2
InvalidStateError::Failed to execute 'createMediaStreamSource' on 'AudioContext': MediaStream has no audio track
TypeError::Failed to execute 'createMediaStreamSource' on 'AudioContext': parameter 1 is not of type 'MediaStream'.
TypeError::Failed to construct 'MediaStreamAudioSourceNode': Failed to read the 'mediaStream' property from 'MediaStreamAudioSourceOptions': Required member is undefined.
true,0,1";
    assert_eq!(got, want);
}

const RECORD: &str = "const rec = async (s, type, run) => {\n\
     const r = new MediaRecorder(s, type ? { mimeType: type } : undefined), log = [], parts = [];\n\
     for (const n of ['start', 'dataavailable', 'pause', 'resume', 'error', 'stop']) r.addEventListener(n, e => { log.push(n + ':' + r.state); if (e.data) parts.push(e.data); });\n\
     const over = new Promise(f => r.addEventListener('stop', f));\n\
     r.start(); await new Promise(f => r.addEventListener('start', f, { once: true }));\n\
     await run(r); await over;\n\
     return { log: log.join(), blob: new Blob(parts, { type: r.mimeType }), r };\n\
   };";

#[test]
fn a_recording_has_chromes_events_and_a_real_type() {
    let mut p = page();
    let got = p.answer(&format!(
        "{RECORD}\n\
         const s = await md.getUserMedia({{ audio: true, video: {{ width: 320, height: 240 }} }});\n\
         const a = await rec(s, 'video/mp4', async r => {{ await sleep(1); r.pause(); r.resume(); await sleep(1); r.stop(); }});\n\
         const head = new Uint8Array(await a.blob.slice(4, 8).arrayBuffer());\n\
         const added = await rec(s, '', async () => {{ s.addTrack(s.getVideoTracks()[0].clone()); }});\n\
         s.getTracks().forEach(t => t.stop());\n\
         return [a.log, a.blob.type, String.fromCharCode(...head), a.r.videoBitsPerSecond, a.r.audioBitsPerSecond, added.log].join('\\n')"
    ));
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(
        lines[0],
        "start:recording,pause:recording,resume:recording,dataavailable:inactive,stop:inactive"
    );
    assert!(lines[1].starts_with("video/mp4;codecs=avc1.42"), "{got}");
    assert!(lines[1].ends_with(",mp4a.40.2"), "{got}");
    assert_eq!(&lines[2..5], ["ftyp", "2500000", "128000"]);
    assert_eq!(
        lines[5],
        "start:recording,error:inactive,dataavailable:inactive,stop:inactive"
    );
}

#[test]
fn a_recorder_offers_only_what_it_can_encode() {
    let mut p = page();
    let got = p.answer(
        "return ['', 'video/mp4', 'video/mp4;codecs=avc1.42E01E,mp4a.40.2', 'audio/mp4', 'video/webm;codecs=vp8', 'audio/webm;codecs=opus', 'video/webm;codecs=vp9', 'audio/ogg', 'foo'].map(t => +MediaRecorder.isTypeSupported(t)).join('')",
    );
    assert_eq!(got, "111111000");
    assert_eq!(
        p.answer("new MediaRecorder(new MediaStream(), { mimeType: 'audio/ogg' })"),
        "NotSupportedError::Failed to construct 'MediaRecorder': Failed to initialize native MediaRecorder the type provided (audio/ogg) is not supported."
    );
    assert_eq!(
        p.answer("await navigator.mediaCapabilities.encodingInfo({ type: 'record', audio: { contentType: 'audio/webm' } })"),
        "TypeError::Failed to execute 'encodingInfo' on 'MediaCapabilities': The provided value 'record' is not a valid enum value of type MediaEncodingType."
    );
}

#[test]
fn an_elements_capture_has_its_tracks_while_it_plays() {
    let mut p = page();
    p.setup(
        "globalThis.v = document.createElement('video'); v.muted = v.loop = true; v.src = 'https://example.com/clip.mp4';\n\
         globalThis.s = v.captureStream(); globalThis.log = [s.getTracks().length];\n\
         s.onaddtrack = e => log.push('+' + e.track.kind); s.onremovetrack = e => log.push('-' + e.track.kind + ' ' + e.track.readyState);\n\
         await v.play();\n\
         const t = s.getVideoTracks()[0], g = t.getSettings();\n\
         log.push([t.readyState, g.width, g.height, v.captureStream().getTracks().length].join());\n\
         globalThis.copy = document.createElement('video'); copy.muted = true; copy.srcObject = s",
    );
    p.wait("copy.videoWidth === 320 && copy.videoHeight === 240");
    p.f.run("v.loop = false;");
    p.wait("v.ended && log.length > 5");
    assert_eq!(
        p.f.eval("log.join('|')"),
        "0|+video|+audio|live,320,240,2|-audio live|-video live"
    );
    assert_eq!(p.f.eval("s.active"), "false");
}

#[test]
fn media_of_another_site_cannot_be_captured() {
    let mut p = page();
    p.setup("globalThis.v = document.createElement('video'); v.muted = true; v.src = 'https://other.example/clip.mp4'");
    p.wait("v.readyState >= 1");
    assert_eq!(
        p.answer("v.captureStream()"),
        "SecurityError::Failed to execute 'captureStream' on 'HTMLMediaElement': Cannot capture from element with cross-origin data"
    );
    // Nor when the capture began before the media came.
    p.setup("v.pause(); globalThis.w = document.createElement('video'); w.muted = true; globalThis.s = w.captureStream(); w.src = 'https://other.example/clip.mp4'");
    p.wait("w.readyState >= 1");
    assert_eq!(p.f.eval("s.getTracks().length"), "0");
}

/// `muted` set by script leaves no attribute; the stream's player has to know
/// it all the same (a page must not echo its own microphone).
#[test]
fn a_stream_starts_with_the_elements_volume_and_mute() {
    let media = FakeMedia::new();
    let mut f = fixture_with_media(doc(), media.clone());
    f.run(
        "const a = document.createElement('audio'); a.muted = true; a.volume = 0.5;\n\
         a.srcObject = new MediaStream();",
    );
    f.ctx.run_pending(Instant::now());
    let player = media.players.lock().unwrap()[0].clone();
    assert!(player.muted.load(Ordering::SeqCst));
    assert_eq!(*player.volume.lock().unwrap(), 0.5);
}

/// A track counts what it gives out; only cameras' pictures are counted.
#[test]
fn tracks_count_what_they_deliver() {
    let mut p = page();
    let got = p.answer(
        "const s = await navigator.mediaDevices.getUserMedia({ audio: true, video: true }); \
         const [a] = s.getAudioTracks(), [v] = s.getVideoTracks(); \
         const e = document.createElement('video'); e.muted = true; e.srcObject = s; await e.play(); \
         const r = new MediaRecorder(s); r.start(); \
         while (!(a.stats.deliveredFrames > 4800 && v.stats.deliveredFrames > 2)) await new Promise(f => setTimeout(f, 10)); \
         r.stop(); a.stop(); v.stop(); \
         const j = a.stats.toJSON(), c = document.createElement('canvas').captureStream?.().getTracks()[0]; \
         return [String(a.stats), String(v.stats), a.stats === a.stats, Object.keys(j).length, j.deliveredFramesDuration === j.deliveredFrames / 48, \
           j.minimumLatency <= j.averageLatency && j.averageLatency <= j.maximumLatency, v.stats.totalFrames >= v.stats.deliveredFrames + v.stats.discardedFrames, c ? c.stats : null].map(String).join()",
    );
    assert_eq!(
        got,
        "[object MediaStreamTrackAudioStats],[object MediaStreamTrackVideoStats],true,8,true,true,true,null"
    );
}

/// `setSinkId()` of elements and audio contexts: with Chrome's answers before
/// and after the page may know the devices.
#[test]
fn sound_goes_to_the_device_the_page_chose() {
    let mut p = page_undecided();
    p.devices.more.lock().unwrap().push(MediaDevice {
        kind: MediaKind::AudioOutput,
        id: r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{lamp}#{e6}".to_owned(),
        label: "Lamp".to_owned(),
        group: "lamp".to_owned(),
    });
    p.setup(
        "globalThis.why = async p => { try { return String(await p); } catch (e) { return e.name + ': ' + e.message; } };\n\
         globalThis.a = new Audio(); globalThis.c = new AudioContext()",
    );
    let tries = "[a.sinkId, await why(a.setSinkId('foo')), await why(a.setSinkId('default')), a.sinkId, await why(a.setSinkId('')), \
                 await why(c.setSinkId('foo')), await why(c.setSinkId('default')), c.sinkId]";
    assert_eq!(
        p.answer(&format!("return {tries}")),
        r#"["","SecurityError: No permission to use requested device","undefined","default","undefined","NotFoundError: AudioContext.setSinkId(): failed: the device foo is not found.","NotFoundError: AudioContext.setSinkId(): failed: the device default is not found.",""]"#
    );
    p.store.answer(
        "https://example.com",
        &[PermissionName::Microphone],
        Answer::Allow,
        0,
    );
    assert_eq!(
        p.answer(&format!("return {tries}")),
        r#"["","NotFoundError: Requested device not found","undefined","default","undefined","NotFoundError: AudioContext.setSinkId(): failed: the device foo is not found.","undefined","default"]"#
    );
    assert_eq!(
        p.answer(
            "const [d] = (await md.enumerateDevices()).filter(d => d.label === 'Lamp'), id = d.deviceId, out = [];\n\
             a.src = 'clip.mp4'; c.onsinkchange = () => out.push('change');\n\
             await a.setSinkId(id); await c.setSinkId(id); await c.setSinkId(id); await sleep(20);\n\
             const made = new AudioContext({ sinkId: id }), bad = new AudioContext({ sinkId: 'foo' });\n\
             bad.onerror = e => out.push(e.type); await sleep(50);\n\
             out.push(id.length, a.sinkId === id, c.sinkId === id, made.sinkId === id, bad.sinkId);\n\
             for (const x of [c, made, bad]) x.close();\n\
             return out"
        ),
        r#"["change","error",64,true,true,true,""]"#
    );
}
