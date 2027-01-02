//! What service workers have beyond events of the network: the notifications
//! of a registration, windows they open or focus, and navigation preload.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::msg::TabId;
use lumen_common::net::{Fetcher, Redirect, Request};
use lumen_common::permissions::{
    NotificationAction, NotificationEventKind, NotificationRequest, PermissionName,
    PermissionState, PermissionStore, SiteEvent, next_id,
};
use rquickjs::{Ctx, Function, Object, Result};

use super::{ClientMsg, Registration, ServiceWorkers, SwClient, SwReply};
use crate::worker::ToWorker;

/// The browser around the service workers (they belong to no tab).
pub trait ServiceWorkerHost: Send + Sync {
    /// Show or close a notification; what the user does with it comes back
    /// through the permission store.
    fn notification(&self, action: NotificationAction);
    /// Open `url` in a new tab, then call [`ServiceWorkers::window_opened`]
    /// with `request`.
    fn open_window(&self, request: u32, url: Url);
    /// Bring a tab to the front.
    fn focus(&self, tab: TabId);
}

/// A notification of a registration, until it is closed.
#[derive(Clone)]
struct Note {
    id: u64,
    reg: u32,
    tag: String,
    /// Its attributes (`noteParts` in `sw.js`) and `data` (a packed message).
    info: Vec<String>,
    data: String,
}

/// A worker's promise of a [`WindowClient`] that has no document yet.
///
/// [`WindowClient`]: https://w3c.github.io/ServiceWorker/#windowclient
struct Opening {
    request: u32,
    reg: u32,
    job: u32,
    tab: Option<TabId>,
}

/// Navigation preload of a registration.
#[derive(Clone, Debug)]
pub(super) struct Preload {
    pub enabled: bool,
    pub header: String,
}

impl Default for Preload {
    fn default() -> Preload {
        Preload {
            enabled: false,
            header: "true".to_owned(),
        }
    }
}

#[derive(Default)]
pub(super) struct Outside {
    host: Option<Arc<dyn ServiceWorkerHost>>,
    store: Option<Arc<PermissionStore>>,
    notes: Vec<Note>,
    opening: Vec<Opening>,
    next_request: u32,
}

/// What a notification shows, as script gives it.
struct Shown {
    texts: [String; 4],
    silent: bool,
    require_interaction: bool,
    actions: Vec<(String, String)>,
    info: Vec<String>,
    data: String,
}

impl ServiceWorkers {
    fn outside(&self) -> std::sync::MutexGuard<'_, Outside> {
        self.outside.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Without a host nothing is shown and no window opens.
    pub fn set_host(&self, host: Arc<dyn ServiceWorkerHost>) {
        self.outside().host = Some(host);
    }

    /// For the workers of other processes.
    pub fn host(&self) -> Option<Arc<dyn ServiceWorkerHost>> {
        self.outside().host.clone()
    }

    /// Decisions about notifications, and what the user does with them.
    pub(crate) fn set_permissions(&self, store: Arc<PermissionStore>) {
        let manager = self.weak_self();
        store.subscribe(move |event| {
            if let SiteEvent::Notification {
                id, kind, action, ..
            } = event
                && let Some(manager) = manager.upgrade()
            {
                manager.notification_event(*id, *kind, action);
            }
        });
        self.outside().store = Some(store);
    }

    fn notifications(&self, origin: &str) -> PermissionState {
        let store = self.outside().store.clone();
        store.map_or(PermissionState::Denied, |store| {
            store.state(origin, PermissionName::Notifications)
        })
    }

    /// `false`: not allowed.
    fn show_note(&self, reg: &Registration, shown: Shown) -> bool {
        if self.notifications(&reg.origin) != PermissionState::Granted {
            return false;
        }
        let id = next_id();
        let [title, body, icon, tag] = shown.texts;
        let host = {
            let mut outside = self.outside();
            // One of the same tag is replaced.
            let same = |n: &Note| n.reg == reg.id && !tag.is_empty() && n.tag == tag;
            outside.notes.retain(|n| !same(n));
            outside.notes.push(Note {
                id,
                reg: reg.id,
                tag: tag.clone(),
                info: shown.info,
                data: shown.data,
            });
            outside.host.clone()
        };
        if let Some(host) = host {
            host.notification(NotificationAction::Show(NotificationRequest {
                id,
                origin: reg.origin.clone(),
                title,
                body,
                icon,
                tag,
                silent: shown.silent,
                require_interaction: shown.require_interaction,
                actions: shown.actions,
            }));
        }
        true
    }

    fn close_note(&self, reg: u32, id: u64) {
        let host = {
            let mut outside = self.outside();
            let count = outside.notes.len();
            outside.notes.retain(|n| (n.reg, n.id) != (reg, id));
            (outside.notes.len() < count)
                .then(|| outside.host.clone())
                .flatten()
        };
        if let Some(host) = host {
            host.notification(NotificationAction::Close(id));
        }
    }

    /// The registration is gone, and its notifications with it.
    pub(super) fn close_notes(&self, reg: u32) {
        let outside = self.outside();
        let ids = outside.notes.iter().filter(|n| n.reg == reg);
        let ids: Vec<u64> = ids.map(|n| n.id).collect();
        drop(outside);
        for id in ids {
            self.close_note(reg, id);
        }
    }

    /// The user clicked or closed a notification: its worker hears of it.
    fn notification_event(&self, id: u64, kind: NotificationEventKind, action: &str) {
        let note = {
            let mut outside = self.outside();
            let Some(at) = outside.notes.iter().position(|n| n.id == id) else {
                return;
            };
            match kind {
                NotificationEventKind::Click => outside.notes[at].clone(),
                NotificationEventKind::Close => outside.notes.remove(at),
            }
        };
        let Some(reg) = self.registration(note.reg) else {
            return;
        };
        let name = match kind {
            NotificationEventKind::Click => "notificationclick",
            NotificationEventKind::Close => "notificationclose",
        };
        let mut args = vec![
            name.to_owned(),
            action.to_owned(),
            note.id.to_string(),
            note.data,
        ];
        args.extend(note.info);
        // (The worker may have to start first.)
        let _ = std::thread::Builder::new()
            .name("lumen-sw-event".into())
            .spawn(move || {
                if let Some(runtime) = reg.ensure_runtime() {
                    let _ = runtime.tx.send(ToWorker::Event("notificationEvent", args));
                }
            });
    }

    // --- windows -----------------------------------------------------------

    /// `clients.openWindow()`: `job` is answered when the document is there.
    fn open_window(&self, reg: u32, job: u32, url: Url) {
        let (host, request) = {
            let mut outside = self.outside();
            outside.next_request = outside.next_request.wrapping_add(1);
            let request = outside.next_request;
            if outside.host.is_some() {
                outside.opening.push(Opening {
                    request,
                    reg,
                    job,
                    tab: None,
                });
            }
            (outside.host.clone(), request)
        };
        match host {
            Some(host) => host.open_window(request, url),
            None => self.answer(reg, job, None),
        }
    }

    /// The host opened (or could not open) the tab of `request`, which shows
    /// a document of `origin`.
    pub fn window_opened(&self, request: u32, tab: Option<TabId>, url: &Url) {
        let opening = {
            let mut outside = self.outside();
            let Some(at) = outside.opening.iter().position(|o| o.request == request) else {
                return;
            };
            let origin = self
                .registration(outside.opening[at].reg)
                .map(|r| r.origin.clone());
            // A window of another origin is nobody's client.
            if tab.is_some() && origin == Some(url.origin().ascii_serialization()) {
                outside.opening[at].tab = tab;
                None
            } else {
                Some(outside.opening.remove(at))
            }
        };
        if let Some(opening) = opening {
            self.answer(opening.reg, opening.job, None);
            return;
        }
        // Its document may be here already.
        let clients = self.live_clients();
        if let Some(client) = clients.iter().find(|c| c.tab == tab && !c.nested) {
            self.window_arrived(client);
        }
    }

    /// A document of a tab a worker waits for.
    pub(super) fn window_arrived(&self, client: &SwClient) {
        if client.nested {
            return;
        }
        let done = {
            let mut outside = self.outside();
            let at = outside
                .opening
                .iter()
                .position(|o| o.tab.is_some() && o.tab == client.tab);
            at.map(|at| outside.opening.remove(at))
        };
        if let Some(opening) = done {
            let own = self
                .registration(opening.reg)
                .is_some_and(|r| r.origin == client.origin);
            self.answer(opening.reg, opening.job, own.then_some(client));
        }
    }

    /// `client.focus()`; `false`: it is gone.
    fn focus_client(&self, reg: u32, job: u32, client: u32) -> bool {
        let Some(client) = self.client_of_reg(reg, client) else {
            return false;
        };
        let host = self.outside().host.clone();
        if let (Some(host), Some(tab)) = (host, client.tab) {
            host.focus(tab);
            client.set_view(true, true);
        }
        self.answer(reg, job, Some(&client));
        true
    }

    /// `client.navigate()`; `false`: it is gone, or not controlled.
    fn navigate_client(&self, reg: u32, job: u32, client: u32, url: Url) -> bool {
        let controlled = self.registration(reg).is_some_and(|r| {
            let clients = self.clients_of(&r, false);
            clients.iter().any(|c| c.id == client)
        });
        let Some(client) = self.client_of_reg(reg, client).filter(|_| controlled) else {
            return false;
        };
        let origin = url.origin().ascii_serialization();
        if origin == client.origin && client.tab.is_some() && !client.nested {
            self.outside().opening.push(Opening {
                request: 0,
                reg,
                job,
                tab: client.tab,
            });
        } else {
            self.answer(reg, job, None);
        }
        let url = url.into();
        self.push_to_client(client.id, ClientMsg::Navigate { url });
        true
    }

    fn client_of_reg(&self, reg: u32, id: u32) -> Option<Arc<SwClient>> {
        let origin = self.registration(reg)?.origin.clone();
        let clients = self.live_clients();
        clients
            .into_iter()
            .find(|c| c.id == id && c.origin == origin)
    }

    fn answer(&self, reg: u32, job: u32, client: Option<&SwClient>) {
        let runtime = self
            .registration(reg)
            .and_then(|r| r.state().runtime.clone());
        if let Some(runtime) = runtime {
            let mut args = vec![job.to_string()];
            args.extend(client.map(SwClient::row).unwrap_or_default());
            let _ = runtime.tx.send(ToWorker::Event("clientAnswer", args));
        }
    }

    // --- navigation preload ------------------------------------------------

    /// Fetch what `request` navigates to while its worker starts to answer
    /// the event `id`; `false`: not asked for.
    pub(super) fn preload(&self, reg: &Registration, request: &Request) -> Option<PreloadFetch> {
        let preload = reg.state().preload.clone();
        if !preload.enabled
            || !request.destination.is_navigation()
            || request.method != lumen_common::net::Method::Get
        {
            return None;
        }
        let fetcher = self.base.lock().unwrap().clone()?;
        let mut request = request.clone();
        request.redirect = Redirect::Manual;
        request.headers.push((
            "Service-Worker-Navigation-Preload".to_owned(),
            preload.header,
        ));
        Some(PreloadFetch { fetcher, request })
    }
}

/// A preload request on its way.
pub(super) struct PreloadFetch {
    fetcher: Arc<dyn Fetcher>,
    request: Request,
}

impl PreloadFetch {
    pub fn start(self, id: u32, to: std::sync::mpsc::Sender<ToWorker>) {
        let _ = std::thread::Builder::new()
            .name("lumen-sw-preload".into())
            .spawn(move || {
                let response = self.fetcher.fetch(&self.request).ok();
                let _ = to.send(ToWorker::Preload {
                    id,
                    response: response.map(|r| SwReply {
                        status: r.status,
                        headers: r.headers,
                        body: r.body,
                    }),
                });
            });
    }
}

/// `N.outside`: notifications and navigation preload of the registrations of
/// `origin` (a page may name all of them, a worker has its own).
pub(super) fn natives<'js>(
    ctx: &Ctx<'js>,
    manager: std::sync::Weak<ServiceWorkers>,
    origin: impl Fn() -> String + Clone + 'js,
) -> Result<Object<'js>> {
    let out = crate::natives::private_object(ctx)?;
    let find = move |id: u32| {
        let manager = manager.upgrade()?;
        let reg = manager.own_registration(&origin(), id)?;
        Some((manager, reg))
    };
    let own = find.clone();
    out.set(
        "permission",
        Function::new(ctx.clone(), move |reg: u32| {
            own(reg).map_or("denied", |(manager, reg)| {
                match manager.notifications(&reg.origin) {
                    PermissionState::Granted => "granted",
                    PermissionState::Denied => "denied",
                    PermissionState::Prompt => "default",
                }
            })
        })?,
    )?;
    let own = find.clone();
    out.set(
        "show",
        Function::new(
            ctx.clone(),
            move |reg: u32,
                  texts: Vec<String>,
                  flags: u32,
                  actions: Vec<String>,
                  info: Vec<String>,
                  data: String| {
                let Some((manager, reg)) = own(reg) else {
                    return false;
                };
                let shown = Shown {
                    texts: texts.try_into().unwrap_or_default(),
                    silent: flags & 1 != 0,
                    require_interaction: flags & 2 != 0,
                    actions: actions
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|[name, title]| (name.clone(), title.clone()))
                        .collect(),
                    info,
                    data,
                };
                manager.show_note(&reg, shown)
            },
        )?,
    )?;
    let own = find.clone();
    out.set(
        "notes",
        Function::new(
            ctx.clone(),
            move |reg: u32, tag: String| -> Vec<Vec<String>> {
                let Some((manager, reg)) = own(reg) else {
                    return Vec::new();
                };
                let outside = manager.outside();
                let notes = outside.notes.iter();
                notes
                    .filter(|n| n.reg == reg.id && (tag.is_empty() || n.tag == tag))
                    .map(|n| {
                        let mut row = vec![n.id.to_string(), n.data.clone()];
                        row.extend_from_slice(&n.info);
                        row
                    })
                    .collect()
            },
        )?,
    )?;
    let own = find.clone();
    out.set(
        "close",
        Function::new(ctx.clone(), move |reg: u32, id: f64| {
            if let Some((manager, reg)) = own(reg) {
                manager.close_note(reg.id, id as u64);
            }
        })?,
    )?;
    let own = find.clone();
    out.set(
        "preload",
        Function::new(ctx.clone(), move |reg: u32| -> Vec<String> {
            let preload = own(reg).map(|(_, reg)| reg.state().preload.clone());
            let preload = preload.unwrap_or_default();
            vec![u8::from(preload.enabled).to_string(), preload.header]
        })?,
    )?;
    let own = find.clone();
    // Whether there is an active worker to preload for (`is_active`: the one
    // that asks is, be that known here or still on its way).
    out.set(
        "setPreload",
        Function::new(
            ctx.clone(),
            move |reg: u32, enabled: bool, is_active: bool| -> bool {
                let Some((manager, reg)) =
                    own(reg).filter(|(_, reg)| is_active || reg.active_or_installed())
                else {
                    return false;
                };
                reg.state().preload.enabled = enabled;
                manager.save_locked(&manager.inner.lock().unwrap());
                true
            },
        )?,
    )?;
    out.set(
        "setPreloadHeader",
        Function::new(ctx.clone(), move |reg: u32, value: String| {
            if let Some((manager, reg)) = find(reg) {
                reg.state().preload.header = value;
                manager.save_locked(&manager.inner.lock().unwrap());
            }
        })?,
    )?;
    Ok(out)
}

/// What only a service worker asks for: windows.
pub(super) fn window_natives<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    manager: &std::sync::Weak<ServiceWorkers>,
    reg: u32,
) -> Result<()> {
    let own = manager.clone();
    n.set(
        "swOpen",
        Function::new(ctx.clone(), move |job: u32, url: String| {
            if let (Some(manager), Ok(url)) = (own.upgrade(), Url::parse(&url)) {
                manager.open_window(reg, job, url);
            }
        })?,
    )?;
    let own = manager.clone();
    n.set(
        "swFocus",
        Function::new(ctx.clone(), move |job: u32, client: u32| -> bool {
            let manager = own.upgrade();
            manager.is_some_and(|manager| manager.focus_client(reg, job, client))
        })?,
    )?;
    let own = manager.clone();
    n.set(
        "swNavigate",
        Function::new(
            ctx.clone(),
            move |job: u32, client: u32, url: String| -> bool {
                let (Some(manager), Ok(url)) = (own.upgrade(), Url::parse(&url)) else {
                    return false;
                };
                manager.navigate_client(reg, job, client, url)
            },
        )?,
    )
}
