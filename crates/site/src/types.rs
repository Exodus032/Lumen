//! The types of messages that `lumen-common` defines, field by field.
//!
//! What cannot cross as it is (frames, windows, streams of bodies, handles to
//! something that runs) is not here: [`crate::message`] has a stand-in for
//! each.

use std::path::PathBuf;
use std::sync::Arc;

use lumen_common::address::{Address, AddressField};
use lumen_common::autofill::{
    AutofillCommand, AutofillEvent, AutofillQuery, DatalistOption, Fill, LoginRole,
    SubmittedCredential, SubmittedForm, Trigger,
};
use lumen_common::forms::{FileData, InputType, SelectedFile};
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::msg::*;
use lumen_common::net::*;
use lumen_common::net_error::{BadCertificate, NetCode};
use lumen_common::permissions::{
    NotificationAction, NotificationRequest, PermissionName, PermissionPrompt,
};
use lumen_common::security::Sandbox;
use lumen_common::style::{Color, ColorScheme};
use lumen_common::web_storage::SessionStorage;
use lumen_common::{Error, a11y};

use crate::wire::{Get, Malformed, Put, Result, Wire, get_bytes, put_bytes, put_list};
use crate::{choice, plain, record};

// --- geometry and colours ----------------------------------------------------

record!(Point { x, y });
record!(Size { width, height });
record!(Rect {
    x,
    y,
    width,
    height
});
record!(EdgeSizes {
    top,
    right,
    bottom,
    left
});
record!(Color { r, g, b, a });
plain!(ColorScheme { Light, Dark });

// --- security ----------------------------------------------------------------

impl Wire for Sandbox {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u16(self.bits());
    }
    fn get(from: &mut Get<'_>) -> Result<Sandbox> {
        from.from.u16().map(Sandbox::from_bits)
    }
}

// --- network -----------------------------------------------------------------

plain!(Method {
    Get,
    Head,
    Post,
    Put,
    Delete,
    Patch,
    Options
});
plain!(Destination {
    Document,
    Frame,
    Style,
    Image,
    Script,
    Font,
    Track,
    Other
});
plain!(CacheMode {
    Default,
    Reload,
    NoStore
});
plain!(Credentials {
    Include,
    SameOrigin,
    Omit
});
plain!(Mode {
    Navigate,
    SameOrigin,
    NoCors,
    Cors
});
plain!(Redirect {
    Follow,
    Manual,
    Error
});
plain!(Tainting {
    Basic,
    Cors,
    Opaque,
    OpaqueRedirect
});
plain!(ReferrerPolicy {
    NoReferrer,
    NoReferrerWhenDowngrade,
    SameOrigin,
    Origin,
    StrictOrigin,
    OriginWhenCrossOrigin,
    StrictOriginWhenCrossOrigin,
    UnsafeUrl,
});
plain!(NetCode {
    InternetDisconnected,
    NameNotResolved,
    ConnectionRefused,
    ConnectionReset,
    ConnectionClosed,
    AddressUnreachable,
    ProxyConnectionFailed,
    TunnelConnectionFailed,
    SslProtocolError,
    EmptyResponse,
    CertCommonNameInvalid,
    CertDateInvalid,
    CertAuthorityInvalid,
    CertRevoked,
    CertInvalid,
});
record!(BadCertificate {
    host,
    port,
    code,
    fingerprint,
    strict
});
choice!(Error {
    0 => InvalidUrl(a),
    1 => UnsupportedScheme(a),
    2 => External(a),
    3 => Network(a),
    4 => Connection(a),
    5 => Certificate(a),
    6 => Diverted,
    7 => Timeout,
    8 => Status(a),
    9 => TooLarge,
    10 => Decode(a),
    11 => Blocked(a),
    12 => Io(a),
    13 => Cancelled,
    14 => Syntax(a),
    15 => Other(a),
});
record!(ResponseHead {
    url,
    status,
    headers,
    tainting
});

/// The protocols a response can have come by.
const PROTOCOLS: [&str; 6] = ["", "http/1.0", "http/1.1", "h2", "h3", "unknown"];

impl Wire for FetchTiming {
    fn put(&self, to: &mut Put<'_>) {
        let known = PROTOCOLS.iter().position(|p| *p == self.protocol);
        to.out.u8(known.unwrap_or(0) as u8);
        self.request.put(to);
        self.response.put(to);
        to.out.u16(self.redirects).u16(self.status);
        self.content_type.put(to);
        self.server_timing.put(to);
        to.out.bool(self.allowed);
        self.encoded.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<FetchTiming> {
        let protocol = PROTOCOLS.get(usize::from(from.from.u8()?));
        Ok(FetchTiming {
            protocol: protocol.ok_or(Malformed)?,
            request: Wire::get(from)?,
            response: Wire::get(from)?,
            redirects: from.from.u16()?,
            status: from.from.u16()?,
            content_type: Wire::get(from)?,
            server_timing: Wire::get(from)?,
            allowed: from.from.bool()?,
            encoded: Wire::get(from)?,
        })
    }
}

impl Wire for WebSocketCommand {
    fn put(&self, to: &mut Put<'_>) {
        match self {
            WebSocketCommand::Text(text) => {
                to.out.u8(0).str(text);
            }
            WebSocketCommand::Binary(bytes) => {
                to.out.u8(1).bytes(bytes);
            }
            WebSocketCommand::Close { code, reason } => {
                to.out.u8(2).u16(*code).str(reason);
            }
        }
    }
    fn get(from: &mut Get<'_>) -> Result<WebSocketCommand> {
        Ok(match from.from.u8()? {
            0 => WebSocketCommand::Text(Wire::get(from)?),
            1 => WebSocketCommand::Binary(get_bytes(from)?),
            2 => WebSocketCommand::Close {
                code: from.from.u16()?,
                reason: Wire::get(from)?,
            },
            _ => return Err(Malformed),
        })
    }
}

impl Wire for WebSocketEvent {
    fn put(&self, to: &mut Put<'_>) {
        match self {
            WebSocketEvent::Open {
                protocol,
                extensions,
            } => {
                to.out.u8(0).str(protocol).str(extensions);
            }
            WebSocketEvent::Text(text) => {
                to.out.u8(1).str(text);
            }
            WebSocketEvent::Binary(bytes) => {
                to.out.u8(2).bytes(bytes);
            }
            WebSocketEvent::Error(why) => {
                to.out.u8(3).str(why);
            }
            WebSocketEvent::Close {
                code,
                reason,
                was_clean,
            } => {
                to.out.u8(4).u16(*code).str(reason).bool(*was_clean);
            }
        }
    }
    fn get(from: &mut Get<'_>) -> Result<WebSocketEvent> {
        Ok(match from.from.u8()? {
            0 => WebSocketEvent::Open {
                protocol: Wire::get(from)?,
                extensions: Wire::get(from)?,
            },
            1 => WebSocketEvent::Text(Wire::get(from)?),
            2 => WebSocketEvent::Binary(get_bytes(from)?),
            3 => WebSocketEvent::Error(Wire::get(from)?),
            4 => WebSocketEvent::Close {
                code: from.from.u16()?,
                reason: Wire::get(from)?,
                was_clean: from.from.bool()?,
            },
            _ => return Err(Malformed),
        })
    }
}

choice!(EventSourceEvent {
    0 => Open,
    1 => Message { event, data, last_event_id },
    2 => Error(a),
    3 => Fatal(a),
});

// --- input -------------------------------------------------------------------

plain!(MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward
});
record!(Modifiers {
    shift,
    ctrl,
    alt,
    meta
});
choice!(NamedKey {
    0 => Enter,
    1 => Tab,
    2 => Backspace,
    3 => Delete,
    4 => Escape,
    5 => ArrowLeft,
    6 => ArrowRight,
    7 => ArrowUp,
    8 => ArrowDown,
    9 => Home,
    10 => End,
    11 => PageUp,
    12 => PageDown,
    13 => Insert,
    14 => Shift,
    15 => Control,
    16 => Alt,
    17 => Meta,
    18 => CapsLock,
    19 => ContextMenu,
    20 => Process,
    21 => F(a),
});
choice!(Key { 0 => Character(a), 1 => Named(a) });
record!(KeyEvent {
    key,
    modifiers,
    repeat
});
choice!(InputEvent {
    0 => MouseMove { pos },
    1 => MouseDown { pos, button, modifiers },
    2 => LockedMove { dx, dy },
    3 => MouseUp { pos, button, modifiers },
    4 => MouseLeave,
    5 => Wheel { pos, dx, dy },
    6 => KeyDown(a),
    7 => KeyUp(a),
    8 => Text(a),
    9 => Composition { text, cursor },
    10 => CompositionEnd { committed },
});

// --- windows and history -----------------------------------------------------

record!(PopupShape {
    x,
    y,
    width,
    height
});
record!(WindowPlace {
    x,
    y,
    width,
    height,
    top,
    popup
});
plain!(LoadKind {
    Normal,
    Reload,
    ScriptReload,
    Traverse
});
plain!(Disposition {
    CurrentTab,
    CurrentTabReplace,
    NewBackgroundTab,
    NewForegroundTab
});
record!(NavEntry {
    key,
    id,
    state,
    url,
    document,
    origin
});

impl Wire for NavList {
    fn put(&self, to: &mut Put<'_>) {
        put_list(&self.entries, to);
        self.at.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<NavList> {
        let entries: Vec<NavEntry> = Wire::get(from)?;
        let at: usize = Wire::get(from)?;
        if entries.len() > MAX_SESSION_ENTRIES as usize || at > entries.len() {
            return Err(Malformed);
        }
        let entries = Arc::new(entries);
        Ok(NavList { entries, at })
    }
}

record!(SessionEntry {
    document,
    state,
    scroll,
    manual_scroll,
    index,
    length,
    nav,
    discarded,
});

impl Wire for SessionStorage {
    fn put(&self, to: &mut Put<'_>) {
        let mut bytes = Vec::new();
        self.encode(&mut bytes);
        put_bytes(&bytes, to);
    }
    fn get(from: &mut Get<'_>) -> Result<SessionStorage> {
        let mut bytes = from.from.bytes()?;
        let storage = SessionStorage::decode(&mut bytes).ok_or(Malformed)?;
        bytes.is_empty().then_some(storage).ok_or(Malformed)
    }
}

impl Wire for PostData {
    fn put(&self, to: &mut Put<'_>) {
        self.content_type.put(to);
        put_bytes(&self.body, to);
    }
    fn get(from: &mut Get<'_>) -> Result<PostData> {
        Ok(PostData {
            content_type: Wire::get(from)?,
            body: get_bytes(from)?,
        })
    }
}

impl Wire for SiteIcon {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u32(self.width).u32(self.height).bytes(&self.pixels);
    }
    fn get(from: &mut Get<'_>) -> Result<SiteIcon> {
        let (width, height) = (from.from.u32()?, from.from.u32()?);
        let pixels = get_bytes(from)?;
        if width > 32 || height > 32 {
            return Err(Malformed);
        }
        SiteIcon::new(width, height, pixels).ok_or(Malformed)
    }
}
choice!(SiteIconEvent { 0 => Wanted(a), 1 => Found(a) });

// --- dialogs, menus and controls ---------------------------------------------

choice!(DialogKind { 0 => Alert, 1 => Confirm, 2 => Prompt, 3 => Leave { reload } });
record!(DialogRequest {
    kind,
    message,
    default_text
});
record!(DialogReply { accepted, text });
plain!(ConsoleLevel {
    Debug,
    Log,
    Info,
    Warn,
    Error
});
record!(ConsoleMessage {
    level,
    text,
    source
});
record!(TextInputState {
    caret,
    color,
    clip,
    show_caret,
    password
});
record!(SelectPopupItem {
    label,
    group,
    indented,
    enabled
});
record!(SelectPopup {
    anchor,
    items,
    selected,
    font_size
});
plain!(InputType {
    Hidden,
    Text,
    Search,
    Tel,
    Url,
    Email,
    Password,
    Date,
    Month,
    Week,
    Time,
    DateTimeLocal,
    Number,
    Range,
    Color,
    Checkbox,
    Radio,
    File,
    Submit,
    Image,
    Reset,
    Button,
});
record!(PickerRequest {
    input,
    anchor,
    value,
    min,
    max,
    step,
    step_base,
    color_scheme,
    focus
});
record!(ValidationMessage { anchor, text });
record!(PrintSettings {
    paper,
    margins,
    backgrounds,
    scale
});
record!(DragData {
    items,
    effect_allowed
});
plain!(FileDragPhase { Over, Drop, Leave });
record!(FileChooserRequest {
    id,
    multiple,
    directory,
    accept
});
record!(TabMemory {
    dom,
    style,
    layout,
    display,
    images,
    script,
    nodes
});

/// A file the user chose. Its `path` is a name the browser process gave it
/// for this engine, never the real one ([`crate::message`]).
impl Wire for SelectedFile {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(&self.path.to_string_lossy());
        to.out.bool(self.data.is_some());
        if let Some(data) = &self.data {
            put_bytes(&data.0, to);
        }
        to.out.str(&self.name).str(&self.mime).u64(self.size);
        self.last_modified.put(to);
        to.out.str(&self.relative_path);
    }
    fn get(from: &mut Get<'_>) -> Result<SelectedFile> {
        let path = PathBuf::from(from.from.str()?);
        let data = match from.from.bool()? {
            true => Some(FileData(Arc::from(from.from.bytes()?))),
            false => None,
        };
        Ok(SelectedFile {
            path,
            data,
            name: Wire::get(from)?,
            mime: Wire::get(from)?,
            size: from.from.u64()?,
            last_modified: Wire::get(from)?,
            relative_path: Wire::get(from)?,
        })
    }
}

// --- autofill ----------------------------------------------------------------

plain!(AddressField {
    FullName,
    GivenName,
    FamilyName,
    Organization,
    Street,
    Line1,
    Line2,
    City,
    Region,
    PostalCode,
    Country,
    Email,
    Tel,
});

impl Wire for Address {
    fn put(&self, to: &mut Put<'_>) {
        let fields: Vec<(AddressField, String)> = self
            .iter()
            .map(|(field, value)| (field, value.to_owned()))
            .collect();
        fields.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Address> {
        let fields: Vec<(AddressField, String)> = Wire::get(from)?;
        let mut address = Address::default();
        for (field, value) in fields {
            address.add(field, value);
        }
        Ok(address)
    }
}

record!(DatalistOption { value, label });
plain!(LoginRole {
    Username,
    Password,
    NewPassword
});
plain!(Trigger {
    Click,
    Typing,
    Key,
    Refresh
});
record!(AutofillQuery {
    token,
    anchor,
    origin,
    name,
    value,
    entries,
    datalist,
    login,
    address,
    trigger,
});
record!(SubmittedCredential {
    username,
    password,
    new_password
});
record!(SubmittedForm {
    origin,
    entries,
    credential,
    address
});
choice!(AutofillEvent {
    0 => Query(a),
    1 => Hide,
    2 => Submitted(a),
    3 => ScriptLogin { origin, credential },
    4 => LoginForm { origin },
});
choice!(Fill {
    0 => Datalist,
    1 => Entry,
    2 => Credential { password },
    3 => Address(a),
    4 => NewPassword,
});
choice!(AutofillCommand {
    0 => Accept { origin, token, value, fill },
    1 => Preview { origin, token, fill },
    2 => FillLogin { origin, username, password },
});

// --- permissions -------------------------------------------------------------

plain!(PermissionName {
    Geolocation,
    Notifications,
    Camera,
    Microphone,
    ClipboardRead,
    PersistentStorage,
});
record!(PermissionPrompt {
    id,
    origin,
    names,
    gesture
});
record!(NotificationRequest {
    id,
    origin,
    title,
    body,
    icon,
    tag,
    silent,
    require_interaction,
    actions,
});
choice!(NotificationAction { 0 => Show(a), 1 => Close(a) });

// --- accessibility -----------------------------------------------------------

choice!(a11y::Action {
    0 => Focus,
    1 => Click,
    2 => SetValue(a),
    3 => ScrollIntoView,
    4 => Select(a, b),
});
