//! Site permissions, shell side: the prompt Chrome anchors under the
//! omnibox ("<origin> wants to" + the requested capabilities + Chrome's
//! buttons), its per-tab queue, page notifications as Windows toasts, and
//! the platform services granted permissions use ([`SystemDevices`]:
//! `Windows.Devices.Geolocation`, device enumeration, the clipboard).
//!
//! The decisions live in the profile's
//! [`PermissionStore`](lumen_common::permissions::PermissionStore): an
//! answer is written there and every document of the origin hears about it
//! through the script engine (see `lumen_script` `permissions.rs`).
//!
//! Chrome's prompt (current desktop wording): geolocation, camera and
//! microphone offer "Allow while visiting the site", "Allow this time" and
//! "Never allow" stacked; notifications and clipboard reads "Allow" and
//! "Block" in a row; ✕ dismisses (three dismissals embargo the origin for a
//! week). Prompts of background tabs wait until their tab is shown; a
//! prompt whose tab navigates or closes is ignored (four ignores embargo).
//! Duplicate requests of one tab share a prompt (Chrome coalesces them).
//!
//! Toasts: an unpackaged app may show WinRT toasts under an AppUserModelID
//! registered in `HKCU\Software\Classes\AppUserModelId` (written with
//! `reg.exe` on first use, no installer needed); clicks and dismissals come
//! back on WinRT threads through the `Activated`/`Dismissed` events while
//! Lumen runs (no COM activator: a click after exit does nothing). With
//! `LUMEN_AUTOMATION` no toast is shown: `lumen-notification: …` is printed
//! instead and the `notification click|close` command answers.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use lumen_common::msg::TabId;
use lumen_common::permissions::{
    Answer, CaptureCallback, CaptureRequest, ClipboardCallback, DeviceServices, DevicesCallback,
    FormatsCallback, GeoError, NotificationRequest, PermissionName, PermissionPrompt,
    PermissionState, PermissionStore, Position, PositionCallback, display_origin,
};
use lumen_common::{Point, Rect};
use lumen_media::capture;

/// A prompt waiting in a tab.
#[derive(Clone, Debug)]
pub struct Queued {
    pub tab: TabId,
    pub prompt: PermissionPrompt,
    /// Later requests of the same tab for the same permissions, answered
    /// with this prompt.
    pub duplicates: Vec<u64>,
    pub store: Arc<PermissionStore>,
}

/// The prompts of a window's tabs, oldest first; each tab shows its first.
#[derive(Debug, Default)]
pub struct PromptQueue {
    items: Vec<Queued>,
}

impl PromptQueue {
    /// Queue `prompt` of `tab`; `false` when it joined an equal prompt of
    /// the same tab instead.
    pub fn push(
        &mut self,
        tab: TabId,
        prompt: PermissionPrompt,
        store: Arc<PermissionStore>,
    ) -> bool {
        if let Some(q) = self.items.iter_mut().find(|q| {
            q.tab == tab && q.prompt.origin == prompt.origin && q.prompt.names == prompt.names
        }) {
            q.duplicates.push(prompt.id);
            return false;
        }
        self.items.push(Queued {
            tab,
            prompt,
            duplicates: Vec::new(),
            store,
        });
        true
    }

    /// The prompt `tab` shows.
    pub fn current(&self, tab: TabId) -> Option<&Queued> {
        self.items.iter().find(|q| q.tab == tab)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Answer `tab`'s prompt: the decision goes to the store; returns it.
    pub fn answer(&mut self, tab: TabId, answer: Answer) -> Option<Queued> {
        let i = self.items.iter().position(|q| q.tab == tab)?;
        let q = self.items.remove(i);
        settle(&q, answer);
        Some(q)
    }

    /// `tab` navigated or closed: its prompts go unanswered.
    pub fn ignore_tab(&mut self, tab: TabId) -> bool {
        let before = self.items.len();
        let (gone, kept): (Vec<Queued>, Vec<Queued>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|q| q.tab == tab);
        self.items = kept;
        for q in &gone {
            settle(q, Answer::Ignore);
        }
        before != self.items.len()
    }

    /// Drop prompts of tabs that no longer exist (ignored) and prompts
    /// decided elsewhere (another tab's answer, settings). Returns whether
    /// anything went.
    pub fn sweep(&mut self, alive: impl Fn(TabId) -> bool) -> bool {
        let before = self.items.len();
        let mut i = 0;
        while i < self.items.len() {
            let q = &self.items[i];
            if !alive(q.tab) {
                let q = self.items.remove(i);
                settle(&q, Answer::Ignore);
            } else if q
                .prompt
                .names
                .iter()
                .all(|&n| q.store.state(&q.prompt.origin, n) != PermissionState::Prompt)
            {
                self.items.remove(i);
            } else {
                i += 1;
            }
        }
        before != self.items.len()
    }
}

/// Write `answer` for `q` (and its duplicates) to the store.
fn settle(q: &Queued, answer: Answer) {
    let p = &q.prompt;
    q.store.answer(&p.origin, &p.names, answer, p.id);
    if matches!(answer, Answer::Dismiss | Answer::Ignore) {
        // Decisions reach every document; a dismissal only its request.
        for &id in &q.duplicates {
            q.store.settle_unanswered(&p.origin, &p.names, id);
        }
    }
}

/// The automation line for a prompt that opens.
pub fn marker(prompt: &PermissionPrompt) -> String {
    let names: Vec<&str> = prompt.names.iter().map(|n| n.as_str()).collect();
    format!("lumen-permission: {} {}", prompt.origin, names.join(","))
}

/// The prompt's title: Chrome's "<origin> wants to".
pub fn title(origin: &str) -> String {
    format!("{} wants to", display_origin(origin))
}

/// The buttons of a prompt for `names`, in Chrome's order.
pub fn buttons(names: &[PermissionName]) -> &'static [Answer] {
    if names.iter().all(|n| n.one_time()) {
        &[Answer::Allow, Answer::AllowOnce, Answer::Block]
    } else {
        &[Answer::Allow, Answer::Block]
    }
}

/// A button's label (`stacked`: the one-time prompt's three buttons).
pub fn button_label(answer: Answer, stacked: bool) -> &'static str {
    match (answer, stacked) {
        (Answer::Allow, true) => "Allow while visiting the site",
        (Answer::Allow, false) => "Allow",
        (Answer::AllowOnce, _) => "Allow this time",
        (Answer::Block, true) => "Never allow",
        _ => "Block",
    }
}

/// What is under the pointer on the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptHit {
    Close,
    Button(usize),
    /// The rest of the bubble (swallows the pointer).
    Bubble,
}

/// Prompt width (Chrome's permission bubble), window CSS px.
pub const PROMPT_WIDTH: f32 = 320.0;

/// Where the prompt's parts go (window CSS px; 4 px grid).
#[derive(Clone, Debug, PartialEq)]
pub struct PromptLayout {
    pub rect: Rect,
    pub title: Rect,
    pub close: Rect,
    /// One row per requested permission.
    pub lines: Vec<Rect>,
    /// Each button's answer and rect.
    pub buttons: Vec<(Answer, Rect)>,
    /// The buttons are the one-time prompt's full-width stack.
    pub stacked: bool,
}

impl PromptLayout {
    /// Below `top` at the omnibox's left edge `x` (its site icon), inside a
    /// window `width` wide; `measure` gives a label's text width.
    pub fn new(
        x: f32,
        top: f32,
        width: f32,
        names: &[PermissionName],
        measure: &dyn Fn(&str) -> f32,
    ) -> PromptLayout {
        const PAD: f32 = 16.0;
        const BUTTON_H: f32 = 32.0;
        let w = PROMPT_WIDTH;
        let x = x.min(width - w - 8.0).max(0.0);
        let inner = w - 2.0 * PAD;
        let title = Rect::new(x + PAD, top + PAD, inner - 28.0, 20.0);
        let close = Rect::new(x + w - 12.0 - 24.0, top + 12.0, 24.0, 24.0);
        let mut y = title.max_y() + 8.0;
        let lines = names
            .iter()
            .map(|_| {
                let r = Rect::new(x + PAD, y, inner, 20.0);
                y += 24.0;
                r
            })
            .collect::<Vec<_>>();
        y += 12.0;
        let answers = buttons(names);
        let stacked = answers.len() == 3;
        let mut rects = Vec::with_capacity(answers.len());
        if stacked {
            for &a in answers {
                rects.push((a, Rect::new(x + PAD, y, inner, BUTTON_H)));
                y += BUTTON_H + 8.0;
            }
            y -= 8.0;
        } else {
            // Right-aligned row, Allow first (Chrome on Windows).
            let widths: Vec<f32> = answers
                .iter()
                .map(|&a| (measure(button_label(a, false)).ceil() + 32.0).max(72.0))
                .collect();
            let mut bx = x + w - PAD - widths.iter().sum::<f32>() - 8.0 * (widths.len() - 1) as f32;
            for (&a, bw) in answers.iter().zip(widths) {
                rects.push((a, Rect::new(bx, y, bw, BUTTON_H)));
                bx += bw + 8.0;
            }
            y += BUTTON_H;
        }
        let rect = Rect::new(x, top, w, y + PAD - top);
        PromptLayout {
            rect,
            title,
            close,
            lines,
            buttons: rects,
            stacked,
        }
    }

    pub fn hit(&self, p: Point) -> Option<PromptHit> {
        if !self.rect.contains(p) {
            return None;
        }
        if self.close.contains(p) {
            return Some(PromptHit::Close);
        }
        Some(
            self.buttons
                .iter()
                .position(|(_, r)| r.contains(p))
                .map_or(PromptHit::Bubble, PromptHit::Button),
        )
    }
}

// --- Notifications ----------------------------------------------------------

/// A shown page notification: who showed it and its toast.
struct Shown {
    /// `None`: a service worker did.
    tab: Option<TabId>,
    origin: String,
    store: Arc<PermissionStore>,
    #[cfg(windows)]
    toast: Option<windows::UI::Notifications::ToastNotification>,
}

/// Every shown notification of the process, by id (they outlive windows
/// and are clicked from WinRT threads).
fn shown() -> std::sync::MutexGuard<'static, HashMap<u64, Shown>> {
    static SHOWN: LazyLock<Mutex<HashMap<u64, Shown>>> = LazyLock::new(Mutex::default);
    SHOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The automation line for a notification.
pub fn notification_marker(req: &NotificationRequest) -> String {
    format!(
        "lumen-notification: {} {}{}",
        req.origin,
        req.title.escape_debug(),
        if req.body.is_empty() {
            String::new()
        } else {
            format!(" | {}", req.body.escape_debug())
        }
    )
}

/// Called with a notification's id and the button clicked (empty: none), or
/// `None` when the user closed it; from any thread.
pub type NotificationListener = Arc<dyn Fn(u64, Option<String>) + Send + Sync>;

/// Show `req` for `tab` (a toast, or the automation line); `icon` is the
/// fetched icon file, if any.
pub fn show_notification(
    tab: Option<TabId>,
    req: &NotificationRequest,
    store: Arc<PermissionStore>,
    icon: Option<std::path::PathBuf>,
    event: NotificationListener,
) {
    let mut map = shown();
    if std::env::var_os("LUMEN_AUTOMATION").is_some() {
        eprintln!("{}", notification_marker(req));
        map.insert(
            req.id,
            Shown {
                tab,
                origin: req.origin.clone(),
                store,
                #[cfg(windows)]
                toast: None,
            },
        );
        return;
    }
    #[cfg(not(windows))]
    let _ = (icon, event);
    #[cfg(windows)]
    let toast = match toast::show(req, icon.as_deref(), event) {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("lumen: notification: {e}");
            None
        }
    };
    map.insert(
        req.id,
        Shown {
            tab,
            origin: req.origin.clone(),
            store,
            #[cfg(windows)]
            toast,
        },
    );
}

/// `notification.close()` from the page.
pub fn close_notification(id: u64) {
    let Some(s) = shown().remove(&id) else { return };
    #[cfg(windows)]
    if let Some(t) = s.toast {
        toast::hide(&t);
    }
    let _ = s;
}

/// The newest shown notification (automation `notification click`).
pub fn newest_notification() -> Option<u64> {
    shown().keys().max().copied()
}

/// The user clicked (`button`) or closed (`None`) notification `id`: tell its
/// documents and workers; returns the tab that showed it (a click focuses it).
pub fn notification_event(id: u64, button: Option<&str>) -> Option<TabId> {
    let (tab, origin, store) = {
        let mut map = shown();
        let s = if button.is_some() {
            map.get(&id)?
        } else {
            &map.remove(&id)?
        };
        (s.tab, s.origin.clone(), s.store.clone())
    };
    let kind = if button.is_some() {
        lumen_common::permissions::NotificationEventKind::Click
    } else {
        lumen_common::permissions::NotificationEventKind::Close
    };
    store.notification_event(&origin, id, kind, button.unwrap_or_default());
    tab
}

#[cfg(windows)]
mod toast {
    use std::path::Path;
    use std::sync::{Arc, LazyLock};

    use lumen_common::permissions::NotificationRequest;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        ToastActivatedEventArgs, ToastDismissalReason, ToastDismissedEventArgs, ToastNotification,
        ToastNotificationManager, ToastNotifier,
    };
    use windows::core::{HSTRING, IInspectable, Interface, Ref};

    /// Lumen's AppUserModelID (registered per user on first use).
    const AUMID: &str = "Lumen.Browser";

    fn notifier() -> windows::core::Result<ToastNotifier> {
        static REGISTERED: LazyLock<()> = LazyLock::new(register);
        LazyLock::force(&REGISTERED);
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))
    }

    /// `HKCU\Software\Classes\AppUserModelId\Lumen.Browser`: the name (and
    /// icon) Windows shows on Lumen's toasts.
    fn register() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{AUMID}");
        let mut values = vec![("DisplayName", "Lumen".to_owned())];
        if let Ok(exe) = std::env::current_exe() {
            values.push(("IconUri", exe.display().to_string()));
        }
        for (name, value) in values {
            let _ = std::process::Command::new("reg")
                .args(["add", &key, "/v", name, "/t", "REG_SZ", "/d", &value, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    fn xml_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                c if (c as u32) < 0x20 && c != '\n' && c != '\t' => {}
                c => out.push(c),
            }
        }
        out
    }

    /// Chrome's Windows toast: title, body, the origin as attribution, the
    /// page's icon as the app logo.
    pub(super) fn xml(req: &NotificationRequest, icon: Option<&Path>) -> String {
        let mut x = String::from("<toast><visual><binding template=\"ToastGeneric\">");
        x.push_str(&format!("<text>{}</text>", xml_escape(&req.title)));
        if !req.body.is_empty() {
            x.push_str(&format!("<text>{}</text>", xml_escape(&req.body)));
        }
        x.push_str(&format!(
            "<text placement=\"attribution\">{}</text>",
            xml_escape(lumen_common::permissions::display_origin(&req.origin))
        ));
        if let Some(icon) = icon {
            x.push_str(&format!(
                "<image placement=\"appLogoOverride\" src=\"{}\"/>",
                xml_escape(&icon.display().to_string())
            ));
        }
        x.push_str("</binding></visual>");
        if !req.actions.is_empty() {
            x.push_str("<actions>");
            for (name, title) in &req.actions {
                x.push_str(&format!(
                    "<action content=\"{}\" arguments=\"{}\"/>",
                    xml_escape(title),
                    xml_escape(name)
                ));
            }
            x.push_str("</actions>");
        }
        if req.silent {
            x.push_str("<audio silent=\"true\"/>");
        }
        x.push_str("</toast>");
        if req.require_interaction {
            x = x.replacen("<toast>", "<toast scenario=\"reminder\">", 1);
        }
        x
    }

    pub(super) fn show(
        req: &NotificationRequest,
        icon: Option<&Path>,
        event: super::NotificationListener,
    ) -> windows::core::Result<ToastNotification> {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(xml(req, icon)))?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        if !req.tag.is_empty() {
            // A shown toast with the same tag and group is replaced.
            let tag: String = req.tag.chars().take(64).collect();
            toast.SetTag(&HSTRING::from(tag))?;
            let group: String = req.origin.chars().take(64).collect();
            toast.SetGroup(&HSTRING::from(group))?;
        }
        let id = req.id;
        let clicked = Arc::clone(&event);
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, args: Ref<'_, IInspectable>| {
                let args = args
                    .as_ref()
                    .and_then(|a| a.cast::<ToastActivatedEventArgs>().ok());
                let button = args.and_then(|a| a.Arguments().ok());
                clicked(id, Some(button.unwrap_or_default().to_string_lossy()));
                Ok(())
            },
        ))?;
        toast.Dismissed(&TypedEventHandler::<
            ToastNotification,
            ToastDismissedEventArgs,
        >::new(
            move |_, args: Ref<'_, ToastDismissedEventArgs>| {
                if let Some(args) = args.as_ref()
                    && args.Reason()? == ToastDismissalReason::UserCanceled
                {
                    event(id, None);
                }
                Ok(())
            },
        ))?;
        notifier()?.Show(&toast)?;
        Ok(toast)
    }

    pub(super) fn hide(toast: &ToastNotification) {
        if let Ok(n) = notifier() {
            let _ = n.Hide(toast);
        }
    }
}

// --- Platform services --------------------------------------------------------

/// The Windows services behind granted permissions. Positions come from
/// `Windows.Devices.Geolocation.Geolocator` (Windows' location setting for
/// desktop apps applies: off ⇒ `PERMISSION_DENIED`), unless
/// `LUMEN_GEOLOCATION=<lat>,<lon>[,<accuracy>]` pins one (tests, like
/// Chrome's geolocation override); automation runs never ask Windows
/// unless `LUMEN_GEOLOCATION=system`. Cameras and microphones are those of
/// [`lumen_media::capture`], clipboard text comes from the shell clipboard.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDevices;

/// `LUMEN_GEOLOCATION` as a fixed position (`None`: not set, or `system`).
fn pinned_position(value: Option<&str>) -> Option<Result<Position, GeoError>> {
    let v = value?.trim();
    if v.eq_ignore_ascii_case("system") {
        return None;
    }
    let nums: Vec<f64> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    Some(match nums.as_slice() {
        [lat, lon, rest @ ..] => Ok(Position {
            latitude: *lat,
            longitude: *lon,
            accuracy: rest.first().copied().unwrap_or(20.0),
            timestamp: unix_millis(),
            ..Position::default()
        }),
        _ => Err(GeoError::Unavailable(
            "Position update is unavailable".to_owned(),
        )),
    })
}

fn unix_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

impl DeviceServices for SystemDevices {
    fn locate(&self, high_accuracy: bool, timeout: Option<Duration>, done: PositionCallback) {
        let env = std::env::var("LUMEN_GEOLOCATION").ok();
        if let Some(fixed) = pinned_position(env.as_deref()) {
            done(fixed);
            return;
        }
        if env.is_none() && std::env::var_os("LUMEN_AUTOMATION").is_some() {
            done(Err(GeoError::Unavailable(
                "Position update is unavailable".to_owned(),
            )));
            return;
        }
        let _ = std::thread::Builder::new()
            .name("lumen-geolocation".into())
            .spawn(move || done(system_position(high_accuracy, timeout)));
    }

    fn media_devices(&self, done: DevicesCallback) {
        let _ = std::thread::Builder::new()
            .name("lumen-devices".into())
            .spawn(move || done(capture::devices()));
    }

    fn camera_formats(&self, id: &str, done: FormatsCallback) {
        let id = id.to_owned();
        let _ = std::thread::Builder::new()
            .name("lumen-camera-formats".into())
            .spawn(move || done(capture::camera_formats(&id)));
    }

    fn capture(&self, request: CaptureRequest, done: CaptureCallback) {
        let _ = std::thread::Builder::new()
            .name("lumen-capture-open".into())
            .spawn(move || done(capture::open(request)));
    }

    fn watch_media_devices(
        &self,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn std::any::Any + Send>> {
        capture::watch(&changed)
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        let _ = std::thread::Builder::new()
            .name("lumen-clipboard".into())
            .spawn(move || done(crate::clipboard::paste()));
    }
}

#[cfg(windows)]
fn system_position(high: bool, timeout: Option<Duration>) -> Result<Position, GeoError> {
    use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy};
    use windows::Foundation::TimeSpan;
    let unavailable = |e: windows::core::Error| GeoError::Unavailable(e.message());
    let access = Geolocator::RequestAccessAsync()
        .and_then(|op| op.join())
        .map_err(unavailable)?;
    if access != GeolocationAccessStatus::Allowed {
        return Err(GeoError::Denied);
    }
    let g = Geolocator::new().map_err(unavailable)?;
    let _ = g.SetDesiredAccuracy(if high {
        PositionAccuracy::High
    } else {
        PositionAccuracy::Default
    });
    let op = match timeout {
        Some(t) => g.GetGeopositionAsyncWithAgeAndTimeout(
            TimeSpan::from_ticks(0),
            TimeSpan::from_millis(t.as_millis().min(i64::MAX as u128) as i64),
        ),
        None => g.GetGeopositionAsync(),
    };
    // ERROR_TIMEOUT (0x800705B4) is the Geolocator's timeout.
    let pos = op.and_then(|op| op.join()).map_err(|e| {
        if e.code().0 as u32 == 0x8007_05B4 {
            GeoError::Timeout
        } else {
            unavailable(e)
        }
    })?;
    let c = pos.Coordinate().map_err(unavailable)?;
    let p = c.Point().and_then(|p| p.Position()).map_err(unavailable)?;
    let opt = |r: windows::core::Result<windows::Foundation::IReference<f64>>| {
        r.ok()
            .and_then(|v| v.Value().ok())
            .filter(|v| v.is_finite())
    };
    let timestamp = c
        .Timestamp()
        .map_or_else(|_| unix_millis(), |t| t.unix_millis() as f64);
    Ok(Position {
        latitude: p.Latitude,
        longitude: p.Longitude,
        accuracy: c.Accuracy().unwrap_or(0.0),
        altitude: opt(c.Altitude()),
        altitude_accuracy: opt(c.AltitudeAccuracy()),
        heading: opt(c.Heading()),
        speed: opt(c.Speed()),
        timestamp,
    })
}

#[cfg(not(windows))]
fn system_position(_: bool, _: Option<Duration>) -> Result<Position, GeoError> {
    Err(GeoError::Unavailable(
        "Position update is unavailable".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://maps.test";

    fn prompt(id: u64, names: &[PermissionName]) -> PermissionPrompt {
        PermissionPrompt {
            id,
            origin: ORIGIN.into(),
            names: names.to_vec(),
            gesture: true,
        }
    }

    #[test]
    fn queue_shows_one_prompt_per_tab_and_records_answers() {
        let store = PermissionStore::in_memory();
        let mut q = PromptQueue::default();
        let (a, b) = (TabId(1), TabId(2));
        assert!(q.push(a, prompt(1, &[PermissionName::Geolocation]), store.clone()));
        assert!(q.push(
            b,
            prompt(2, &[PermissionName::Notifications]),
            store.clone()
        ));
        assert!(
            !q.push(a, prompt(3, &[PermissionName::Geolocation]), store.clone()),
            "a duplicate joins the shown prompt"
        );
        assert!(q.push(a, prompt(4, &[PermissionName::Camera]), store.clone()));
        assert_eq!(q.current(a).unwrap().prompt.id, 1);
        q.answer(a, Answer::AllowOnce);
        assert_eq!(
            store.state(ORIGIN, PermissionName::Geolocation),
            PermissionState::Granted
        );
        assert_eq!(
            q.current(a).unwrap().prompt.id,
            4,
            "the next one of the tab"
        );
        // Tab b's prompt was decided elsewhere (settings): swept away.
        store.set(
            ORIGIN,
            PermissionName::Notifications,
            lumen_common::permissions::Setting::Block,
        );
        assert!(q.sweep(|_| true));
        assert!(q.current(b).is_none());
        // Tab a closed: its prompt counts as ignored.
        assert!(q.sweep(|t| t != a));
        assert!(q.is_empty());
    }

    #[test]
    fn layouts_follow_chromes_two_prompt_shapes() {
        let measure = |s: &str| s.len() as f32 * 7.0;
        let geo = PromptLayout::new(
            100.0,
            48.0,
            1280.0,
            &[PermissionName::Geolocation],
            &measure,
        );
        assert!(geo.stacked);
        let labels: Vec<&str> = geo
            .buttons
            .iter()
            .map(|&(a, _)| button_label(a, true))
            .collect();
        assert_eq!(
            labels,
            [
                "Allow while visiting the site",
                "Allow this time",
                "Never allow"
            ]
        );
        assert_eq!(geo.rect.x, 100.0);
        assert_eq!(geo.rect.width, PROMPT_WIDTH);
        // 4 px grid: every edge is a multiple of 4.
        for r in [geo.rect, geo.title, geo.close]
            .into_iter()
            .chain(geo.lines.iter().copied())
            .chain(geo.buttons.iter().map(|b| b.1))
        {
            for v in [r.x, r.y, r.width, r.height] {
                assert_eq!(v % 4.0, 0.0, "{r:?}");
            }
        }
        let (_, once) = geo.buttons[1];
        assert_eq!(
            geo.hit(Point::new(once.x + 4.0, once.y + 4.0)),
            Some(PromptHit::Button(1))
        );
        assert_eq!(
            geo.hit(Point::new(geo.close.x + 2.0, geo.close.y + 2.0)),
            Some(PromptHit::Close)
        );
        assert_eq!(geo.hit(Point::new(0.0, 0.0)), None);

        let n = PromptLayout::new(
            1200.0,
            48.0,
            1280.0,
            &[PermissionName::Notifications],
            &measure,
        );
        assert!(!n.stacked);
        assert_eq!(n.rect.max_x(), 1272.0, "kept inside the window");
        let (allow, block) = (n.buttons[0], n.buttons[1]);
        assert_eq!((allow.0, block.0), (Answer::Allow, Answer::Block));
        assert!(allow.1.max_x() < block.1.x, "Allow left of Block");
        assert_eq!(block.1.max_x(), n.rect.max_x() - 16.0);
        assert_eq!(title(ORIGIN), "maps.test wants to");
        assert_eq!(
            title("http://127.0.0.1:8797"),
            "http://127.0.0.1:8797 wants to"
        );
        assert_eq!(
            marker(&prompt(
                9,
                &[PermissionName::Microphone, PermissionName::Camera]
            )),
            "lumen-permission: https://maps.test microphone,camera"
        );
    }

    #[test]
    fn pinned_positions_parse() {
        let p = pinned_position(Some("51.5, -0.12, 35")).unwrap().unwrap();
        assert_eq!((p.latitude, p.longitude, p.accuracy), (51.5, -0.12, 35.0));
        assert!(pinned_position(Some("system")).is_none());
        assert!(pinned_position(None).is_none());
        assert!(pinned_position(Some("x")).unwrap().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn toast_xml_escapes_and_attributes_the_origin() {
        let req = NotificationRequest {
            id: 1,
            origin: "https://chat.test".into(),
            title: "A <b> & \"c\"".into(),
            body: "line".into(),
            silent: true,
            actions: vec![("a&b".into(), "Go".into())],
            ..NotificationRequest::default()
        };
        assert_eq!(
            toast::xml(&req, None),
            "<toast><visual><binding template=\"ToastGeneric\"><text>A &lt;b&gt; &amp; &quot;c&quot;</text>\
             <text>line</text><text placement=\"attribution\">chat.test</text></binding></visual>\
             <actions><action content=\"Go\" arguments=\"a&amp;b\"/></actions><audio silent=\"true\"/></toast>"
        );
    }
}
