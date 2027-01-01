//! What the browser and a site's process say to each other.

use std::sync::Arc;

use lumen_common::display::{DisplayList, Hole};
use lumen_common::msg::*;
use lumen_common::net::{Initiator, Request};
use lumen_common::prefs::Prefs;
use lumen_common::script::{DragOperation, PortNews, PostedMessage};
use lumen_common::security::Sandbox;
use lumen_common::sight::FrameSight;
use lumen_common::style::Cursor;
use lumen_common::{Url, a11y, display_capture, inspect};
use lumen_page::abroad::{FrameStart, Journey, Window, Word};

use lumen_common::permissions::SiteEvent;
use lumen_common::web_storage::Step;

use lumen_common::style::Color;
use lumen_common::{Rect, Size};

use crate::fetch::{Ask, Bytes, Tell};
use crate::film::{Reel, Shot};
use crate::guard::Site;
use crate::keep::Kept;
use crate::live::{Hold, Live};
use crate::paint::{News, Paint};
use crate::wire::{Get, Malformed, Put, Result, Wire};
use crate::workers::{Served, Wish};
use crate::{choice, plain, record};

/// The browser → a site's process.
#[derive(Debug)]
pub enum ToSite {
    /// The first message.
    Start(Settings),
    /// The user's settings have changed.
    Prefs(Prefs),
    /// A new engine for this tab.
    Open {
        tab: u64,
    },
    Command {
        tab: u64,
        command: EngineCommand,
    },
    /// The window does not show this tab's page any more.
    Forget {
        tab: u64,
    },
    Net(Tell),
    Paint(Paint),
    /// A new engine for a frame of a page elsewhere.
    Frame {
        tab: u64,
        start: Box<FrameStart>,
    },
    /// … and one for the window `id` of a group, whose last page was in
    /// another process ([`lumen_page::abroad::open_window`]).
    Window {
        tab: u64,
        id: u32,
        windows: Vec<Window>,
        initial: bool,
    },
    /// The window that fell asleep as `token` gets an engine again.
    Wake {
        tab: u64,
        token: u64,
    },
    /// … or never will.
    Forsake(u64),
    /// Write these pages of the printed document `page` as a PDF file.
    Pdf {
        order: u64,
        page: u64,
        job: Box<Printed>,
    },
    /// From another process.
    Word(Word),
    /// The user decided something about a site, or used a notification.
    Site(SiteEvent),
    /// The user clears what these origins stored (`None`: all).
    Clear(Option<Vec<String>>),
    /// Write everything that is still to be stored, and say so.
    Finish,
    Live(Live),
    /// Of the video in the window of this tab.
    Reel {
        tab: u64,
        reel: Reel,
    },
    /// Has a service worker an answer to this request for a document?
    Serve {
        id: u64,
        request: Box<Request>,
    },
    /// The window a worker wished for: the engine of its tab, if it is here.
    WindowOpened {
        request: u32,
        tab: Option<u64>,
        url: Url,
    },
}
choice!(ToSite {
    0 => Start(a),
    1 => Prefs(a),
    2 => Open { tab },
    3 => Command { tab, command },
    4 => Forget { tab },
    5 => Net(a),
    6 => Paint(a),
    7 => Frame { tab, start },
    8 => Word(a),
    9 => Site(a),
    10 => Clear(a),
    11 => Finish,
    12 => Window { tab, id, windows, initial },
    13 => Wake { tab, token },
    14 => Forsake(a),
    15 => Pdf { order, page, job },
    16 => Serve { id, request },
    17 => WindowOpened { request, tab, url },
    18 => Live(a),
    19 => Reel { tab, reel },
});

/// A site's process → the browser.
#[derive(Debug)]
pub enum FromSite {
    Event {
        tab: u64,
        event: EngineEvent,
    },
    Net(Ask),
    Paint(News),
    /// A page opened a window, whose engine runs here already.
    Opened(Box<Opened>),
    /// For another process.
    Word(Word),
    /// The area `key` of the tab's `sessionStorage` has changed.
    Session {
        tab: u64,
        key: String,
        steps: Vec<Step>,
    },
    /// [`EngineEvent::Asleep`]: the window waits there under this number.
    Asleep {
        tab: u64,
        token: u64,
    },
    /// [`EngineEvent::PrintJob`]: the document to be printed is the page
    /// `page` there, until the browser forgets it.
    Print {
        tab: u64,
        page: u64,
        job: Box<Printed>,
    },
    /// The answer to [`ToSite::Pdf`]; empty: it did not work.
    Pdf {
        order: u64,
        file: Bytes,
        /// Where the frames of other processes belong.
        holes: Vec<Hole>,
    },
    /// See [`ToSite::Finish`].
    Finished,
    /// To [`ToSite::Serve`].
    Served {
        id: u64,
        served: Served,
    },
    Wish(Wish),
    Hold(Hold),
    /// [`EngineEvent::PictureInPicture`] with a video of this size.
    Pictured {
        tab: u64,
        size: (u32, u32),
    },
    Shot(Shot),
}
choice!(FromSite {
    0 => Event { tab, event },
    1 => Net(a),
    2 => Paint(a),
    3 => Opened(a),
    4 => Word(a),
    5 => Session { tab, key, steps },
    6 => Finished,
    7 => Asleep { tab, token },
    8 => Print { tab, page, job },
    9 => Pdf { order, file, holes },
    10 => Served { id, served },
    11 => Wish(a),
    12 => Hold(a),
    13 => Pictured { tab, size },
    14 => Shot(a),
});
choice!(Served { 0 => Passes, 1 => Answer(a, b), 2 => Fails(a) });
choice!(Wish { 0 => Notification(a), 1 => Open(a, b), 2 => Focus(a) });
choice!(Step { 0 => Set(a, b), 1 => Remove(a), 2 => Clear });

record!(Window {
    id,
    tab,
    parent,
    opener,
    opened,
    closed,
    name,
    origin,
    policy,
    used,
    corner,
    history
});
record!(FrameStart {
    frame,
    name,
    top,
    referrer,
    ancestors,
    scripting,
    viewport,
    scale,
    visible,
    color_scheme,
    container,
    creator,
    journey,
    windows
});
record!(Journey {
    initiator,
    fragment,
    from
});
record!(FrameSight {
    scale,
    offset,
    clip,
    tab,
    same_origin,
    clear
});
choice!(Word {
    0 => Start(a, b),
    1 => Command { to, command },
    2 => Window { to, event },
    3 => InView { to, shown, throttled },
    4 => Renewed { to, container },
    5 => Event { frame, event },
    6 => Committed { frame, url, origin },
    7 => Home { frame, url, journey },
    8 => Put(a),
    9 => Gone(a),
    10 => Placed { to, sight },
    11 => Wants { frame, wanted },
    12 => Away(a),
    13 => Ask { to, id },
    14 => Answer { frame, id, objects },
    15 => Port { link, news },
});
/// A PDF file, and where frames of other processes are missing in it.
pub type Paged = (Vec<u8>, Vec<Hole>);

choice!(PortNews { 0 => Message(a), 1 => Closed });
record!(Hole {
    frame,
    at,
    width,
    height,
    scale
});

/// [`EngineEvent::OpenPopup`] with a number for its engine, one of this
/// process's.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    pub by: u64,
    pub tab: u64,
    pub shape: Option<PopupShape>,
    pub url: Option<Url>,
    pub post: Option<Arc<PostData>>,
    pub initiator: Initiator,
    pub sandbox: Sandbox,
}
record!(Opened {
    by,
    tab,
    shape,
    url,
    post,
    initiator,
    sandbox
});

/// A [`PrintJob`] without the document itself, and without its links, which
/// only the PDF file has.
#[derive(Clone, Debug, PartialEq)]
pub struct Printed {
    pub size: Size,
    pub background: Color,
    pub paper: Size,
    pub area: Rect,
    pub scale: f32,
    pub pages: Vec<(f32, f32)>,
    pub heads: Vec<Option<(f32, f32)>>,
    pub notes: Vec<[String; 4]>,
    pub title: String,
}
record!(Printed {
    size,
    background,
    paper,
    area,
    scale,
    pages,
    heads,
    notes,
    title
});

impl Printed {
    pub fn of(job: &PrintJob) -> Printed {
        Printed {
            size: job.list.size,
            background: job.list.background,
            paper: job.paper,
            area: job.area,
            scale: job.scale,
            pages: job.pages.clone(),
            heads: job.heads.clone(),
            notes: job.notes.clone(),
            title: job.title.clone(),
        }
    }

    /// The job it is of, whose document is `list`.
    pub fn job(self, list: Arc<DisplayList>) -> PrintJob {
        PrintJob {
            list,
            paper: self.paper,
            area: self.area,
            scale: self.scale,
            pages: self.pages,
            heads: self.heads,
            marks: Vec::new(),
            notes: self.notes,
            title: self.title,
            links: Vec::new(),
        }
    }

    /// Paper as large as there is, and an area on it. (Its pixels are made in
    /// the browser process.)
    pub fn is_sound(&self) -> bool {
        let paper = self.paper;
        let sheet = Rect::new(0.0, 0.0, paper.width, paper.height);
        let good = |v: f32| v.is_finite() && v >= 1.0;
        good(paper.width)
            && good(paper.height)
            && paper.width * paper.height <= 20.0e6
            && self.area.intersection(&sheet) == Some(self.area)
            && self.scale.is_finite()
            && self.scale > 0.0
            && self.pages.len() <= 100_000
            && (self.pages.iter().chain(self.heads.iter().flatten()))
                .all(|(top, bottom)| top.is_finite() && bottom.is_finite() && top <= bottom)
    }
}

/// What every engine of a process needs to know.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub prefs: Prefs,
    pub scripts: bool,
    /// Its pages may be heard.
    pub audible: bool,
    pub incognito: bool,
    /// Its windows and frames are numbered from here on.
    pub first: u32,
    pub site: Site,
    /// What the browser keeps for it.
    pub kept: Kept,
}
record!(Settings {
    prefs,
    scripts,
    audible,
    incognito,
    first,
    site,
    kept
});
choice!(Site { 0 => Web(a), 1 => Files, 2 => Nobody });
record!(Prefs {
    javascript,
    block_third_party_cookies,
    do_not_track,
    global_privacy_control,
    throttle_background,
    download_pdfs,
    ask_when_slow,
    dark,
    hardware_video,
    block_ads,
    answer_cookie_windows,
    dark_pages,
});

/// Something that lives in one process. It has a message of its own, or no
/// way across: whoever sends the event around it takes care of that first
/// ([`crosses`]), and nobody can make one up.
macro_rules! stays {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, _: &mut Put<'_>) {
                debug_assert!(false, "{} stays in its process", stringify!($t));
            }
            fn get(_: &mut Get<'_>) -> Result<$t> {
                Err(Malformed)
            }
        }
    )*};
}
stays!(
    Frame,
    SleepingWindow,
    OpenedWindow,
    PictureInPicture,
    PrintJob,
    display_capture::Request,
    DisplayList,
    BodyStream
);

/// Whether an event goes to the browser as it is.
pub fn crosses(event: &EngineEvent) -> bool {
    match event {
        EngineEvent::FrameReady(_)
        | EngineEvent::Asleep(_)
        | EngineEvent::OpenPopup { .. }
        | EngineEvent::DisplayCapture(_)
        | EngineEvent::PictureInPicture(Some(_))
        | EngineEvent::PrintJob(_) => false,
        EngineEvent::Download(file) => file.stream.is_none(),
        _ => true,
    }
}

choice!(PictureInPictureNews {
    0 => Shown { width, height },
    1 => Refused,
    2 => Closed { pause },
    3 => TogglePlay,
});
plain!(DragOperation {
    None,
    Copy,
    Link,
    Move
});
plain!(Cursor {
    Auto,
    Default,
    Pointer,
    Text,
    Wait,
    Progress,
    Move,
    NotAllowed,
    Crosshair,
    Help,
    None,
    ContextMenu,
    Alias,
    Copy,
    NoDrop,
    Cell,
    VerticalText,
    AllScroll,
    ZoomIn,
    ZoomOut,
    Grab,
    Grabbing,
    ColResize,
    RowResize,
    NResize,
    EResize,
    SResize,
    WResize,
    NeResize,
    NwResize,
    SeResize,
    SwResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
});

/// (What it carries beside ports stays with documents of the same process.)
impl Wire for PostedMessage {
    fn put(&self, to: &mut Put<'_>) {
        to.out.str(self.json());
        self.links.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<PostedMessage> {
        Ok(PostedMessage::linked(Wire::get(from)?, Wire::get(from)?))
    }
}

record!(DownloadRequest {
    url,
    filename,
    mime,
    body,
    stream,
    client,
    gesture
});
record!(ContextMenuRequest {
    link,
    image,
    selection,
    editable,
    misspelled,
    initiator,
    sandbox
});

choice!(inspect::InspectCommand {
    0 => Attach,
    1 => Detach,
    2 => Message { to, json },
});
record!(inspect::InspectEvent { from, json });
plain!(inspect::ToolsPlace { Right, Bottom });
plain!(inspect::ToolsCommand {
    Pick,
    Console,
    Elements,
    Reset
});
choice!(inspect::ToolsMessage {
    0 => Grant,
    1 => Message { from, json },
    2 => Place(a),
    3 => Command(a),
});
choice!(inspect::ToolsRequest {
    0 => Ready,
    1 => Send { to, json },
    2 => Place(a),
    3 => Close,
    4 => Copy(a),
});

plain!(CookieWindowCommand { Look, Stop });
plain!(CookieWindowEvent { Rejected });
choice!(EngineCommand {
    0 => GiveUp,
    1 => Respell(a),
    2 => FetchIcon,
    3 => PointerLock(a),
    4 => SetSessionEntry(a),
    5 => ReplaceEntry,
    6 => FramePushed { frame, from, to },
    7 => Revisit(a),
    8 => SetWindowPlace(a),
    9 => WindowLeft,
    10 => Navigate { url, kind, post, initiator },
    11 => SetSessionStorage(a),
    12 => AskClose,
    13 => Stop,
    14 => Resize { viewport, scale },
    15 => Input(a),
    16 => SetVisible(a),
    17 => Glance,
    18 => Mute(a),
    19 => ScrollPosition(a),
    20 => SetFocus(a),
    21 => SetWindowName(a),
    22 => SetColorScheme(a),
    23 => DialogReply(a),
    24 => Paste(a),
    25 => FilesChosen(a, b),
    26 => FileDrag { phase, pos, files },
    27 => FrameDrag { phase, pos, data, files },
    28 => Find { query, forward, next },
    29 => StopFind,
    30 => PickerReply { value, close },
    31 => FocusEdge { forward },
    32 => SelectPopupReply { index, click },
    33 => Autofill(a),
    34 => Wake,
    35 => ReportMemory,
    36 => Accessibility(a),
    37 => AccessibilityAction { target, action },
    38 => Eval { source },
    39 => ContextMessage { message, origin, from, target },
    40 => SetSandbox(a),
    41 => CloseWindow,
    42 => Print(a),
    43 => PrintDone,
    44 => Shutdown,
    45 => Discard,
    46 => Fullscreen(a),
    47 => PictureInPicture(a),
    48 => Ping,
    49 => Inspect(a),
    50 => Tools(a),
    51 => CookieWindow(a),
});

choice!(EngineEvent {
    0 => LoadStarted { url },
    1 => NavigationCommitted { url },
    2 => TitleChanged(a),
    3 => AllowCertificate { host, fingerprint },
    4 => BackToSafety,
    5 => Unresponsive(a),
    6 => SiteIcon(a),
    7 => FrameReady(a),
    8 => LoadFinished,
    9 => LoadFailed { url, error },
    10 => Stayed,
    11 => CloseAnswer(a),
    12 => Guarded(a),
    13 => CopiedSession(a),
    14 => NextWindow { name, shape },
    15 => PlaceWindow(a),
    16 => Asleep(a),
    17 => LinkHovered(a),
    18 => CursorChanged(a),
    19 => OpenUrl { url, disposition, post, initiator },
    20 => External { url, initiator },
    21 => OpenSandboxed { url, disposition, post, initiator, sandbox },
    22 => DocumentOrigin(a),
    23 => OpenPopup { window, shape, url, post, initiator, sandbox },
    24 => CloseWindow,
    25 => FocusWindow,
    26 => WindowsCut,
    27 => ScrollTo(a),
    28 => HistoryUpdate { url, replace, state },
    29 => ScrollRestoration(a),
    30 => NavigationEntry { index, key, id, state },
    31 => NavigationState { url, state },
    32 => HistoryTraverse(a),
    33 => KeyUnhandled(a),
    34 => DragOperation(a),
    35 => Console(a),
    36 => Dialog(a),
    37 => TextInput(a),
    38 => SelectPopup(a),
    39 => Picker(a),
    40 => Autofill(a),
    41 => ValidationMessage(a),
    42 => SetClipboard(a),
    43 => RequestPaste,
    44 => FileChooser(a),
    45 => PermissionPrompt(a),
    46 => DisplayCapture(a),
    47 => Notification(a),
    48 => AudioPlaying(a),
    49 => PointerLock(a),
    50 => Download(a),
    51 => FindReply { matches, active },
    52 => ContextMenu(a),
    53 => Accessibility(a),
    54 => PrintRequest,
    55 => PrintJob(a),
    56 => Memory(a),
    57 => PdfViewer,
    58 => EvalResult(a),
    59 => Exited,
    60 => Entered,
    61 => Fullscreen(a),
    62 => PictureInPicture(a),
    63 => Pong,
    64 => PageLost,
    65 => FrameFocused,
    66 => WheelPassed { dx, dy },
    67 => Inspect(a),
    68 => Tools(a),
    69 => OutOfMemory,
    70 => CookieWindow(a),
    72 => InsecureContent,
});

// --- accessibility -----------------------------------------------------------

plain!(a11y::Landmark {
    Banner,
    Complementary,
    ContentInfo,
    Form,
    Main,
    Navigation,
    Region,
    Search,
});
choice!(a11y::Role {
    0 => Group,
    1 => Window,
    2 => Document,
    3 => Text,
    4 => Heading,
    5 => Paragraph,
    6 => Link,
    7 => Button,
    8 => CheckBox,
    9 => Switch,
    10 => RadioButton,
    11 => Edit,
    12 => ComboBox,
    13 => ListBox,
    14 => Option,
    15 => List,
    16 => ListItem,
    17 => Image,
    18 => Table,
    19 => Row,
    20 => Cell,
    21 => ColumnHeader,
    22 => RowHeader,
    23 => TabList,
    24 => Tab,
    25 => TabPanel,
    26 => Menu,
    27 => MenuBar,
    28 => MenuItem,
    29 => Tree,
    30 => TreeItem,
    31 => Slider,
    32 => Spinner,
    33 => ProgressBar,
    34 => ScrollBar,
    35 => Separator,
    36 => ToolBar,
    37 => ToolTip,
    38 => Dialog,
    39 => Alert,
    40 => Status,
    41 => Landmark(a),
});
record!(a11y::Meter { min, max, now });
record!(a11y::Run { text, rect });
record!(a11y::Node {
    id,
    role,
    name,
    value,
    description,
    shortcut,
    states,
    level,
    place,
    meter,
    rect,
    text,
    children,
    parent,
});

impl Wire for a11y::States {
    fn put(&self, to: &mut Put<'_>) {
        to.out.u32(self.bits());
    }
    fn get(from: &mut Get<'_>) -> Result<a11y::States> {
        from.from.u32().map(a11y::States::from_bits)
    }
}

impl Wire for a11y::Tree {
    fn put(&self, to: &mut Put<'_>) {
        self.nodes.put(to);
        self.focus.put(to);
        self.text.put(to);
        self.runs.put(to);
        self.selection.put(to);
    }
    fn get(from: &mut Get<'_>) -> Result<a11y::Tree> {
        let nodes = Wire::get(from)?;
        let focus = Wire::get(from)?;
        let text = Wire::get(from)?;
        let runs = Wire::get(from)?;
        a11y::Tree::from_parts(nodes, focus, text, runs, Wire::get(from)?).ok_or(Malformed)
    }
}
