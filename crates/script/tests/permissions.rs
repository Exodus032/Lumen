//! Site permissions from script: states read from the profile's store,
//! prompts emitted for undecided requests, outcomes and `change` events
//! delivered when the shell answers through the store, and the features
//! behind them (notifications, geolocation, media devices, clipboard reads).

mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::msg::EngineEvent;
use lumen_common::permissions::{
    Answer, ClipboardCallback, DeviceServices, DevicesCallback, GeoError, MediaDevice, MediaKind,
    NotificationAction, NotificationEventKind, PermissionName, PermissionPrompt, PermissionStore,
    Position, PositionCallback,
};
use lumen_script::ScriptEngine;
use support::*;

const ORIGIN: &str = "https://example.com";

/// Platform stand-in: a fixed position (or none: never answers), one
/// camera, a clipboard text.
struct FakeDevices {
    position: Option<Result<Position, GeoError>>,
    locates: Mutex<u32>,
}

impl DeviceServices for FakeDevices {
    fn locate(&self, _high: bool, _timeout: Option<Duration>, done: PositionCallback) {
        *self.locates.lock().unwrap() += 1;
        if let Some(p) = self.position.clone() {
            done(p);
        }
    }

    fn media_devices(&self, done: DevicesCallback) {
        done(vec![MediaDevice {
            kind: MediaKind::VideoInput,
            id: "cam-1".into(),
            label: "Front Camera".into(),
            group: "unit-1".into(),
        }]);
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        done(Some("copied text".into()));
    }
}

fn make_engine(
    store: &Arc<PermissionStore>,
    position: Option<Result<Position, GeoError>>,
) -> ScriptEngine {
    ScriptEngine::new()
        .with_permissions(store.clone())
        .with_devices(Arc::new(FakeDevices {
            position,
            locates: Mutex::new(0),
        }))
}

/// A fixture whose host answers permission prompts (as the shell does).
fn prompting(engine: &ScriptEngine) -> Fixture {
    let f = fixture_with(engine, doc(), MapFetcher::new());
    f.host.borrow_mut().prompts = true;
    f
}

fn prompts(f: &Fixture) -> Vec<PermissionPrompt> {
    f.host
        .borrow()
        .events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::PermissionPrompt(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

fn notifications(f: &Fixture) -> Vec<NotificationAction> {
    f.host
        .borrow()
        .events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Notification(a) => Some(a.clone()),
            _ => None,
        })
        .collect()
}

/// Run pending work until `expr` evaluates to `want` (≤ 1 s; evaluated
/// sparingly: the console limiter drops logs of tight loops).
fn wait_for(f: &mut Fixture, expr: &str, want: &str) {
    let mut got = String::new();
    for _ in 0..10 {
        for _ in 0..20 {
            f.ctx.run_pending(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        got = f.eval(expr);
        if got == want {
            return;
        }
    }
    panic!("{expr}: got {got:?}, want {want:?}");
}

/// Chrome's flow for `Notification.requestPermission()`: `default` →
/// prompt → answer; every document of the origin sees the change, and a
/// granted origin shows notifications whose clicks come back.
#[test]
fn notification_permission_follows_the_prompt_answer() {
    let store = PermissionStore::in_memory();
    let engine = make_engine(&store, None);
    let mut a = prompting(&engine);
    let mut b = prompting(&engine);
    b.run(
        "var changes = [];\n\
         navigator.permissions.query({ name: 'notifications' }).then(s => {\n\
           changes.push(s.name + ':' + s.state);\n\
           s.onchange = () => changes.push(s.state);\n\
         });",
    );
    a.run(
        "var out = [Notification.permission];\n\
         Notification.requestPermission(r => out.push('cb ' + r)).then(r => out.push(r));",
    );
    a.ctx.run_pending(Instant::now());
    let shown = prompts(&a);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].origin, ORIGIN);
    assert_eq!(shown[0].names, vec![PermissionName::Notifications]);
    assert!(!shown[0].gesture);
    assert_eq!(a.eval("out.join()"), "default");
    store.answer(ORIGIN, &shown[0].names, Answer::Allow, shown[0].id);
    wait_for(&mut a, "out.join()", "default,cb granted,granted");
    wait_for(&mut b, "changes.join()", "notifications:prompt,granted");
    assert_eq!(b.eval("Notification.permission"), "granted");
    // Decided: no further prompt.
    a.run("Notification.requestPermission().then(r => out.push('again ' + r));");
    wait_for(&mut a, "out[3]", "again granted");
    assert_eq!(prompts(&a).len(), 1);

    a.run(
        "var log = [];\n\
         var n = new Notification('Hello', { body: 'World', icon: '/icon.png', tag: 't1', data: { x: 1 } });\n\
         n.onshow = () => log.push('show');\n\
         n.onclick = e => log.push('click ' + e.type);\n\
         n.onclose = () => log.push('close');\n\
         log.push(n.title + '|' + n.body + '|' + n.icon + '|' + n.tag + '|' + n.data.x + '|' + n.silent + '|' + String(n));",
    );
    let Some(NotificationAction::Show(req)) = notifications(&a).first().cloned() else {
        panic!("no notification shown");
    };
    assert_eq!(req.title, "Hello");
    assert_eq!(req.body, "World");
    assert_eq!(req.icon, "https://example.com/icon.png");
    assert_eq!(req.tag, "t1");
    assert_eq!(req.origin, ORIGIN);
    a.ctx.run_pending(Instant::now() + Duration::from_millis(5));
    store.notification_event(ORIGIN, req.id, NotificationEventKind::Click, "");
    wait_for(
        &mut a,
        "log.join()",
        "Hello|World|https://example.com/icon.png|t1|1|false|[object Notification],show,click click",
    );
    a.run("n.close();");
    assert_eq!(
        notifications(&a).last(),
        Some(&NotificationAction::Close(req.id))
    );
    a.ctx.run_pending(Instant::now() + Duration::from_millis(5));
    assert_eq!(a.eval("log[log.length - 1]"), "close");

    // "Reset permissions" in settings: back to `prompt` everywhere.
    store.reset_origin(ORIGIN);
    wait_for(
        &mut b,
        "changes.join()",
        "notifications:prompt,granted,prompt",
    );
    assert_eq!(a.eval("Notification.permission"), "default");
    assert!(a.errors().is_empty(), "{:?}", a.errors());
    assert!(b.errors().is_empty(), "{:?}", b.errors());
}

/// A dismissed prompt resolves `default` (the state stays `prompt`); the
/// third dismissal embargoes the origin, so the next request is denied
/// without a prompt. A blocked origin's `new Notification` fires `error`.
#[test]
fn dismissed_prompts_resolve_default_until_embargoed() {
    let store = PermissionStore::in_memory();
    let engine = make_engine(&store, None);
    let mut f = prompting(&engine);
    f.run("var out = [];");
    for i in 0..3 {
        f.run("Notification.requestPermission().then(r => out.push(r));");
        f.ctx.run_pending(Instant::now());
        let p = prompts(&f).pop().expect("a prompt");
        assert_eq!(prompts(&f).len(), i + 1);
        store.answer(ORIGIN, &p.names, Answer::Dismiss, p.id);
        wait_for(&mut f, "out.length", &(i + 1).to_string());
    }
    assert_eq!(f.eval("out.join()"), "default,default,default");
    assert_eq!(f.eval("Notification.permission"), "denied");
    f.run("Notification.requestPermission().then(r => out.push(r));");
    wait_for(&mut f, "out.length", "4");
    assert_eq!(f.eval("out[3]"), "denied");
    assert_eq!(prompts(&f).len(), 3, "embargoed: no prompt");
    f.run(
        "var ev = []; var n = new Notification('x'); n.onerror = () => ev.push('error'); n.onshow = () => ev.push('show');",
    );
    f.ctx.run_pending(Instant::now() + Duration::from_millis(5));
    assert_eq!(f.eval("ev.join()"), "error");
    assert!(notifications(&f).is_empty());
}

/// Geolocation: the prompt, then the platform's fix (Chrome's
/// `GeolocationPosition` shape); a block maps to PERMISSION_DENIED, no fix
/// within `timeout` to TIMEOUT.
#[test]
fn geolocation_prompts_then_reports_platform_positions() {
    let store = PermissionStore::in_memory();
    let fix = Position {
        latitude: 51.5,
        longitude: -0.12,
        accuracy: 20.0,
        timestamp: 1_700_000_000_000.0,
        ..Position::default()
    };
    let engine = make_engine(&store, Some(Ok(fix)));
    let mut f = prompting(&engine);
    f.run(
        "var out = [];\n\
         navigator.geolocation.getCurrentPosition(p => out.push([p.coords.latitude, p.coords.longitude, p.coords.accuracy, p.coords.altitude, p.timestamp, String(p), JSON.stringify(p.toJSON().coords)].join(' ')), e => out.push('err ' + e.code));",
    );
    f.ctx.run_pending(Instant::now());
    let p = prompts(&f).pop().expect("geolocation prompt");
    assert_eq!(p.names, vec![PermissionName::Geolocation]);
    store.answer(ORIGIN, &p.names, Answer::AllowOnce, p.id);
    wait_for(
        &mut f,
        "out.join()",
        "51.5 -0.12 20  1700000000000 [object GeolocationPosition] {\"accuracy\":20,\"latitude\":51.5,\"longitude\":-0.12,\"altitude\":null,\"altitudeAccuracy\":null,\"heading\":null,\"speed\":null}",
    );
    // Block: denied at once, Chrome's message.
    store.answer(ORIGIN, &[PermissionName::Geolocation], Answer::Block, 0);
    f.run(
        "out = []; navigator.geolocation.getCurrentPosition(() => out.push('pos'), e => out.push(e.code + ' ' + e.message + ' ' + (e.code === e.PERMISSION_DENIED)));",
    );
    wait_for(&mut f, "out.join()", "1 User denied Geolocation true");

    // A platform that never answers: TIMEOUT after `timeout` ms.
    let store = PermissionStore::in_memory();
    store.answer(ORIGIN, &[PermissionName::Geolocation], Answer::Allow, 0);
    let engine = make_engine(&store, None);
    let mut f = prompting(&engine);
    f.run(
        "var out = []; navigator.geolocation.getCurrentPosition(() => out.push('pos'), e => out.push(e.code + ' ' + e.message), { timeout: 50 });",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(60));
    assert_eq!(f.eval("out.join()"), "3 Timeout expired");
    assert!(prompts(&f).is_empty(), "already allowed");
}

/// Camera/microphone: no device of a kind → NotFoundError without a
/// prompt; otherwise the prompt, and a granted request fails to start the
/// source (no capture support), with device labels visible after the grant.
/// Clipboard reads prompt, then return the platform's text.
#[test]
fn media_devices_and_clipboard_reads_need_permission() {
    let store = PermissionStore::in_memory();
    let engine = make_engine(&store, None);
    let mut f = prompting(&engine);
    f.run(
        "var out = [];\n\
         navigator.mediaDevices.enumerateDevices().then(l => out.push(l.map(d => d.kind + ':' + d.deviceId + ':' + d.label + ':' + String(d)).join()));\n\
         navigator.mediaDevices.getUserMedia({ audio: true }).catch(e => out.push(e.name + ' ' + e.message));",
    );
    wait_for(
        &mut f,
        "out.join('|')",
        "videoinput:::[object InputDeviceInfo]|NotFoundError Requested device not found",
    );
    assert!(prompts(&f).is_empty());
    f.run(
        "out = []; navigator.mediaDevices.getUserMedia({ video: true }).catch(e => out.push(e.name + ' ' + e.message));",
    );
    let end = Instant::now() + Duration::from_secs(2);
    while prompts(&f).is_empty() && Instant::now() < end {
        f.ctx.run_pending(Instant::now());
    }
    let p = prompts(&f).pop().expect("camera prompt");
    assert_eq!(p.names, vec![PermissionName::Camera]);
    store.answer(ORIGIN, &p.names, Answer::Allow, p.id);
    wait_for(
        &mut f,
        "out.join()",
        "NotReadableError Could not start video source",
    );
    f.run(
        "out = []; navigator.mediaDevices.enumerateDevices().then(l => out.push(l[0].label + ' ' + /^[0-9a-f]{64}$/.test(l[0].deviceId)));",
    );
    wait_for(&mut f, "out.join()", "Front Camera true");

    f.run(
        "out = []; navigator.clipboard.readText().then(t => out.push(t), e => out.push(e.name));",
    );
    f.ctx.run_pending(Instant::now());
    let p = prompts(&f).pop().expect("clipboard prompt");
    assert_eq!(p.names, vec![PermissionName::ClipboardRead]);
    store.answer(ORIGIN, &p.names, Answer::Allow, p.id);
    wait_for(&mut f, "out.join()", "copied text");
    store.answer(ORIGIN, &p.names, Answer::Block, 0);
    f.run("out = []; navigator.clipboard.readText().then(t => out.push(t), e => out.push(e.name + ' ' + e.message));");
    wait_for(
        &mut f,
        "out.join()",
        "NotAllowedError Read permission denied.",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A host that shows no prompts settles undecided requests as a dismissed
/// prompt would: `default`, PERMISSION_DENIED, "Permission dismissed".
#[test]
fn hosts_without_prompts_settle_requests_as_dismissed() {
    let store = PermissionStore::in_memory();
    let engine = make_engine(&store, None);
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    f.run(
        "var out = [];\n\
         Notification.requestPermission().then(r => out.push('notify ' + r + ' ' + Notification.permission));\n\
         navigator.geolocation.getCurrentPosition(() => out.push('pos'), e => out.push('geo ' + e.code));\n\
         navigator.mediaDevices.getUserMedia({ video: true }).catch(e => out.push(e.name + ' ' + e.message));",
    );
    wait_for(
        &mut f,
        "out.sort().join('|')",
        "NotAllowedError Permission dismissed|geo 1|notify default default",
    );
    assert!(prompts(&f).is_empty());
    assert_eq!(
        store.state(ORIGIN, PermissionName::Notifications),
        lumen_common::permissions::PermissionState::Prompt,
        "nothing counted"
    );
}

/// Insecure documents get no powerful features (Chrome): denied states,
/// no prompt, no `navigator.mediaDevices`, geolocation's secure-origin
/// error; unknown names reject like Chrome.
#[test]
fn insecure_documents_are_denied_without_prompts() {
    let store = PermissionStore::in_memory();
    let engine = make_engine(&store, None);
    let doc = DocBuilder::new("http://example.com/")
        .open("html", &[])
        .open("body", &[])
        .close()
        .close()
        .finish();
    let mut f = fixture_with(&engine, doc, MapFetcher::new());
    f.run(
        "var out = [Notification.permission, String(navigator.mediaDevices)];\n\
         Notification.requestPermission().then(r => out.push(r));\n\
         navigator.permissions.query({ name: 'geolocation' }).then(s => out.push(s.state));\n\
         navigator.permissions.query({ name: 'clipboard-write' }).then(s => out.push(s.state));\n\
         navigator.permissions.query({ name: 'bogus' }).catch(e => out.push(e.name));\n\
         navigator.geolocation.getCurrentPosition(() => {}, e => out.push(e.code + ' ' + e.message));",
    );
    f.ctx.run_pending(Instant::now() + Duration::from_millis(5));
    assert_eq!(
        f.eval("out.join('|')"),
        "denied|undefined|denied|granted|TypeError|denied|1 Only secure origins are allowed (see: https://goo.gl/Y0ZkNV)."
    );
    assert!(prompts(&f).is_empty());
}

/// Incognito: notification requests are denied after a delay without a
/// prompt (Chrome), and the normal profile's blocks apply.
#[test]
fn incognito_denies_notifications_and_inherits_blocks() {
    let normal = PermissionStore::in_memory();
    normal.answer(ORIGIN, &[PermissionName::Geolocation], Answer::Block, 0);
    normal.answer(ORIGIN, &[PermissionName::Camera], Answer::Allow, 0);
    let private = PermissionStore::incognito(&normal);
    let engine = make_engine(&private, None);
    let mut f = prompting(&engine);
    f.run(
        "var out = []; Notification.requestPermission().then(r => out.push(r));\n\
         navigator.permissions.query({ name: 'geolocation' }).then(s => out.push(s.state));\n\
         navigator.permissions.query({ name: 'camera' }).then(s => out.push(s.state));",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.eval("out.join()"), "denied,prompt");
    f.ctx.run_pending(Instant::now() + Duration::from_secs(4));
    wait_for(&mut f, "out.join()", "denied,prompt,denied");
    assert!(prompts(&f).is_empty());
    assert_eq!(
        normal.state(ORIGIN, PermissionName::Notifications),
        lumen_common::permissions::PermissionState::Prompt,
        "the normal profile is untouched"
    );
}

/// Device names never reach the realm before the grant, not even its own
/// platform code (whose builtins the page may have replaced).
#[test]
fn device_labels_stay_out_of_the_realm_without_permission() {
    let store = PermissionStore::in_memory();
    let mut f = prompting(&make_engine(&store, None));
    f.run(
        "var seen = [], out = [];\n\
         for (const k of ['filter', 'map', 'push']) {\n\
           const f = Array.prototype[k];\n\
           Array.prototype[k] = function (...a) { seen[seen.length] = JSON.stringify([this, a]); return f.apply(this, a); };\n\
         }\n\
         navigator.mediaDevices.enumerateDevices().then(l => { out[0] = l.length + ':' + l[0].label; });",
    );
    wait_for(&mut f, "out[0]", "1:");
    assert_eq!(
        f.eval("seen.some(s => s.includes('Front Camera'))"),
        "false"
    );
}
