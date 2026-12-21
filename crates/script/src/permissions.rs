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
//! Documents without a secure tuple origin, and frames of another origin
//! than their parent, are denied every permission without a prompt
//! (Chrome: powerful features need a secure context; cross-origin frames
//! need a Permissions Policy delegation, which Lumen does not model).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::msg::EngineEvent;
use lumen_common::permissions::{
    Answer, DeviceServices, GeoError, MediaDevice, NotificationAction, NotificationRequest,
    PermissionName, PermissionPrompt, PermissionState, PermissionStore, Position, SiteEvent,
    next_id, origin_key,
};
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
                SiteEvent::Notification { origin, id, kind } => hub.post_group(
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
    Clipboard(Option<String>),
}

/// The realm's permission key: its secure tuple origin, `None` when it
/// gets no permissions (insecure, opaque, or a cross-origin frame).
fn key(sh: &Shared) -> Option<String> {
    let origin = origin_key(&sh.doc_url())?;
    if sh.is_frame.get()
        && let Some(parent) = sh.parent_origin.borrow().as_deref()
        && parent != origin
    {
        return None;
    }
    Some(origin)
}

fn state_of(sh: &Shared, name: PermissionName) -> PermissionState {
    match key(sh) {
        Some(origin) => sh.perms.store.state(&origin, name),
        None => PermissionState::Denied,
    }
}

/// Subscribe the realm to its origin's permission channel (once).
fn subscribe(sh: &Shared, origin: &str) {
    if sh.perm_sub.get().is_none() {
        let realm = sh.hub_realm();
        let sub = sh
            .hub
            .subscribe(realm, origin.to_owned(), PERMISSION_CHANNEL.to_owned());
        sh.perm_sub.set(Some(sub));
    }
}

/// Send a platform answer for `request` to this realm.
fn reply(sh: &Shared, request: u32) -> impl FnOnce(PlatformAnswer) + Send + 'static {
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
            let origin = key(sh).unwrap_or_default();
            let rows = Array::new(ctx.clone())?;
            for (i, d) in list.into_iter().enumerate() {
                let row = Array::new(ctx.clone())?;
                row.set(0, d.kind.as_str())?;
                row.set(1, device_hash(sh, &origin, "id", &d.id))?;
                row.set(2, d.label)?;
                row.set(3, device_hash(sh, &origin, "group", &d.id))?;
                rows.set(i, row)?;
            }
            rows.into_value()
        }
        PlatformAnswer::Clipboard(text) => match text {
            Some(t) => rquickjs::String::from_str(ctx.clone(), &t)?.into_value(),
            None => Value::new_null(ctx.clone()),
        },
    })
}

/// Build `N.perm()`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let f = Object::new(ctx.clone())?;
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
        if let Some(origin) = key(&sh) {
            subscribe(&sh, &origin);
        }
        Ok(())
    });
    // Request `names` (comma-separated): 0 = decided (read `state`), -1 =
    // an incognito notification request (denied after a delay), -2 =
    // dismissed at once (the host shows no prompts), else the id of the
    // prompt now showing.
    def!("request", |sh, names: String| -> Result<f64> {
        let Some(origin) = key(&sh) else {
            return Ok(0.0);
        };
        let names: Vec<PermissionName> =
            names.split(',').filter_map(PermissionName::parse).collect();
        let states: Vec<PermissionState> = names
            .iter()
            .map(|&n| sh.perms.store.state(&origin, n))
            .collect();
        if states.contains(&PermissionState::Denied) || !states.contains(&PermissionState::Prompt) {
            return Ok(0.0);
        }
        subscribe(&sh, &origin);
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
        let gesture = sh.user_activation.get();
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
        if let Some(origin) = key(&sh)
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
        let Some(origin) = key(&sh) else {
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
    // Show a notification: its id, or 0 without permission.
    def!("notify", |sh,
                    title: String,
                    body: String,
                    icon: String,
                    tag: String,
                    flags: u32|
     -> Result<f64> {
        let Some(origin) = key(&sh) else {
            return Ok(0.0);
        };
        if sh.perms.store.state(&origin, PermissionName::Notifications) != PermissionState::Granted
        {
            return Ok(0.0);
        }
        subscribe(&sh, &origin);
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
