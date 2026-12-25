//! Permission natives (`N.perm()`, built on first use by the `perm` chunk):
//! the realm's view of the profile's
//! [`PermissionStore`](lumen_common::permissions::PermissionStore) and the
//! platform services behind granted permissions.
//!
//! A realm reads states synchronously (`Notification.permission`,
//! `navigator.permissions.query`). An undecided request emits
//! [`EngineEvent::PermissionPrompt`]; the shell writes the answer into the
//! store, whose listener (installed by `ScriptEngine::with_permissions`)
//! posts [`HubEvent::Permission`] to every realm of the origin that
//! subscribed — the requesting one settles its promise, others fire
//! `PermissionStatus` `change` events. Platform answers (position fixes,
//! devices, clipboard text) come back from helper threads as
//! [`HubEvent::Platform`] to the asking realm.
//!
//! Insecure documents and pages of opaque origin are denied every
//! permission without a prompt. Frames follow their permissions policy
//! (`lumen_common::security::PermissionsPolicy`: `allow` attributes and
//! `Permissions-Policy` headers of all ancestors) and act in the name of
//! the top-level document's origin, as in Chrome.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::Url;
use lumen_common::display_capture::Refusal;
use lumen_common::msg::EngineEvent;
use lumen_common::permissions::{
    Answer, CameraFormat, DeviceServices, GeoError, MediaDevice, MediaKind, NotificationAction,
    NotificationRequest, PermissionName, PermissionPrompt, PermissionState, PermissionStore,
    Position, SiteEvent, next_id, origin_key,
};
use lumen_common::tracks::Track;
use rquickjs::{Array, Ctx, Function, Object, Result, Value};

use crate::hub::{Hub, HubEvent, PERMISSION_CHANNEL};
use crate::shared::Shared;

/// A profile's permission store and platform services (one per
/// `ScriptEngine`, shared by its realms).
pub(crate) struct Perms {
    pub store: Arc<PermissionStore>,
    pub devices: Arc<dyn DeviceServices>,
}

impl Perms {
    /// `store` with its changes routed to the realms of `hub`.
    pub fn new(
        store: Arc<PermissionStore>,
        devices: Arc<dyn DeviceServices>,
        hub: &Arc<Hub>,
    ) -> Arc<Perms> {
        let weak = Arc::downgrade(hub);
        store.subscribe(move |event| {
            let Some(hub) = weak.upgrade() else { return };
            match event {
                SiteEvent::Changed {
                    origin, dismissed, ..
                } => hub.post_group(
                    origin,
                    PERMISSION_CHANNEL,
                    HubEvent::Permission {
                        dismissed: *dismissed,
                    },
                ),
                SiteEvent::Notification {
                    origin, id, kind, ..
                } => hub.post_group(
                    origin,
                    PERMISSION_CHANNEL,
                    HubEvent::NotificationEvent {
                        id: *id,
                        click: *kind == lumen_common::permissions::NotificationEventKind::Click,
                    },
                ),
            }
        });
        Arc::new(Perms { store, devices })
    }
}

/// What a platform service answered (see [`HubEvent::Platform`]).
#[derive(Clone, Debug)]
pub(crate) enum PlatformAnswer {
    Position(std::result::Result<Position, GeoError>),
    Devices(Vec<MediaDevice>),
    /// For `mstream.rs`: every device (it remembers them and shows script
    /// what it may see), a camera's formats, an opened device.
    Known(Vec<MediaDevice>),
    Formats(Vec<CameraFormat>),
    Track(std::result::Result<Arc<Track>, String>),
    /// What the user let the page see.
    Display(std::result::Result<crate::mstream::Display, Refusal>),
    Clipboard(Option<String>),
}

/// Whose permissions the document uses: the top-level document's secure
/// tuple origin (Chrome's permission delegation: a frame asks in the name
/// of the page the user is on). `None`: it gets none (insecure, or the top
/// document is opaque).
pub(crate) fn site(sh: &Shared) -> Option<String> {
    let url = sh.client().url;
    let policy = sh.with_doc(|d| d.security.as_ref().map(|s| s.policy.top().clone()));
    let Some(top) = policy else {
        return origin_key(&url);
    };
    // Insecure documents get nothing, wherever they are framed.
    if url.scheme() == "http" {
        origin_key(&url)?;
    }
    origin_key(&Url::parse(&top.ascii_serialization()).ok()?)
}

/// The key of `name`'s decisions for the document ([`site`]), `None` when
/// it does not have the permission's feature: geolocation, capture and
/// clipboard follow the frames' permissions policy; notifications and
/// persistent storage only documents of the top-level origin may ask for.
fn key(sh: &Shared, name: PermissionName) -> Option<String> {
    let allowed = sh.with_doc(|d| {
        d.security.as_ref().is_none_or(|s| {
            s.policy
                .allows(name)
                .unwrap_or_else(|| s.origin == *s.policy.top())
        })
    });
    if allowed { site(sh) } else { None }
}

pub(crate) fn state_of(sh: &Shared, name: PermissionName) -> PermissionState {
    match key(sh, name) {
        Some(origin) => sh.perms.store.state(&origin, name),
        // (`persist()` refuses there; Chrome's query does not say so.)
        None if name == PermissionName::PersistentStorage && site(sh).is_some() => {
            PermissionState::Prompt
        }
        None => PermissionState::Denied,
    }
}

/// Subscribe the realm to its origin's permission channel (once).
pub(crate) fn subscribe(sh: &Shared) {
    if sh.perm_sub.get().is_none()
        && let Some(origin) = site(sh)
    {
        let realm = sh.hub_realm();
        let sub = sh
            .hub
            .subscribe(realm, origin, PERMISSION_CHANNEL.to_owned());
        sh.perm_sub.set(Some(sub));
    }
}

/// Send a platform answer for `request` to this realm.
pub(crate) fn reply(sh: &Shared, request: u32) -> impl FnOnce(PlatformAnswer) + Send + 'static {
    let hub = sh.hub.clone();
    let realm = sh.hub_realm();
    move |answer| hub.send_to(realm, HubEvent::Platform { request, answer })
}

/// A per-origin device id like Chrome's (64 hex digits, stable for the
/// profile, different in incognito).
fn device_hash(sh: &Shared, origin: &str, salt: &str, id: &str) -> String {
    let profile = if sh.perms.store.is_incognito() {
        "incognito"
    } else {
        "normal"
    };
    let data = format!("lumen-media-device\0{profile}\0{salt}\0{origin}\0{id}");
    crate::webcrypto::digest("SHA-256", data.as_bytes())
        .unwrap_or_default()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The device and group ids script sees. (Those of the system's default
/// devices are fixed words, as in Chrome.)
pub(crate) fn device_ids(sh: &Shared, device: &MediaDevice) -> (String, String) {
    // (Ids are the frame's own site's, not the page's.)
    let origin = sh.origin().ascii_serialization();
    let id = match device.id.as_str() {
        alias @ ("default" | "communications") => alias.to_owned(),
        id => device_hash(sh, &origin, "id", id),
    };
    (id, device_hash(sh, &origin, "group", &device.group))
}

/// The devices this realm may see: all of a kind once its capture permission
/// is granted (speakers go with the microphone); before that one row without
/// id and label per kind present, as Chrome lists them.
pub(crate) fn visible_devices(sh: &Shared, list: &[MediaDevice]) -> Vec<[String; 4]> {
    let mut rows = Vec::new();
    for (kind, permission) in [
        (MediaKind::AudioInput, PermissionName::Microphone),
        (MediaKind::VideoInput, PermissionName::Camera),
        (MediaKind::AudioOutput, PermissionName::Microphone),
    ] {
        let name = || kind.as_str().to_owned();
        let mut devices = list.iter().filter(|d| d.kind == kind);
        if state_of(sh, permission) == PermissionState::Granted {
            rows.extend(devices.map(|d| {
                let (id, group) = device_ids(sh, d);
                [name(), id, d.label.clone(), group]
            }));
        } else if devices.next().is_some() {
            rows.push([name(), String::new(), String::new(), String::new()]);
        }
    }
    rows
}

/// A platform answer as script sees it: a position object (or `{code,
/// message}`), `[kind, deviceId, label, groupId]` rows, or the text.
pub(crate) fn answer_to_js<'js>(
    ctx: &Ctx<'js>,
    sh: &Shared,
    answer: PlatformAnswer,
) -> Result<Value<'js>> {
    Ok(match answer {
        PlatformAnswer::Position(Ok(p)) => {
            let o = Object::new(ctx.clone())?;
            o.set("latitude", p.latitude)?;
            o.set("longitude", p.longitude)?;
            o.set("accuracy", p.accuracy)?;
            o.set("altitude", p.altitude)?;
            o.set("altitudeAccuracy", p.altitude_accuracy)?;
            o.set("heading", p.heading)?;
            o.set("speed", p.speed)?;
            o.set("timestamp", p.timestamp)?;
            o.into_value()
        }
        PlatformAnswer::Position(Err(e)) => {
            let o = Object::new(ctx.clone())?;
            let (code, message) = match e {
                GeoError::Denied => (1, "User denied Geolocation".to_owned()),
                GeoError::Unavailable(m) => (2, m),
                GeoError::Timeout => (3, "Timeout expired".to_owned()),
            };
            o.set("code", code)?;
            o.set("message", message)?;
            o.into_value()
        }
        PlatformAnswer::Devices(list) => {
            let rows = Array::new(ctx.clone())?;
            for (i, device) in visible_devices(sh, &list).into_iter().enumerate() {
                rows.set(i, Vec::from(device))?;
            }
            rows.into_value()
        }
        answer @ (PlatformAnswer::Known(_)
        | PlatformAnswer::Formats(_)
        | PlatformAnswer::Track(_)
        | PlatformAnswer::Display(_)) => crate::mstream::answer_to_js(ctx, sh, answer)?,
        PlatformAnswer::Clipboard(text) => match text {
            Some(t) => rquickjs::String::from_str(ctx.clone(), &t)?.into_value(),
            None => Value::new_null(ctx.clone()),
        },
    })
}

/// Build `N.perm()`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let f = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            f.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
    }
    // The state of a store-backed permission (`""` for other names).
    def!("state", |sh, name: String| -> Result<&'static str> {
        Ok(PermissionName::parse(&name).map_or("", |n| state_of(&sh, n).as_str()))
    });
    // Subscribe to change events (a `PermissionStatus` exists).
    def!("watch", |sh| -> Result<()> {
        subscribe(&sh);
        Ok(())
    });
    // Request `names` (comma-separated): 0 = decided (read `state`), -1 =
    // an incognito notification request (denied after a delay), -2 =
    // dismissed at once (the host shows no prompts), else the id of the
    // prompt now showing.
    def!("request", |sh, names: String| -> Result<f64> {
        let Some(origin) = site(&sh) else {
            return Ok(0.0);
        };
        let names: Vec<PermissionName> =
            names.split(',').filter_map(PermissionName::parse).collect();
        let states: Vec<PermissionState> = names.iter().map(|&n| state_of(&sh, n)).collect();
        if states.contains(&PermissionState::Denied) || !states.contains(&PermissionState::Prompt) {
            return Ok(0.0);
        }
        subscribe(&sh);
        if sh.perms.store.is_incognito() && names == [PermissionName::Notifications] {
            return Ok(-1.0);
        }
        let ask: Vec<PermissionName> = names
            .iter()
            .zip(&states)
            .filter(|(_, s)| **s == PermissionState::Prompt)
            .map(|(&n, _)| n)
            .collect();
        if !sh.host.borrow().can_prompt() {
            return Ok(-2.0);
        }
        let id = next_id();
        let gesture = sh.activation();
        sh.host
            .borrow_mut()
            .emit(EngineEvent::PermissionPrompt(PermissionPrompt {
                id,
                origin,
                names: ask,
                gesture,
            }));
        Ok(id as f64)
    });
    // Chrome denies notification requests in incognito after a random
    // delay, as if the user had blocked them.
    def!("incognitoDeny", |sh| -> Result<()> {
        if let Some(origin) = key(&sh, PermissionName::Notifications)
            && sh.perms.store.is_incognito()
            && sh.perms.store.state(&origin, PermissionName::Notifications)
                == PermissionState::Prompt
        {
            sh.perms
                .store
                .answer(&origin, &[PermissionName::Notifications], Answer::Block, 0);
        }
        Ok(())
    });
    // `navigator.storage.persist()`: granted with notification permission
    // (one of Chrome's engagement heuristics), never prompted.
    def!("persist", |sh| -> Result<bool> {
        let Some(origin) = key(&sh, PermissionName::PersistentStorage) else {
            return Ok(false);
        };
        let store = &sh.perms.store;
        if store.state(&origin, PermissionName::PersistentStorage) == PermissionState::Granted {
            return Ok(true);
        }
        if store.state(&origin, PermissionName::Notifications) != PermissionState::Granted {
            return Ok(false);
        }
        store.answer(
            &origin,
            &[PermissionName::PersistentStorage],
            Answer::Allow,
            0,
        );
        Ok(true)
    });
    // One position fix for request `request` (the realm checked the
    // permission; checked again here).
    def!("locate", |sh,
                    request: u32,
                    high: bool,
                    timeout: Option<f64>|
     -> Result<bool> {
        if state_of(&sh, PermissionName::Geolocation) != PermissionState::Granted {
            return Ok(false);
        }
        let done = reply(&sh, request);
        let timeout = timeout
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map(|t| Duration::from_millis(t as u64));
        sh.perms.devices.locate(
            high,
            timeout,
            Box::new(move |r| done(PlatformAnswer::Position(r))),
        );
        Ok(true)
    });
    def!("devices", |sh, request: u32| -> Result<()> {
        let done = reply(&sh, request);
        sh.perms
            .devices
            .media_devices(Box::new(move |list| done(PlatformAnswer::Devices(list))));
        Ok(())
    });
    def!("readClipboard", |sh, request: u32| -> Result<bool> {
        if state_of(&sh, PermissionName::ClipboardRead) != PermissionState::Granted {
            return Ok(false);
        }
        let done = reply(&sh, request);
        sh.perms
            .devices
            .read_clipboard(Box::new(move |text| done(PlatformAnswer::Clipboard(text))));
        Ok(true)
    });
    // Whether the page may choose where its sound goes: by the permissions
    // policy, and as one who knows the devices.
    def!("speakers", |sh| -> Vec<bool> {
        let policy = sh.with_doc(|d| {
            let policy = d.security.as_ref().map(|s| &s.policy);
            policy.and_then(|p| p.allows_feature("speaker-selection"))
        });
        let known = state_of(&sh, PermissionName::Microphone) == PermissionState::Granted;
        vec![policy.unwrap_or(true), known]
    });
    // Show a notification: its id, or 0 without permission.
    def!("notify", |sh,
                    title: String,
                    body: String,
                    icon: String,
                    tag: String,
                    flags: u32|
     -> Result<f64> {
        let Some(origin) = key(&sh, PermissionName::Notifications) else {
            return Ok(0.0);
        };
        if sh.perms.store.state(&origin, PermissionName::Notifications) != PermissionState::Granted
        {
            return Ok(0.0);
        }
        subscribe(&sh);
        let id = next_id();
        sh.host
            .borrow_mut()
            .emit(EngineEvent::Notification(NotificationAction::Show(
                NotificationRequest {
                    id,
                    origin,
                    title,
                    body,
                    icon,
                    tag,
                    silent: flags & 1 != 0,
                    require_interaction: flags & 2 != 0,
                    actions: Vec::new(),
                },
            )));
        Ok(id as f64)
    });
    def!("closeNotification", |sh, id: f64| -> Result<()> {
        sh.host
            .borrow_mut()
            .emit(EngineEvent::Notification(NotificationAction::Close(
                id as u64,
            )));
        Ok(())
    });
    Ok(f)
}
