//! The developer tools (F12): a page of the browser's own (`about:devtools`,
//! the only one with script) docked beside the tab it looks at. It has an
//! engine like any tab; what it asks and hears travels between the two engines
//! through the shell ([`lumen_common::inspect`]). A tab without tools has none
//! of this. Window-free: `app_tools` draws it and hands it its input.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use lumen_common::inspect::{
    InspectCommand, ToolsCommand, ToolsMessage, ToolsPlace, ToolsRequest, event,
};
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, EngineCommand, EngineEvent, EventSink, SleepingWindow, TabId,
    TabSpawner,
};
use lumen_common::style::{Color, ColorScheme};
use lumen_common::{Size, Url, obj};

use crate::caret::PxRect;
use crate::history::GlobalHistory;
use crate::tabs::{OpenMode, TabManager};
use crate::theme::Theme;

pub const TOOLS_URL: &str = "about:devtools";

/// Least room for the tools and for the page beside them, CSS px.
const MIN_WIDTH: f32 = 360.0;
const MIN_HEIGHT: f32 = 160.0;
const MIN_PAGE: f32 = 240.0;

/// A file of the page. A debug build reads it from the folder `LUMEN_TOOLS_SRC`
/// if that is set: changes can be tried without a build.
fn part(name: &str, built_in: &'static str) -> Cow<'static, str> {
    let folder = cfg!(debug_assertions).then(|| std::env::var_os("LUMEN_TOOLS_SRC"));
    let path = folder
        .flatten()
        .map(|f| std::path::Path::new(&f).join(name));
    let read = path.and_then(|p| std::fs::read_to_string(p).ok());
    read.map_or(Cow::Borrowed(built_in), Cow::Owned)
}

/// The tools' page in the colours of `theme`.
pub(crate) fn html(theme: &Theme) -> String {
    let css = part("tools.css", include_str!("tools/tools.css"));
    let js = part("tools.js", include_str!("tools/tools.js"));
    let body = part("tools.html", include_str!("tools/tools.html"));
    let dark = theme.scheme == ColorScheme::Dark;
    let mut vars = String::new();
    let hex = |c: Color| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    let mut var = |name: &str, color: String| {
        let _ = write!(vars, "--{name}:{color};");
    };
    var("bar", hex(theme.toolbar));
    var("bar-line", hex(theme.toolbar_line));
    var("ground", hex(theme.omnibox_focused));
    var("raised", hex(theme.surface));
    var("text", hex(theme.surface_text));
    var("icon", hex(theme.icon));
    var("hover", hex(theme.button_hover));
    var("accent", hex(theme.accent));
    var("selection", hex(theme.selection));
    let scheme = if dark { "dark" } else { "light" };
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\" class=\"{scheme}\"><head><meta charset=\"utf-8\">\
         <title>Developer tools</title><meta name=\"color-scheme\" content=\"{scheme}\">\
         <style>:root{{{vars}}}\n{css}</style></head><body>{body}<script>{js}</script></body></html>"
    )
}

/// The page area `area` (device px) shared between the page and the tools at
/// `place`, which want `size` CSS px of it (0: as much as suits).
pub(crate) fn split(area: PxRect, place: ToolsPlace, size: f32, scale: f32) -> (PxRect, PxRect) {
    let share = |all: u32, least: f32, usual: f32| {
        let all = all as f32 / scale;
        let wanted = if size > 0.0 { size } else { all * usual };
        // (A small window is shared evenly.)
        let most = (all - MIN_PAGE).max(all / 2.0);
        (wanted.clamp(least.min(most), most) * scale).round() as u32
    };
    match place {
        ToolsPlace::Right => {
            let w = share(area.w, MIN_WIDTH, 0.44);
            let page = PxRect {
                w: area.w - w,
                ..area
            };
            let tools = PxRect {
                x: area.x + page.w,
                w,
                ..area
            };
            (page, tools)
        }
        ToolsPlace::Bottom => {
            let h = share(area.h, MIN_HEIGHT, 0.42);
            let page = PxRect {
                h: area.h - h,
                ..area
            };
            let tools = PxRect {
                y: area.y + page.h,
                h,
                ..area
            };
            (page, tools)
        }
    }
}

/// Engines whose page may be the tools.
struct ToolsSpawner(Arc<dyn TabSpawner>);

impl TabSpawner for ToolsSpawner {
    fn spawn(&self, tab: TabId, sink: Arc<dyn EventSink>) -> Sender<EngineCommand> {
        let engine = self.0.spawn(tab, sink);
        let _ = engine.send(EngineCommand::Tools(ToolsMessage::Grant));
        engine
    }

    fn wake(
        &self,
        _: &SleepingWindow,
        tab: TabId,
        sink: Arc<dyn EventSink>,
    ) -> Sender<EngineCommand> {
        self.spawn(tab, sink)
    }
}

/// What the tools want of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    Close,
    Place(ToolsPlace),
}

/// The tools of one tab.
pub struct Panel {
    /// The tab they look at.
    tab: TabId,
    /// Its engine they are attached to, and which one that is.
    engine: Option<(u64, Sender<EngineCommand>)>,
    /// Their own page, the only tab in there.
    page: TabManager,
    /// The page listens; before that things wait here.
    ready: bool,
    waiting: Vec<ToolsMessage>,
    /// They have looked at an engine of the tab already.
    looked: bool,
}

impl Panel {
    /// Open the tools for the active tab of `tabs` and look at it.
    pub fn open(tabs: &TabManager, place: ToolsPlace, viewport: Size, scale: f32) -> Option<Panel> {
        let tab = tabs.active()?.id();
        let mut page = tabs.beside(
            |spawner| Arc::new(ToolsSpawner(spawner)),
            Rc::new(RefCell::new(GlobalHistory::in_memory())),
            viewport,
            scale,
        );
        let url = Url::parse(TOOLS_URL).expect("static URL");
        page.open_tab(url, OpenMode::Foreground, None, Instant::now());
        let mut panel = Panel {
            tab,
            engine: None,
            page,
            ready: false,
            waiting: vec![ToolsMessage::Place(place)],
            looked: false,
        };
        panel.follow(tabs);
        Some(panel)
    }

    pub fn tab(&self) -> TabId {
        self.tab
    }

    pub fn page(&self) -> &TabManager {
        &self.page
    }

    pub fn page_mut(&mut self) -> &mut TabManager {
        &mut self.page
    }

    /// Look at the engine the tab has now; `false`: the tab is not in `tabs`.
    pub fn follow(&mut self, tabs: &TabManager) -> bool {
        if !tabs.has_tab(self.tab) {
            return false;
        }
        let now = tabs.engine_now(self.tab);
        if now.as_ref().map(|e| e.0) != self.engine.as_ref().map(|e| e.0) {
            self.engine = now;
            if self.engine.is_some() {
                if std::mem::replace(&mut self.looked, true) {
                    self.tell(ToolsMessage::Command(ToolsCommand::Reset));
                }
                self.send(InspectCommand::Attach);
            }
        }
        true
    }

    fn send(&self, command: InspectCommand) {
        if let Some((_, engine)) = &self.engine {
            let _ = engine.send(EngineCommand::Inspect(command));
        }
    }

    /// Hand a message to the page, once it listens.
    pub fn tell(&mut self, message: ToolsMessage) {
        if self.ready {
            self.page.send_active(EngineCommand::Tools(message));
        } else {
            self.waiting.push(message);
        }
    }

    /// The element last clicked in the page is wanted ("Inspect" in its menu).
    pub fn inspect_clicked(&mut self) {
        self.tell(ToolsMessage::Command(ToolsCommand::Elements));
        self.send(InspectCommand::Message {
            to: lumen_common::inspect::TAB,
            json: r#"{"method":"Overlay.inspectClicked"}"#.into(),
        });
    }

    /// Something happened in the tab: tell the page if it is about that.
    pub fn hear(&mut self, event: &EngineEvent) {
        match event {
            EngineEvent::Inspect(e) => self.tell(ToolsMessage::Message {
                from: e.from,
                json: e.json.clone(),
            }),
            EngineEvent::Console(m) => self.tell(ToolsMessage::Message {
                from: lumen_common::inspect::TAB,
                json: log_entry(m),
            }),
            _ => {}
        }
    }

    /// The page wants something.
    pub fn request(&mut self, request: ToolsRequest) -> Option<Wish> {
        match request {
            ToolsRequest::Ready => {
                if std::mem::replace(&mut self.ready, true) {
                    // (It was loaded again and knows nothing.)
                    self.send(InspectCommand::Detach);
                    self.send(InspectCommand::Attach);
                }
                for message in std::mem::take(&mut self.waiting) {
                    self.tell(message);
                }
            }
            ToolsRequest::Send { to, json } => self.send(InspectCommand::Message {
                to,
                json: json.into(),
            }),
            ToolsRequest::Copy(text) => self.page.copy_to_clipboard(&text),
            ToolsRequest::Close => return Some(Wish::Close),
            ToolsRequest::Place(place) => return Some(Wish::Place(place)),
        }
        None
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.send(InspectCommand::Detach);
        self.page.shutdown_all();
    }
}

fn log_entry(m: &ConsoleMessage) -> String {
    let level = match m.level {
        ConsoleLevel::Debug => "debug",
        ConsoleLevel::Log => "log",
        ConsoleLevel::Info => "info",
        ConsoleLevel::Warn => "warning",
        ConsoleLevel::Error => "error",
    };
    let place = m.source.as_ref();
    let place = place.map(|(url, line)| match line {
        0 => url.to_string(),
        line => format!("{url}:{line}"),
    });
    event(
        "Log.entryAdded",
        obj! { "level": level, "text": m.text.as_str(), "place": place },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_area_is_shared() {
        let area = PxRect {
            x: 0,
            y: 100,
            w: 1920,
            h: 980,
        };
        let (page, tools) = split(area, ToolsPlace::Right, 0.0, 1.0);
        assert_eq!((page.x, page.w + tools.w, tools.x), (0, 1920, page.w));
        assert_eq!((tools.y, tools.h), (100, 980));
        let (page, tools) = split(area, ToolsPlace::Bottom, 300.0, 1.5);
        assert_eq!((page.h, tools.y, tools.h), (530, 630, 450));
        // The page keeps its room, however large the tools are asked to be,
        // and a window too small for both is halved.
        let (page, _) = split(area, ToolsPlace::Right, 5000.0, 1.0);
        assert_eq!(page.w, 240);
        let small = PxRect { w: 400, ..area };
        assert_eq!(split(small, ToolsPlace::Right, 5000.0, 1.0).1.w, 200);
        assert_eq!(split(small, ToolsPlace::Right, 10.0, 1.0).1.w, 200);
    }

    #[test]
    fn the_page_takes_the_themes_colours() {
        let theme = Theme::default();
        let page = html(&theme);
        assert!(page.contains("class=\"light\"") && page.contains("--accent:#"));
        // (It is one document: nothing in it ends the script or the style.)
        assert_eq!(page.matches("</script>").count(), 1);
        assert_eq!(page.matches("</style>").count(), 1);
    }
}
