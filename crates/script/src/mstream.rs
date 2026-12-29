//! Media stream natives (`N.mstream()`, built when the `mstream` chunk first
//! loads): the realm's [`Track`]s by the ids script knows them under, capture
//! devices, canvases captured by `captureStream()`, and recordings.
//!
//! Everything a realm opened goes with it ([`close`]): its tracks stop, and a
//! device whose last track stopped is released. Devices open only here, and
//! only with the permission checked at that moment; when the user takes it
//! back, the tracks end ([`permission_changed`]).
//!
//! Other modules hand tracks to script with [`adopt`] (then
//! `I.mstream.wrapTrack(id, …)` makes the `MediaStreamTrack`) and get at the
//! track behind one with [`track`].

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::capture_use;
use lumen_common::display_capture::{Answer, Focus, Grant, Options, Refusal, Request, Surface};
use lumen_common::dom::NodeId;
use lumen_common::media::{AudioSink, MediaRecorder, RecorderEvent, RecorderOptions};
use lumen_common::msg::EngineEvent;
use lumen_common::permissions::{
    CameraFormat, CaptureRequest, MediaDevice, MediaKind, PermissionName, PermissionState,
};
use lumen_common::tracks::{
    FrameBudget, Hint, PixelFormat, Track, TrackKind, TrackSource, VideoFormat, VideoFrame, now_us,
    picture_size,
};
use rquickjs::{Array, ArrayBuffer, Ctx, Function, IntoJs, Object, Result, Value};

use crate::hub::HubEvent;
use crate::natives::Nullable;
use crate::permissions::{
    PlatformAnswer, device_ids, reply, site, state_of, subscribe, visible_devices,
};
use crate::shared::Shared;

/// When a canvas is tried again after there was no room for its picture.
const BUSY: Duration = Duration::from_millis(100);
/// Rate of a captured canvas nobody named one for.
const CANVAS_RATE: f64 = 60.0;
/// Recordings one document may have at a time; each is a thread.
const MAX_RECORDERS: usize = 64;

/// One document's media streams (`Shared::mstream`, from the first use).
#[derive(Default)]
pub(crate) struct Streams {
    tracks: RefCell<HashMap<u32, Arc<Track>>>,
    /// Sources of this realm's devices, by the permission they need.
    devices: RefCell<Vec<(PermissionName, Arc<TrackSource>)>>,
    canvases: RefCell<Vec<CanvasCapture>>,
    recorders: RefCell<HashMap<u32, Box<dyn MediaRecorder>>>,
    /// The devices last listed: script names them by their hashed ids.
    known: RefCell<Vec<MediaDevice>>,
    next: Cell<u32>,
    /// The tab's, for the pictures of all tracks.
    budget: OnceCell<Arc<FrameBudget>>,
    /// Brings the display shared last to the front, until the page decided.
    focus: RefCell<Option<Focus>>,
}

/// A display the user shares, as tracks: they end it when nobody takes them.
#[derive(Clone, Debug)]
pub(crate) struct Display {
    video: Arc<Track>,
    audio: Option<Arc<Track>>,
    surface: Surface,
    focus: Option<Focus>,
}

impl From<Grant> for Display {
    fn from(grant: Grant) -> Display {
        Display {
            video: Track::new(&grant.video),
            audio: grant.audio.as_ref().map(Track::new),
            surface: grant.surface,
            focus: grant.focus,
        }
    }
}

struct CanvasCapture {
    element: NodeId,
    /// The element's size when the capture began, for one never drawn on.
    size: (u32, u32),
    source: Arc<TrackSource>,
    /// Between frames; `None`: only on request.
    period: Option<Duration>,
    due: Instant,
    /// The surface and its revision of the last frame, and the subscriptions
    /// that saw it.
    sent: Option<(u32, u64, u64)>,
    requested: Rc<Cell<bool>>,
}

impl Streams {
    fn id(&self) -> u32 {
        self.next.set(self.next.get() + 1);
        self.next.get()
    }

    fn track(&self, id: u32) -> Option<Arc<Track>> {
        self.tracks.borrow().get(&id).cloned()
    }
}

fn streams(sh: &Shared) -> Rc<Streams> {
    Rc::clone(sh.mstream.borrow_mut().get_or_insert_default())
}

fn budget<'a>(sh: &Shared, streams: &'a Streams) -> &'a Arc<FrameBudget> {
    let new = || FrameBudget::of(sh.host.borrow().tab());
    streams.budget.get_or_init(new)
}

/// Give script a track: its id.
pub(crate) fn adopt(sh: &Shared, track: Arc<Track>) -> u32 {
    let streams = streams(sh);
    let id = streams.id();
    track.charge(Arc::clone(budget(sh, &streams)));
    let (hub, realm) = (Arc::clone(&sh.hub), sh.hub_realm());
    track.watch(Some(Arc::new(move || {
        hub.send_to(realm, HubEvent::Track { id });
    })));
    streams.tracks.borrow_mut().insert(id, track);
    id
}

/// The track script knows as `id`.
pub(crate) fn track(sh: &Shared, id: u32) -> Option<Arc<Track>> {
    sh.mstream.borrow().as_ref()?.track(id)
}

/// The realm is over: release everything it holds, now.
pub(crate) fn close(sh: &Shared) {
    let Some(streams) = sh.mstream.borrow_mut().take() else {
        return;
    };
    streams.recorders.borrow_mut().clear();
    streams.canvases.borrow_mut().clear();
    for (_, track) in streams.tracks.borrow_mut().drain() {
        track.watch(None);
        track.stop();
    }
}

/// The page captures a camera or microphone (it may then play sound without
/// a gesture, as in Chrome).
pub(crate) fn capturing(sh: &Shared) -> bool {
    let streams = sh.mstream.borrow();
    let Some(streams) = streams.as_ref() else {
        return false;
    };
    let mut devices = streams.devices.borrow_mut();
    devices.retain(|(_, source)| source.in_use());
    !devices.is_empty()
}

/// Permissions changed: end what the user no longer allows.
pub(crate) fn permission_changed(sh: &Shared) {
    if !capturing(sh) {
        return;
    }
    let ended: Vec<Arc<TrackSource>> = {
        let streams = streams(sh);
        let devices = streams.devices.borrow();
        let taken = |p: &PermissionName| state_of(sh, *p) != PermissionState::Granted;
        let ended = devices.iter().filter(|(p, _)| taken(p));
        ended.map(|(_, source)| Arc::clone(source)).collect()
    };
    for source in ended {
        source.end();
    }
}

/// When [`run`] has to look at the captured canvases again.
pub(crate) fn next_wakeup(sh: &Shared) -> Option<Instant> {
    let streams = sh.mstream.borrow();
    let canvases = streams.as_ref()?.canvases.borrow();
    canvases
        .iter()
        .filter(|c| c.source.wanted() && (c.period.is_some() || c.requested.get()))
        .map(|c| c.due)
        .min()
}

/// Whether a canvas is being captured.
pub(crate) fn captures_canvases(sh: &Shared) -> bool {
    let streams = sh.mstream.borrow();
    streams
        .as_ref()
        .is_some_and(|s| s.canvases.borrow().iter().any(|c| c.source.wanted()))
}

/// Send the captured canvases that changed.
pub(crate) fn run(sh: &Shared) {
    let Some(streams) = sh.mstream.borrow().clone() else {
        return;
    };
    let mut canvases = streams.canvases.borrow_mut();
    if canvases.is_empty() {
        return;
    }
    canvases.retain(|c| c.source.in_use());
    let now = Instant::now();
    let service = &sh.services.canvas;
    for c in canvases.iter_mut() {
        if !c.source.wanted() || now < c.due {
            continue;
        }
        // (0: nothing drew on it yet.)
        let surface = sh.canvas_handles.borrow().of_element(c.element);
        let revision = surface.map_or(0, |s| service.revision(s));
        let state = (surface.unwrap_or(0), revision, c.source.subscriptions());
        let requested = c.requested.take();
        // Without a rate only `requestFrame()` sends, and the first reader
        // gets a picture to start with.
        let fresh = match c.period {
            Some(_) => c.sent != Some(state),
            None => requested || c.sent.is_none(),
        };
        // (Also when nothing was drawn: it is looked at again then.)
        c.due = now + c.period.unwrap_or_default();
        if !fresh {
            continue;
        }
        // What was drawn since the capture began may be unreadable.
        let clean = surface.is_none_or(|s| service.origin_clean(s));
        c.source.set_muted(!clean);
        let size = surface.map_or(Some(c.size), |s| service.size(s));
        let Some((width, height)) = size.filter(|s| clean && s.0 > 0 && s.1 > 0) else {
            c.sent = Some(state);
            continue;
        };
        let frame = budget(sh, &streams).make(PixelFormat::Rgba.size(width, height), || {
            let data = match surface {
                Some(s) => service.snapshot(s).map(|i| i.pixels),
                None => None,
            };
            let blank = || vec![0; PixelFormat::Rgba.size(width, height)];
            let data = data.unwrap_or_else(blank);
            let frame = VideoFrame {
                width,
                height,
                format: PixelFormat::Rgba,
                bt709: false,
                timestamp_us: now_us(),
                data,
            };
            let (w, h) = picture_size(width, height);
            Arc::new(if (w, h) == (width, height) {
                frame
            } else {
                frame.crop_and_scale(w, h)
            })
        });
        match frame {
            Some(frame) => {
                c.sent = Some(state);
                c.source.push_video(frame);
            }
            // Later, when the readers of others are done with theirs.
            None => {
                c.due = now + BUSY;
                c.requested.set(true);
            }
        }
    }
}

/// `answer_to_js` for the answers this module asks for.
pub(crate) fn answer_to_js<'js>(
    ctx: &Ctx<'js>,
    sh: &Shared,
    answer: PlatformAnswer,
) -> Result<Value<'js>> {
    match answer {
        PlatformAnswer::Known(list) => {
            let rows = Array::new(ctx.clone())?;
            for (i, row) in visible_devices(sh, &list).into_iter().enumerate() {
                rows.set(i, Vec::from(row))?;
            }
            *streams(sh).known.borrow_mut() = list;
            rows.into_js(ctx)
        }
        PlatformAnswer::Formats(list) => {
            let flat: Vec<f64> = list
                .iter()
                .flat_map(|f| [f64::from(f.width), f64::from(f.height), f.rate])
                .collect();
            flat.into_js(ctx)
        }
        PlatformAnswer::Track(Ok(track)) => {
            let (permission, source) = match track.kind() {
                TrackKind::Video => (PermissionName::Camera, track.source()),
                TrackKind::Audio => (PermissionName::Microphone, track.source()),
            };
            // (Taken back while the device opened.)
            if state_of(sh, permission) != PermissionState::Granted {
                return "Permission denied".into_js(ctx);
            }
            streams(sh)
                .devices
                .borrow_mut()
                .push((permission, Arc::clone(source)));
            adopt(sh, track).into_js(ctx)
        }
        PlatformAnswer::Track(Err(message)) => message.into_js(ctx),
        PlatformAnswer::Display(Ok(display)) => {
            *streams(sh).focus.borrow_mut() = display.focus;
            let row = Array::new(ctx.clone())?;
            row.set(0, display.surface.as_str())?;
            row.set(1, adopt(sh, display.video))?;
            row.set(2, display.audio.map_or(0, |t| adopt(sh, t)))?;
            row.into_js(ctx)
        }
        PlatformAnswer::Display(Err(why)) => (why == Refusal::Denied).into_js(ctx),
        _ => Ok(Value::new_null(ctx.clone())),
    }
}

/// Where `setSinkId()` lets sound go: `device` is an id script sees.
pub(crate) fn audio_sink(sh: &Shared, device: Option<String>) -> Option<AudioSink> {
    match device.as_deref() {
        None => Some(AudioSink::None),
        Some("" | "default") => Some(AudioSink::Default),
        Some(id) => sh
            .known_device(MediaKind::AudioOutput, id)
            .map(AudioSink::Device),
    }
}

/// A recorder's event for `I.recorderEvent(id, kind, value)`.
pub(crate) fn recorder_event<'js>(
    ctx: &Ctx<'js>,
    event: RecorderEvent,
) -> Result<(&'static str, Value<'js>)> {
    let null = Value::new_null(ctx.clone());
    Ok(match event {
        RecorderEvent::Started(mime) => ("start", mime.into_js(ctx)?),
        RecorderEvent::Data(bytes) => ("data", ArrayBuffer::new(ctx.clone(), bytes)?.into_js(ctx)?),
        RecorderEvent::Error(message) => ("error", message.into_js(ctx)?),
        RecorderEvent::TracksEnded => ("ended", null),
        RecorderEvent::Stopped => ("stop", null),
    })
}

impl Shared {
    /// The OS id of the device script knows as `hash`.
    fn known_device(&self, kind: MediaKind, hash: &str) -> Option<String> {
        let streams = streams(self);
        let known = streams.known.borrow();
        let found = known
            .iter()
            .find(|d| d.kind == kind && device_ids(self, d).0 == hash)?;
        Some(found.id.clone())
    }

    /// Open a device for request `request`; false without the permission.
    fn open_device(&self, request: u32, name: PermissionName, device: CaptureRequest) -> bool {
        if state_of(self, name) != PermissionState::Granted {
            return false;
        }
        // To hear when it is taken back.
        subscribe(self);
        let done = reply(self, request);
        let tab = self.host.borrow().tab();
        self.perms.devices.capture(
            device,
            Box::new(move |result| {
                // The track keeps the device: if the realm is gone, it goes
                // with the answer.
                done(PlatformAnswer::Track(result.map(|source| {
                    let track = Track::new(&source);
                    if let Some(tab) = tab {
                        let guard = capture_use::begin(tab, source.kind());
                        source.when_idle(move || drop(guard));
                    }
                    track
                })));
            }),
        );
        true
    }
}

/// Build `N.mstream()`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let t = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            t.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }

    // --- devices ----------------------------------------------------------
    // The devices the page may see at the time of the answer. (The page can
    // read whatever the chunk gets, by replacing builtins.)
    def!("devices", |sh, request: u32| -> () {
        let done = reply(&sh, request);
        sh.perms
            .devices
            .media_devices(Box::new(move |list| done(PlatformAnswer::Known(list))));
    });
    def!("cameraFormats", |sh, request: u32, hash: String| -> bool {
        let Some(id) = sh.known_device(MediaKind::VideoInput, &hash) else {
            return false;
        };
        if state_of(&sh, PermissionName::Camera) != PermissionState::Granted {
            return false;
        }
        let done = reply(&sh, request);
        sh.perms.devices.camera_formats(
            &id,
            Box::new(move |list| done(PlatformAnswer::Formats(list))),
        );
        true
    });
    def!("openCamera", |sh,
                        request: u32,
                        hash: String,
                        width: u32,
                        height: u32,
                        rate: f64|
     -> bool {
        let Some(id) = sh.known_device(MediaKind::VideoInput, &hash) else {
            return false;
        };
        let format = CameraFormat {
            width,
            height,
            rate,
        };
        let device = CaptureRequest::Camera { id, format };
        sh.open_device(request, PermissionName::Camera, device)
    });
    def!("openMicrophone", |sh,
                            request: u32,
                            hash: String,
                            channels: u32,
                            voice: bool|
     -> bool {
        let Some(id) = sh.known_device(MediaKind::AudioInput, &hash) else {
            return false;
        };
        let device = CaptureRequest::Microphone {
            id,
            channels: channels.clamp(1, 2) as u16,
            voice,
        };
        sh.open_device(request, PermissionName::Microphone, device)
    });
    def!("watchDevices", |sh| -> () {
        if sh.device_watch.borrow().is_some() {
            return;
        }
        let (hub, realm) = (Arc::clone(&sh.hub), sh.hub_realm());
        let watch = sh.perms.devices.watch_media_devices(Arc::new(move || {
            hub.send_to(realm, HubEvent::MediaDevices);
        }));
        *sh.device_watch.borrow_mut() = Some(watch);
    });

    // --- displays ---------------------------------------------------------
    def!("displayAllowed", |sh| -> bool {
        let policy = sh.with_doc(|d| {
            let policy = d.security.as_ref().map(|s| &s.policy);
            policy.and_then(|p| p.allows_feature("display-capture"))
        });
        policy.unwrap_or(true)
    });
    // Let the user choose a display. `flags`: audio 1, this tab only 2, this
    // tab too 4, switching 8, system audio 16, screens 32. 1: asked, 0: the
    // page has no gesture, -1: refused.
    def!("openDisplay", |sh,
                         request: u32,
                         flags: u32,
                         prefer: String|
     -> i32 {
        if !sh.activation() {
            return 0;
        }
        let Some(origin) = site(&sh).filter(|_| sh.host.borrow().can_prompt()) else {
            return -1;
        };
        let options = Options {
            audio: flags & 1 != 0,
            prefer: Surface::parse(&prefer),
            this_tab: flags & 2 != 0,
            offer_self: flags & 4 != 0,
            switching: flags & 8 != 0,
            system_audio: flags & 16 != 0,
            monitors: flags & 32 != 0,
        };
        let done = reply(&sh, request);
        let answer = Answer::new(move |answer| {
            done(PlatformAnswer::Display(answer.map(Display::from)));
        });
        sh.host
            .borrow_mut()
            .emit(EngineEvent::DisplayCapture(Request {
                origin,
                options,
                answer,
            }));
        1
    });
    // The page decided whether the display it got last comes to the front.
    def!("focusDisplay", |sh, focus: bool| -> () {
        let shown = streams(&sh).focus.borrow_mut().take();
        if let Some(Focus(show)) = shown.filter(|_| focus) {
            show();
        }
    });

    // --- tracks -----------------------------------------------------------
    // `[live, muted, width, height, source's width, source's height]` (0:
    // size unknown).
    def!("trackState", |sh, id: u32| -> Vec<u32> {
        let Some(track) = track(&sh, id) else {
            return vec![0; 6];
        };
        let (w, h) = track.video_size().unwrap_or((0, 0));
        let (sw, sh) = track.source().video_size().unwrap_or((0, 0));
        vec![track.live().into(), track.muted().into(), w, h, sw, sh]
    });
    // `contentHint` of pictures.
    def!("hintTrack", |sh, id: u32, hint: String| -> () {
        if let Some(track) = track(&sh, id) {
            track.set_hint(match hint.as_str() {
                "motion" => Hint::Motion,
                "detail" | "text" => Hint::Detail,
                _ => Hint::None,
            });
        }
    });
    def!("enableTrack", |sh, id: u32, enabled: bool| -> () {
        if let Some(track) = track(&sh, id) {
            track.set_enabled(enabled);
        }
    });
    def!("stopTrack", |sh, id: u32| -> () {
        if let Some(track) = track(&sh, id) {
            track.stop();
        }
    });
    // `[delivered, discarded, total, latency, average, least, most]`.
    def!("trackStats", |sh, id: u32| -> Vec<f64> {
        let s = track(&sh, id).map(|t| t.stats()).unwrap_or_default();
        vec![
            s.delivered as f64,
            s.discarded as f64,
            s.total as f64,
            s.latency,
            s.average,
            s.least,
            s.most,
        ]
    });
    def!("resetLatency", |sh, id: u32| -> () {
        if let Some(track) = track(&sh, id) {
            track.reset_latency();
        }
    });
    // `jitterBufferTarget` of the receiver whose track it is.
    def!("holdTrack", |sh, id: u32, ms: f64| -> () {
        if let Some(track) = track(&sh, id) {
            let hold = Duration::from_secs_f64(ms.clamp(0.0, 4000.0) / 1000.0);
            track.source().set_hold(hold);
        }
    });
    def!("cloneTrack", |sh, id: u32| -> u32 {
        let Some(old) = track(&sh, id) else {
            return 0;
        };
        let new = Track::new(old.source());
        new.set_enabled(old.enabled());
        new.set_video_format(old.video_format());
        new.set_hint(old.hint());
        if !old.live() {
            new.stop();
        }
        adopt(&sh, new)
    });
    // Pictures of `width` × `height` (0: as they come; `fit`: within that),
    // `rate` at most.
    def!("formatTrack", |sh,
                         id: u32,
                         width: u32,
                         height: u32,
                         max_rate: f64,
                         fit: bool|
     -> () {
        if let Some(track) = track(&sh, id) {
            track.set_video_format((width > 0 && height > 0).then_some(VideoFormat {
                width,
                height,
                max_rate,
                fit,
            }));
        }
    });
    // The page cannot reach the track any more.
    def!("dropTrack", |sh, id: u32| -> () {
        if let Some(streams) = sh.mstream.borrow().as_ref() {
            let track = streams.tracks.borrow_mut().remove(&id);
            if let Some(track) = track {
                track.watch(None);
            }
        }
    });

    // --- canvases and media elements ---------------------------------------
    // Capture the `w` × `h` canvas element; `rate` < 0: not given. 0: script
    // may not read it.
    def!("captureCanvas", |sh,
                           raw: u32,
                           rate: f64,
                           w: u32,
                           h: u32|
     -> u32 {
        let element = NodeId::from_index(raw as usize);
        let surface = sh.canvas_handles.borrow().of_element(element);
        if surface.is_some_and(|s| !sh.services.canvas.origin_clean(s)) {
            return 0;
        }
        let source = TrackSource::new(TrackKind::Video, || {});
        let size = picture_size(w, h);
        source.set_video_size(size.0, size.1);
        let rate = if rate < 0.0 {
            CANVAS_RATE
        } else {
            rate.min(CANVAS_RATE)
        };
        let id = adopt(&sh, Track::new(&source));
        streams(&sh).canvases.borrow_mut().push(CanvasCapture {
            element,
            size,
            source,
            period: (rate > 0.0).then(|| Duration::from_secs_f64(1.0 / rate)),
            due: Instant::now(),
            sent: None,
            requested: Rc::default(),
        });
        id
    });
    // `CanvasCaptureMediaStreamTrack.requestFrame()`.
    def!("requestFrame", |sh, id: u32| -> () {
        if let Some(track) = track(&sh, id) {
            for c in streams(&sh).canvases.borrow().iter() {
                if Arc::ptr_eq(&c.source, track.source()) {
                    c.requested.set(true);
                }
            }
        }
    });
    // `HTMLMediaElement.captureStream()`: `[video, audio]` track ids (0: no
    // such track); nothing for unreadable media.
    def!("capturePlayer", |sh, player: u32| -> Nullable<Vec<u32>> {
        let mut media = sh.media.borrow_mut();
        let Some(slot) = media.players.get_mut(&player) else {
            return Nullable(None);
        };
        if !slot.player.origin_clean() {
            return Nullable(None);
        }
        let state = slot.player.state();
        let source = |there: bool, kind| there.then(|| TrackSource::new(kind, || {}));
        let video = source(state.video_size.is_some(), TrackKind::Video);
        let audio = source(state.has_audio, TrackKind::Audio);
        slot.player.set_capture(video.clone(), audio.clone());
        drop(media);
        let id = |s: Option<Arc<TrackSource>>| s.map_or(0, |s| adopt(&sh, Track::new(&s)));
        Nullable(Some(vec![id(video), id(audio)]))
    });

    // --- recordings ---------------------------------------------------------
    // The real type of a recording asked for as `mime`.
    def!("recorderType", |sh,
                          mime: String,
                          video: bool,
                          audio: bool|
     -> Nullable<String> {
        Nullable(sh.services.media.recorder_type(&mime, video, audio))
    });
    // Track ids of 0: none; `slice` in ms, 0: none. 0: it does not start.
    def!("record", |sh,
                    mime: String,
                    video: u32,
                    audio: u32,
                    video_bitrate: u32,
                    audio_bitrate: u32,
                    slice: f64|
     -> u32 {
        let streams = streams(&sh);
        if streams.recorders.borrow().len() >= MAX_RECORDERS {
            return 0;
        }
        let id = streams.id();
        let options = RecorderOptions {
            mime,
            video: track(&sh, video),
            audio: track(&sh, audio),
            video_bitrate,
            audio_bitrate,
            timeslice: (slice > 0.0).then(|| Duration::from_secs_f64(slice.min(1e9) / 1000.0)),
        };
        let (hub, realm) = (Arc::clone(&sh.hub), sh.hub_realm());
        let event = move |event| hub.send_to(realm, HubEvent::Recorder { id, event });
        match sh.services.media.create_recorder(options, Box::new(event)) {
            Ok(recorder) => {
                streams.recorders.borrow_mut().insert(id, recorder);
                id
            }
            Err(_) => 0,
        }
    });
    // 0 pause, 1 resume, 2 request data, 3 stop, 4 it is over.
    def!("recorderDo", |sh, id: u32, what: u32| -> () {
        let streams = streams(&sh);
        let mut recorders = streams.recorders.borrow_mut();
        if let Some(recorder) = recorders.get(&id) {
            match what {
                0 => recorder.pause(),
                1 => recorder.resume(),
                2 => recorder.flush(),
                3 => recorder.stop(),
                _ => drop(recorders.remove(&id)),
            }
        }
    });
    Ok(t)
}
