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
use lumen_common::blocking::{Everywhere, Hidden};
use lumen_common::csp::{Csp, CspText, Digest, Directive, FetchCheck, PolicyText, ViolationText};
use lumen_common::dom::NodeId;
use lumen_common::forms::{FileData, InputType, SelectedFile};
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::msg::*;
use lumen_common::net::*;
use lumen_common::net_error::{BadCertificate, NetCode};
use lumen_common::permissions::{
    NotificationAction, NotificationRequest, PermissionName, PermissionPrompt,
};
use lumen_common::security::{Allowlist, DocSecurity, FrameContainer, PermissionsPolicy, Sandbox};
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

impl Wire for Method {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(lumen_common::fetch::method_name(*self));
    }
    fn get(from: &mut Get<'_>) -> Result<Method> {
        // (Scripts can make up more than there is room for: no server gets
        // one with such a name.)
        Ok(Method::named(from.from.str()?).unwrap_or(Method::Other("?")))
    }
}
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
    NoStore,
    Stored,
    OnlyStored,
    Validate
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
record!(Hidden {
    css,
    steps,
    script,
    dropped,
    everywhere,
    lifted
});

impl Wire for Everywhere {
    fn put(&self, to: &mut Put<'_>) {
        self.number.put(to);
        self.css.put(to);
        put_bytes(&self.names, to);
    }
    fn get(from: &mut Get<'_>) -> Result<Everywhere> {
        Ok(Everywhere {
            number: Wire::get(from)?,
            css: Wire::get(from)?,
            names: get_bytes(from)?.into(),
        })
    }
}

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
    height,
    on_top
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
    Traverse,
    HardReload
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
    Ads,
    CookieWindows,
    DarkPages,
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

// --- who asks, and with what policies ----------------------------------------

record!(PolicyText {
    text,
    url,
    report_only,
    meta,
    since
});
record!(CspText {
    policies,
    from_header,
    status
});
record!(ViolationText {
    policy,
    directive,
    blocked,
    sample,
    source,
    element,
    message
});

/// The policies travel as text; the violations come back apart
/// ([`ViolationText`]).
impl Wire for Csp {
    fn put(&self, to: &mut Put<'_>) {
        self.to_text().put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Csp> {
        Csp::from_text(&Wire::get(from)?).ok_or(Malformed)
    }
}

record!(Source {
    origin,
    csp,
    form,
    referrer,
    sandbox,
    gesture,
    secure
});
choice!(Initiator { 0 => Browser, 1 => LocalFile, 2 => Origin(a) });
record!(Client {
    url,
    initiator,
    top_level,
    cross_site_ancestor,
    csp,
    parser,
    referrer_policy,
});
record!(Allowlist { any, origins });
impl Wire for PermissionsPolicy {
    fn put(&self, to: &mut Put<'_>) {
        self.parts().put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<PermissionsPolicy> {
        let (enabled, declared, top) = Wire::get(from)?;
        PermissionsPolicy::from_parts(enabled, declared, top).ok_or(Malformed)
    }
}
record!(DocSecurity {
    origin,
    sandbox,
    policy,
    isolated,
    ancestors,
    secure
});
record!(FrameContainer {
    parent,
    sandbox,
    allow,
    csp,
    directive,
    src
});
record!(FramePoint {
    url,
    entry,
    initiator,
    srcdoc
});

plain!(Directive {
    BaseUri,
    ChildSrc,
    ConnectSrc,
    DefaultSrc,
    FontSrc,
    FormAction,
    FrameAncestors,
    FrameSrc,
    ImgSrc,
    ManifestSrc,
    MediaSrc,
    ObjectSrc,
    ScriptSrc,
    ScriptSrcAttr,
    ScriptSrcElem,
    StyleSrc,
    StyleSrcAttr,
    StyleSrcElem,
    WorkerSrc,
});

impl Wire for Digest {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(&format!("sha{}-{}", self.bits(), self.base64()));
    }
    fn get(from: &mut Get<'_>) -> Result<Digest> {
        Digest::parse(from.from.str()?).ok_or(Malformed)
    }
}

impl Wire for FetchCheck {
    fn put(&self, to: &mut Put<'_>) {
        self.csp.put(to);
        self.directive.put(to);
        self.nonce.put(to);
        self.integrity.put(to);
        self.parser_inserted.put(to);
        self.node.map(|n| n.index() as u32).put(to);
        self.parser_position().put(to);
        self.source.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<FetchCheck> {
        let mut check = FetchCheck::new(Wire::get(from)?, Wire::get(from)?);
        check.nonce = Wire::get(from)?;
        check.integrity = Wire::get(from)?;
        check.parser_inserted = Wire::get(from)?;
        let node: Option<u32> = Wire::get(from)?;
        check.node = node.map(|n| NodeId::from_index(n as usize));
        let parser = Wire::get(from)?;
        check.source = Wire::get(from)?;
        Ok(check.at_position(parser))
    }
}

/// A request as an engine makes it. Its `integrity`, `divert` and `watch`
/// stay there: the engine asks and tells those itself.
impl Wire for Request {
    fn put(&self, to: &mut Put<'_>) {
        // (Without `..`: a new field has to be thought about.)
        let Request {
            url,
            method,
            headers,
            body,
            destination,
            referrer,
            referrer_policy,
            cache,
            mode,
            credentials,
            initiator,
            unsafe_request,
            redirect,
            top_level,
            cross_site_ancestor,
            sandboxed,
            checks,
            integrity: _,
            keepalive,
            unbounded,
            passive,
            divert: _,
            watch: _,
        } = self;
        url.put(to);
        method.put(to);
        headers.put(to);
        to.out.bool(body.is_some());
        if let Some(body) = body {
            put_bytes(body, to);
        }
        destination.put(to);
        referrer.put(to);
        referrer_policy.put(to);
        cache.put(to);
        mode.put(to);
        credentials.put(to);
        initiator.put(to);
        unsafe_request.put(to);
        redirect.put(to);
        top_level.put(to);
        cross_site_ancestor.put(to);
        sandboxed.put(to);
        checks.put(to);
        keepalive.put(to);
        unbounded.put(to);
        passive.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<Request> {
        let mut request = Request::get(Wire::get(from)?, Destination::Other);
        request.method = Wire::get(from)?;
        request.headers = Wire::get(from)?;
        request.body = match from.from.bool()? {
            true => Some(get_bytes(from)?),
            false => None,
        };
        request.destination = Wire::get(from)?;
        request.referrer = Wire::get(from)?;
        request.referrer_policy = Wire::get(from)?;
        request.cache = Wire::get(from)?;
        request.mode = Wire::get(from)?;
        request.credentials = Wire::get(from)?;
        request.initiator = Wire::get(from)?;
        request.unsafe_request = Wire::get(from)?;
        request.redirect = Wire::get(from)?;
        request.top_level = Wire::get(from)?;
        request.cross_site_ancestor = Wire::get(from)?;
        request.sandboxed = Wire::get(from)?;
        request.checks = Wire::get(from)?;
        request.keepalive = Wire::get(from)?;
        request.unbounded = Wire::get(from)?;
        request.passive = Wire::get(from)?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lumen_common::Url;

    use super::*;
    use crate::wire::{Origins, decode, encode};

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn requests_keep_who_asks_and_what_is_allowed() {
        let origins = (Origins::new(false), Origins::new(true));
        let page = url("https://a.test/page");
        let headers = [(
            "content-security-policy".to_owned(),
            "img-src https://img.test; sandbox allow-scripts".to_owned(),
        )];
        let csp = Arc::new(Csp::of_response(&headers, &page, 200).unwrap());
        let mut client = Client::top(page.clone());
        client.set_policies(Some(csp.clone()));
        let mut request =
            Request::from_client(url("https://img.test/a.png"), Destination::Image, &client);
        request.body = Some(vec![1, 2, 3]);
        request.headers.push(("x".into(), "y".into()));
        let there: Request = decode(&encode(&request, &origins.0), &origins.1).unwrap();
        assert_eq!(there.url, request.url);
        assert_eq!(there.body, request.body);
        assert_eq!(there.headers, request.headers);
        assert_eq!(there.top_level, request.top_level);
        assert_eq!(there.checks.len(), request.checks.len());
        assert!(!there.checks.is_empty());
        // The copy decides as the original does, and tells what it refused.
        let check = &there.checks[0];
        assert!(check.allows(&url("https://img.test/b.png"), None));
        assert!(!check.allows(&url("https://evil.test/b.png"), None));
        assert_eq!(check.csp.sandbox(), csp.sandbox());
        let found = check.csp.take_text();
        assert_eq!(found.len(), 1);
        let found: Vec<ViolationText> = decode(&encode(&found, &origins.1), &origins.0).unwrap();
        csp.violated(found);
        let (_, violations) = csp.take();
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].blocked, "https://evil.test/b.png");
    }

    #[test]
    fn input_and_history_arrive_as_they_are() {
        let origins = Origins::new(true);
        let events = vec![
            InputEvent::MouseDown {
                pos: Point::new(1.5, 2.0),
                button: MouseButton::Right,
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::default()
                },
            },
            InputEvent::KeyDown(KeyEvent {
                key: Key::Named(NamedKey::F(5)),
                modifiers: Modifiers::default(),
                repeat: true,
            }),
            InputEvent::Text('\u{1F600}'),
        ];
        let there: Vec<InputEvent> = decode(&encode(&events, &origins), &origins).unwrap();
        assert_eq!(there, events);
        let icon = SiteIcon::new(2, 1, vec![9; 8]).unwrap();
        let mut bytes = encode(&icon, &origins);
        assert_eq!(decode::<SiteIcon>(&bytes, &origins), Ok(icon));
        // A size that its pixels do not have.
        bytes[0] = 3;
        assert!(decode::<SiteIcon>(&bytes, &origins).is_err());
    }
}
