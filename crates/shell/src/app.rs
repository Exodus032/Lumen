//! The winit application: window, softbuffer surface, input handling,
//! keyboard shortcuts and drawing (chrome + page + status bubble).

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lumen_common::display::{DisplayItem, DisplayList, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::msg::{EngineEvent, InputEvent, Modifiers, MouseButton, TabId};
use lumen_common::style::{Color, Cursor};
use lumen_common::text::TextSystem;
use lumen_common::{Error, Point, Rect, Size, Url};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Window, WindowId};

use crate::ShellDeps;
use crate::chrome::{self, CHROME_H, ChromeLayout, ChromeView, Fonts, Hit, TabView};
use crate::clipboard;
use crate::history::GlobalHistory;
use crate::internal::{self, Applied, ImportRequest, Pages, SETTINGS_URL};
use crate::omnibox::{self, NEW_TAB_URL, Omnibox};
use crate::tabs::{Deliver, OpenMode, TabManager};

/// Cookies as the fetcher takes them (the jar owns the domain rules).
fn cookies_in(cookies: &[lumen_import::Cookie]) -> Vec<lumen_net::CookieIn> {
    cookies
        .iter()
        .map(|c| lumen_net::CookieIn {
            domain: c.host.trim_start_matches('.').to_owned(),
            domain_suffixed: c.host.starts_with('.'),
            path: c.path.clone(),
            name: c.name.clone(),
            value: c.value.clone(),
            expires: c.expires,
            secure: c.secure,
            http_only: c.http_only,
        })
        .collect()
}

/// The pages an import changes, reloaded when it finishes.
fn shows_imported_data(url: &Url) -> bool {
    matches!(url.path(), "settings" | "bookmarks") && url.scheme() == "about"
}

/// A loaded page that painted no text and no image: JS-only sites serve an
/// empty shell, so the window would otherwise be a blank white rectangle.
fn rendered_nothing(frame: &lumen_common::msg::Frame) -> bool {
    !frame.display_list.items.iter().any(|item| match item {
        DisplayItem::Glyphs { glyphs, .. } => !glyphs.is_empty(),
        DisplayItem::Image { .. } => true,
        _ => false,
    })
}

/// Wheel scroll per line ("notch"), CSS px.
const LINE_SCROLL: f32 = 100.0;
/// Arrow-key scroll step, CSS px.
const ARROW_SCROLL: f32 = 40.0;
const DEFAULT_SIZE: (u32, u32) = (1280, 800);

/// Events posted to the winit loop from other threads.
#[derive(Debug)]
pub enum UserEvent {
    /// Engine event tagged with tab and engine epoch.
    Engine(TabId, u64, EngineEvent),
    /// Clipboard text fetched for a paste into the omnibox.
    Paste(String),
    /// A finished `about:import` run.
    Imported(Box<Applied>),
}

/// Command-line options: `lumen [--size=WxH] [url…]`.
#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub size: Option<(u32, u32)>,
    pub urls: Vec<String>,
}

impl Options {
    pub fn parse(args: Vec<String>) -> Options {
        let mut opts = Options::default();
        for arg in args {
            if let Some(size) = arg.strip_prefix("--size=") {
                opts.size = size
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(u32, u32)| w > 0 && h > 0);
            } else {
                opts.urls.push(arg);
            }
        }
        opts
    }
}

pub fn run(deps: ShellDeps, args: Vec<String>) -> lumen_common::Result<()> {
    let options = Options::parse(args);
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| Error::Other(format!("event loop: {e}")))?;
    let proxy = Arc::new(Mutex::new(event_loop.create_proxy()));
    let mut app = App::new(deps, proxy, options);
    event_loop
        .run_app(&mut app)
        .map_err(|e| Error::Other(format!("event loop: {e}")))
}

struct Gfx {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    _context: softbuffer::Context<Rc<Window>>,
    size: (u32, u32),
}

struct App {
    text: Arc<dyn TextSystem>,
    rasterizer: Arc<dyn Rasterizer>,
    chrome_rasterizer: Arc<dyn Rasterizer>,
    pages: Arc<Pages>,
    /// The cookie jar behind `pages`, saved on exit.
    fetcher: Arc<lumen_net::NetFetcher>,
    proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    tabs: TabManager,
    options: Options,
    started: bool,
    gfx: Option<Gfx>,
    fonts: Fonts,
    omnibox: Omnibox,
    modifiers: ModifiersState,
    scale: f64,
    /// Pointer position in window CSS px.
    pointer: Option<Point>,
    hover: Hit,
    /// Chrome element under the last button press.
    pressed: Hit,
    /// A button went down on the page (its release goes to the page too).
    page_pressed: bool,
    pointer_in_page: bool,
    omnibox_drag: bool,
    cursor_icon: CursorIcon,
    window_title: String,
    viewport_dirty: bool,
    blank: DisplayList,
}

impl App {
    fn new(deps: ShellDeps, proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>, options: Options) -> App {
        let sink_proxy = proxy.clone();
        let deliver: Deliver = Arc::new(move |tab, epoch, event| {
            if let Ok(p) = sink_proxy.lock() {
                let _ = p.send_event(UserEvent::Engine(tab, epoch, event));
            }
        });
        let history = GlobalHistory::default_path()
            .map_or_else(GlobalHistory::in_memory, GlobalHistory::open);
        let (w, h) = options.size.unwrap_or(DEFAULT_SIZE);
        let viewport = Size::new(w as f32, (h as f32 - CHROME_H).max(0.0));
        let tabs = TabManager::new(deps.spawner, deliver, history, viewport, 1.0);
        App {
            text: deps.services.text,
            rasterizer: deps.rasterizer,
            chrome_rasterizer: deps.chrome_rasterizer,
            pages: deps.pages,
            fetcher: deps.fetcher,
            proxy,
            tabs,
            options,
            started: false,
            gfx: None,
            fonts: Fonts::default(),
            omnibox: Omnibox::new(),
            modifiers: ModifiersState::empty(),
            scale: 1.0,
            pointer: None,
            hover: Hit::None,
            pressed: Hit::None,
            page_pressed: false,
            pointer_in_page: false,
            omnibox_drag: false,
            cursor_icon: CursorIcon::Default,
            window_title: String::new(),
            viewport_dirty: false,
            blank: DisplayList::new(Size::ZERO, Color::WHITE),
        }
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    /// Height of the chrome in device px (integral, so page pixels align).
    fn chrome_px(&self) -> u32 {
        let h = self.gfx.as_ref().map_or(0, |g| g.size.1);
        ((CHROME_H as f64 * self.scale).round() as u32).min(h)
    }

    /// Page area top in window CSS px.
    fn page_top(&self) -> f32 {
        (self.chrome_px() as f64 / self.scale) as f32
    }

    fn page_viewport(&self) -> Size {
        let Some(g) = &self.gfx else {
            return Size::ZERO;
        };
        let s = self.scale as f32;
        Size::new(
            g.size.0 as f32 / s,
            g.size.1.saturating_sub(self.chrome_px()) as f32 / s,
        )
    }

    fn layout(&self) -> ChromeLayout {
        let w = self.gfx.as_ref().map_or(0, |g| g.size.0);
        ChromeLayout::new((w as f64 / self.scale) as f32, self.tabs.tabs().len())
    }

    fn url_text(&self) -> String {
        self.tabs
            .active()
            .map(|t| omnibox::display_text(t.url()))
            .unwrap_or_default()
    }

    fn modifiers(&self) -> Modifiers {
        let m = self.modifiers;
        Modifiers {
            shift: m.shift_key(),
            ctrl: m.control_key(),
            alt: m.alt_key(),
            meta: m.super_key(),
        }
    }

    fn to_document(&self, p: Point) -> Point {
        let scroll = self.tabs.active().map_or(Point::ZERO, |t| t.scroll());
        Point::new(p.x + scroll.x, p.y - self.page_top() + scroll.y)
    }

    fn focus_omnibox(&mut self) {
        let text = self.url_text();
        self.omnibox.focus(&text);
        self.request_redraw();
    }

    fn new_tab(&mut self) {
        let url = Url::parse(NEW_TAB_URL).expect("static URL");
        self.tabs
            .open_tab(url, OpenMode::Foreground, None, Instant::now());
        self.omnibox.focus("");
        self.request_redraw();
    }

    fn activate(&mut self, idx: usize) {
        if idx < self.tabs.tabs().len() && idx != self.tabs.active_index() {
            self.tabs.activate(idx, Instant::now());
            self.omnibox.blur();
            self.request_redraw();
        }
    }

    fn cycle_tab(&mut self, forward: bool) {
        let n = self.tabs.tabs().len();
        let cur = self.tabs.active_index();
        self.activate(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
    }

    fn close_tab(&mut self, idx: usize) {
        let was_active = idx == self.tabs.active_index();
        self.tabs.close_tab(idx, Instant::now());
        if was_active {
            self.omnibox.blur();
        }
        if self
            .tabs
            .active()
            .is_some_and(|t| t.url().as_str() == NEW_TAB_URL)
            && was_active
        {
            self.omnibox.focus("");
        }
        self.request_redraw();
    }

    /// Open the settings page in the active tab, or a new one when the
    /// current page is already settings-based.
    fn open_settings(&mut self) {
        let url = Url::parse(SETTINGS_URL).expect("static URL");
        match self.tabs.active().map(|t| t.url().as_str()) {
            Some(SETTINGS_URL) => self.focus_omnibox(),
            _ => {
                self.tabs
                    .open_tab(url, OpenMode::Foreground, None, Instant::now());
                self.omnibox.blur();
                self.request_redraw();
            }
        }
    }

    /// Start an `about:import` request off the UI thread; the settings page
    /// stays put and refreshes when the result arrives.
    fn start_import(&mut self, request: ImportRequest) {
        self.pages.set_running(true);
        self.tabs.reload_where(shows_imported_data);
        self.request_redraw();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let applied = internal::run_import(&request);
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(UserEvent::Imported(Box::new(applied)));
            }
        });
    }

    fn reload_or_stop(&mut self) {
        if self.tabs.active().is_some_and(|t| t.is_loading()) {
            self.tabs.stop();
        } else {
            self.tabs.reload();
        }
        self.request_redraw();
    }

    fn set_cursor(&mut self, icon: CursorIcon) {
        if icon != self.cursor_icon {
            self.cursor_icon = icon;
            if let Some(g) = &self.gfx {
                g.window.set_cursor(icon);
            }
        }
    }

    fn page_cursor(&self) -> CursorIcon {
        match self.tabs.active().map_or(Cursor::Auto, |t| t.cursor()) {
            Cursor::Auto | Cursor::Default => CursorIcon::Default,
            Cursor::Pointer => CursorIcon::Pointer,
            Cursor::Text => CursorIcon::Text,
            Cursor::Wait => CursorIcon::Wait,
            Cursor::Progress => CursorIcon::Progress,
            Cursor::Move => CursorIcon::Move,
            Cursor::NotAllowed => CursorIcon::NotAllowed,
            Cursor::Crosshair => CursorIcon::Crosshair,
            Cursor::Help => CursorIcon::Help,
        }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let (w, h) = self.options.size.unwrap_or(DEFAULT_SIZE);
        let attrs = Window::default_attributes()
            .with_title("Lumen")
            .with_inner_size(LogicalSize::new(w, h));
        let window = Rc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("window: {e}"))?,
        );
        let context =
            softbuffer::Context::new(window.clone()).map_err(|e| format!("softbuffer: {e}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| format!("softbuffer: {e}"))?;
        let size = window.inner_size();
        self.scale = window.scale_factor();
        self.gfx = Some(Gfx {
            window,
            surface,
            _context: context,
            size: (size.width, size.height),
        });
        self.tabs
            .set_viewport(self.page_viewport(), self.scale as f32);

        let now = Instant::now();
        let urls: Vec<Url> = std::mem::take(&mut self.options.urls)
            .iter()
            .filter_map(|s| omnibox::classify(s))
            .collect();
        if urls.is_empty() {
            self.new_tab();
        } else {
            for (i, url) in urls.into_iter().enumerate() {
                let mode = if i == 0 {
                    OpenMode::Foreground
                } else {
                    OpenMode::Background
                };
                self.tabs.open_tab(url, mode, None, now);
            }
        }
        self.request_redraw();
        Ok(())
    }

    // --- input ---------------------------------------------------------------

    fn on_pointer_move(&mut self, p: Point) {
        self.pointer = Some(p);
        if self.omnibox_drag {
            let offset = chrome::omnibox_offset_at(
                &self.layout(),
                &self.omnibox,
                &*self.text,
                &self.fonts,
                p.x,
            );
            self.omnibox.move_to(offset, true);
            self.request_redraw();
            return;
        }
        if p.y < self.page_top() && !self.page_pressed {
            if self.pointer_in_page {
                self.pointer_in_page = false;
                self.tabs.send_input(InputEvent::MouseLeave);
            }
            let hit = self.layout().hit(p, self.tabs.active_index());
            if hit != self.hover {
                self.hover = hit;
                self.request_redraw();
            }
            self.set_cursor(if hit == Hit::Omnibox {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        } else {
            if self.hover != Hit::None {
                self.hover = Hit::None;
                self.request_redraw();
            }
            self.pointer_in_page = true;
            let pos = self.to_document(p);
            self.tabs.send_input(InputEvent::MouseMove { pos });
            self.set_cursor(self.page_cursor());
        }
    }

    fn on_pointer_leave(&mut self) {
        self.pointer = None;
        if self.pointer_in_page {
            self.pointer_in_page = false;
            self.tabs.send_input(InputEvent::MouseLeave);
        }
        if self.hover != Hit::None {
            self.hover = Hit::None;
            self.request_redraw();
        }
    }

    fn on_mouse_button(&mut self, state: ElementState, button: winit::event::MouseButton) {
        use winit::event::MouseButton as W;
        let pressed = state == ElementState::Pressed;
        let button = match button {
            W::Left => MouseButton::Left,
            W::Middle => MouseButton::Middle,
            W::Right => MouseButton::Right,
            W::Back => {
                if pressed {
                    self.tabs.back();
                    self.request_redraw();
                }
                return;
            }
            W::Forward => {
                if pressed {
                    self.tabs.forward();
                    self.request_redraw();
                }
                return;
            }
            W::Other(_) => return,
        };
        let Some(p) = self.pointer else { return };
        let modifiers = self.modifiers();
        if pressed {
            if p.y < self.page_top() {
                let layout = self.layout();
                let hit = layout.hit(p, self.tabs.active_index());
                self.pressed = hit;
                if button != MouseButton::Left {
                    return;
                }
                match hit {
                    Hit::Tab(i) => self.activate(i),
                    Hit::Omnibox => {
                        if self.omnibox.is_focused() {
                            let offset = chrome::omnibox_offset_at(
                                &layout,
                                &self.omnibox,
                                &*self.text,
                                &self.fonts,
                                p.x,
                            );
                            self.omnibox.move_to(offset, modifiers.shift);
                            self.omnibox_drag = true;
                            self.request_redraw();
                        } else {
                            self.focus_omnibox();
                        }
                    }
                    _ => {}
                }
                if hit != Hit::Omnibox && self.omnibox.is_focused() {
                    self.omnibox.blur();
                    self.request_redraw();
                }
            } else {
                if self.omnibox.is_focused() {
                    self.omnibox.blur();
                    self.request_redraw();
                }
                self.page_pressed = true;
                let pos = self.to_document(p);
                self.tabs.send_input(InputEvent::MouseDown {
                    pos,
                    button,
                    modifiers,
                });
            }
        } else {
            self.omnibox_drag = false;
            if self.page_pressed {
                self.page_pressed = false;
                let pos = self.to_document(p);
                self.tabs.send_input(InputEvent::MouseUp {
                    pos,
                    button,
                    modifiers,
                });
                return;
            }
            let hit = self.layout().hit(p, self.tabs.active_index());
            let pressed_hit = std::mem::take(&mut self.pressed);
            if hit != pressed_hit {
                return;
            }
            match (button, hit) {
                (MouseButton::Left, Hit::CloseTab(i))
                | (MouseButton::Middle, Hit::Tab(i) | Hit::CloseTab(i)) => {
                    self.close_tab(i);
                }
                (MouseButton::Left, Hit::NewTab) => self.new_tab(),
                (MouseButton::Left, Hit::Back) => {
                    self.tabs.back();
                    self.request_redraw();
                }
                (MouseButton::Left, Hit::Forward) => {
                    self.tabs.forward();
                    self.request_redraw();
                }
                (MouseButton::Left, Hit::Reload) => self.reload_or_stop(),
                (MouseButton::Left, Hit::Settings) => self.open_settings(),
                _ => {}
            }
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let (mut dx, mut dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-x * LINE_SCROLL, -y * LINE_SCROLL),
            MouseScrollDelta::PixelDelta(p) => {
                ((-p.x / self.scale) as f32, (-p.y / self.scale) as f32)
            }
        };
        if self.modifiers.shift_key() && dx == 0.0 {
            (dx, dy) = (dy, 0.0);
        }
        if self.tabs.scroll_by(dx, dy) {
            self.request_redraw();
            if let Some(p) = self.pointer.filter(|p| p.y >= self.page_top()) {
                let pos = self.to_document(p);
                self.tabs.send_input(InputEvent::MouseMove { pos });
            }
        }
    }

    fn on_key(&mut self, event: &KeyEvent) {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        // Browser-wide shortcuts.
        match &event.logical_key {
            Key::Character(c) if ctrl && !alt => {
                let c = c.to_lowercase();
                match c.as_str() {
                    "t" => return self.new_tab(),
                    "w" => return self.close_tab(self.tabs.active_index()),
                    "l" => return self.focus_omnibox(),
                    "r" => return self.reload(),
                    "9" => return self.activate(self.tabs.tabs().len().saturating_sub(1)),
                    d if d.len() == 1 && ("1"..="8").contains(&d) => {
                        return self.activate(d.parse::<usize>().unwrap_or(1) - 1);
                    }
                    _ => {}
                }
            }
            Key::Character(c) if alt && !ctrl && c.eq_ignore_ascii_case("d") => {
                return self.focus_omnibox();
            }
            Key::Named(NamedKey::Tab) if ctrl => return self.cycle_tab(!shift),
            Key::Named(NamedKey::PageDown) if ctrl => return self.cycle_tab(true),
            Key::Named(NamedKey::PageUp) if ctrl => return self.cycle_tab(false),
            Key::Named(NamedKey::F5) => return self.reload(),
            Key::Named(NamedKey::F6) => return self.focus_omnibox(),
            Key::Named(NamedKey::ArrowLeft) if alt && !ctrl => {
                self.tabs.back();
                return self.request_redraw();
            }
            Key::Named(NamedKey::ArrowRight) if alt && !ctrl => {
                self.tabs.forward();
                return self.request_redraw();
            }
            Key::Named(NamedKey::BrowserBack) => {
                self.tabs.back();
                return self.request_redraw();
            }
            Key::Named(NamedKey::BrowserForward) => {
                self.tabs.forward();
                return self.request_redraw();
            }
            _ => {}
        }
        if self.omnibox.is_focused() {
            self.omnibox_key(event, ctrl, alt, shift);
            self.request_redraw();
        } else {
            self.page_key(event, shift);
        }
    }

    fn reload(&mut self) {
        self.tabs.reload();
        self.request_redraw();
    }

    fn omnibox_key(&mut self, event: &KeyEvent, ctrl: bool, alt: bool, shift: bool) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => {
                if let Some(url) = self.omnibox.target() {
                    if alt {
                        self.tabs
                            .open_tab(url, OpenMode::Foreground, None, Instant::now());
                    } else {
                        self.tabs.navigate(url);
                    }
                }
                self.omnibox.blur();
            }
            Key::Named(NamedKey::Escape) => {
                let url_text = self.url_text();
                if self.omnibox.text() != url_text {
                    self.omnibox.focus(&url_text);
                } else {
                    self.omnibox.blur();
                }
            }
            Key::Named(NamedKey::Backspace) => {
                if ctrl {
                    self.omnibox.move_left(true, true);
                }
                self.omnibox.backspace();
            }
            Key::Named(NamedKey::Delete) => {
                if ctrl {
                    self.omnibox.move_right(true, true);
                }
                self.omnibox.delete();
            }
            Key::Named(NamedKey::ArrowLeft) => self.omnibox.move_left(shift, ctrl),
            Key::Named(NamedKey::ArrowRight) => self.omnibox.move_right(shift, ctrl),
            Key::Named(NamedKey::Home) => self.omnibox.home(shift),
            Key::Named(NamedKey::End) => self.omnibox.end(shift),
            Key::Character(c) if ctrl && !alt => match c.to_lowercase().as_str() {
                "a" => self.omnibox.select_all(),
                "c" => clipboard::copy(self.omnibox.selected_text()),
                "x" => clipboard::copy(&self.omnibox.cut()),
                "v" => {
                    let proxy = self.proxy.clone();
                    std::thread::spawn(move || {
                        if let Some(text) = clipboard::paste()
                            && let Ok(p) = proxy.lock()
                        {
                            let _ = p.send_event(UserEvent::Paste(text));
                        }
                    });
                }
                _ => {}
            },
            _ => {
                if let Some(text) = &event.text
                    && !(ctrl && !alt)
                    && !text.chars().any(char::is_control)
                {
                    self.omnibox.insert(text, Some(self.tabs.history()));
                }
            }
        }
    }

    fn page_key(&mut self, event: &KeyEvent, shift: bool) {
        let page = self.tabs.viewport().height * 0.875;
        let scroll = self.tabs.active().map_or(Point::ZERO, |t| t.scroll());
        let moved = match &event.logical_key {
            Key::Named(NamedKey::PageDown) => self.tabs.scroll_by(0.0, page),
            Key::Named(NamedKey::PageUp) => self.tabs.scroll_by(0.0, -page),
            Key::Named(NamedKey::Space) => {
                self.tabs.scroll_by(0.0, if shift { -page } else { page })
            }
            Key::Named(NamedKey::ArrowDown) => self.tabs.scroll_by(0.0, ARROW_SCROLL),
            Key::Named(NamedKey::ArrowUp) => self.tabs.scroll_by(0.0, -ARROW_SCROLL),
            Key::Named(NamedKey::ArrowRight) => self.tabs.scroll_by(ARROW_SCROLL, 0.0),
            Key::Named(NamedKey::ArrowLeft) => self.tabs.scroll_by(-ARROW_SCROLL, 0.0),
            Key::Named(NamedKey::Home) => self.tabs.scroll_to(Point::new(scroll.x, 0.0)),
            Key::Named(NamedKey::End) => self.tabs.scroll_to(Point::new(scroll.x, f32::MAX)),
            Key::Named(NamedKey::Escape) if self.tabs.active().is_some_and(|t| t.is_loading()) => {
                self.tabs.stop();
                true
            }
            _ => false,
        };
        if moved {
            self.request_redraw();
        }
    }

    /// Apply a finished import: bookmarks, history, cookies, then refresh the
    /// pages that show them.
    fn finish_import(&mut self, applied: Applied) {
        let Applied { report, .. } = applied;
        let (any, _) = self.pages.apply(&report);
        if any {
            self.tabs.history_import(&report.visits);
            self.fetcher.import_cookies(&cookies_in(&report.cookies));
            self.fetcher.save_cookies();
        }
        self.tabs.reload_where(shows_imported_data);
        self.request_redraw();
    }

    // --- drawing ---------------------------------------------------------------

    fn render(&mut self) {
        let layout = self.layout();
        let chrome_px = self.chrome_px();
        let url_text = self.url_text();
        let title = self
            .tabs
            .active()
            .map_or("", |t| t.display_title())
            .to_owned();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let size = gfx.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        if gfx.size != (size.width, size.height) {
            gfx.size = (size.width, size.height);
        }
        if let Err(e) = gfx.surface.resize(w, h) {
            eprintln!("lumen: surface resize: {e}");
            return;
        }
        let mut buffer = match gfx.surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("lumen: surface buffer: {e}");
                return;
            }
        };
        let (w, h) = (w.get(), h.get());
        let scale = self.scale as f32;
        let mut target = FrameBufferMut {
            width: w,
            height: h,
            pixels: &mut buffer,
        };

        // Chrome.
        let tab_titles: Vec<TabView<'_>> = self
            .tabs
            .tabs()
            .iter()
            .map(|t| TabView {
                title: t.display_title(),
                loading: t.is_loading(),
            })
            .collect();
        let active = self.tabs.active();
        let view = ChromeView {
            tabs: tab_titles,
            active: self.tabs.active_index(),
            can_back: active.is_some_and(|t| t.can_go_back()),
            can_forward: active.is_some_and(|t| t.can_go_forward()),
            loading: active.is_some_and(|t| t.is_loading()),
            omnibox: &self.omnibox,
            url_text: &url_text,
            hover: self.hover,
        };
        let chrome_list = chrome::build_chrome(&layout, &view, &*self.text, &self.fonts);
        let chrome_dest = Rect::new(0.0, 0.0, w as f32, chrome_px as f32);
        let params = RasterParams {
            dest: chrome_dest,
            scroll: Point::ZERO,
            scale,
        };
        self.chrome_rasterizer
            .rasterize(&chrome_list, &*self.text, &mut target, &params);
        drop(chrome_list);

        // Page.
        if h > chrome_px {
            let dest = Rect::new(0.0, chrome_px as f32, w as f32, (h - chrome_px) as f32);
            let (list, scroll) =
                match active.and_then(|t| t.frame().map(|f| (&*f.display_list, t.scroll()))) {
                    Some(x) => x,
                    None => (&self.blank, Point::ZERO),
                };
            self.rasterizer.rasterize(
                list,
                &*self.text,
                &mut target,
                &RasterParams {
                    dest,
                    scroll,
                    scale,
                },
            );

            // A blank page gets an explanation instead of a white rectangle.
            if let Some(tab) = active
                && matches!(tab.url().scheme(), "http" | "https")
                && tab.frame().is_some_and(rendered_nothing)
            {
                let page = Rect::new(
                    0.0,
                    chrome_px as f32 / scale,
                    w as f32 / scale,
                    (h - chrome_px) as f32 / scale,
                );
                let (list, rect) = chrome::build_page_notice(
                    tab.display_title(),
                    tab.url().as_str(),
                    page,
                    &*self.text,
                    &self.fonts,
                );
                let dest = Rect::new(
                    (rect.x * scale).round(),
                    (rect.y * scale).round(),
                    (rect.width * scale).round(),
                    (rect.height * scale).round(),
                );
                self.chrome_rasterizer.rasterize(
                    &list,
                    &*self.text,
                    &mut target,
                    &RasterParams {
                        dest,
                        scroll: rect.origin(),
                        scale,
                    },
                );
            }

            // Status bubble.
            if let Some(link) = active.and_then(|t| t.hovered_link()) {
                let page = Rect::new(
                    0.0,
                    chrome_px as f32 / scale,
                    w as f32 / scale,
                    (h - chrome_px) as f32 / scale,
                );
                let (list, rect) =
                    chrome::build_status_bubble(link.as_str(), page, &*self.text, &self.fonts);
                let dest = Rect::new(
                    (rect.x * scale).round(),
                    (rect.y * scale).round(),
                    (rect.width * scale).round(),
                    (rect.height * scale).round(),
                );
                let params = RasterParams {
                    dest,
                    scroll: rect.origin(),
                    scale,
                };
                self.chrome_rasterizer
                    .rasterize(&list, &*self.text, &mut target, &params);
            }
        }
        if let Err(e) = buffer.present() {
            eprintln!("lumen: present: {e}");
        }

        let window_title = if title.is_empty() {
            "Lumen".to_owned()
        } else {
            format!("{title} - Lumen")
        };
        if window_title != self.window_title {
            gfx.window.set_title(&window_title);
            self.window_title = window_title;
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        if let Err(e) = self.start(event_loop) {
            eprintln!("lumen: {e}");
            event_loop.exit();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Imported(applied) => self.finish_import(*applied),
            UserEvent::Engine(tab, epoch, event) => {
                if let EngineEvent::OpenUrl { url, disposition } = &event
                    && let Some(request) = ImportRequest::parse(url)
                {
                    // Only from an internal page, so a web page cannot spam
                    // imports by linking to `about:import`.
                    let from_internal = self
                        .tabs
                        .active()
                        .is_some_and(|t| t.url().scheme() == "about");
                    if from_internal
                        && matches!(
                            *disposition,
                            lumen_common::msg::Disposition::CurrentTab
                                | lumen_common::msg::Disposition::CurrentTabReplace
                        )
                    {
                        self.start_import(request);
                        return;
                    }
                }
                if let EngineEvent::OpenUrl { url, .. } = &event
                    && url.as_str() == SETTINGS_URL
                {
                    // Settings links stay a same-tab navigation, but do not
                    // stack history entries while already on the page.
                    if self.tabs.active().map(|t| t.url().as_str()) != Some(SETTINGS_URL) {
                        self.tabs.navigate(url.clone());
                    }
                    return;
                }
                let cursor_event = matches!(event, EngineEvent::CursorChanged(_));
                if self.tabs.handle_event(tab, epoch, event, Instant::now()) {
                    self.request_redraw();
                }
                if cursor_event && self.pointer_in_page {
                    self.set_cursor(self.page_cursor());
                }
            }
            UserEvent::Paste(text) => {
                if self.omnibox.is_focused() {
                    self.omnibox.insert(&text, None);
                    self.request_redraw();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {

        match event {
            WindowEvent::CloseRequested => {
                self.tabs.shutdown_all();
                self.fetcher.save_cookies();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(g) = &mut self.gfx {
                    g.size = (size.width, size.height);
                }
                self.viewport_dirty = true;
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor;
                self.viewport_dirty = true;
                self.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.scale;
                self.on_pointer_move(Point::new((position.x / s) as f32, (position.y / s) as f32));
            }
            WindowEvent::CursorLeft { .. } => self.on_pointer_leave(),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    self.on_key(&event);
                }
            }
            WindowEvent::RedrawRequested => self.render(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.viewport_dirty {
            self.viewport_dirty = false;
            self.tabs
                .set_viewport(self.page_viewport(), self.scale as f32);
        }
        match self.tabs.tick(Instant::now()) {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.tabs.shutdown_all();
        self.fetcher.save_cookies();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let o = Options::parse(vec![
            "--size=1920x1080".into(),
            "example.com".into(),
            "foo bar".into(),
        ]);
        assert_eq!(
            o,
            Options {
                size: Some((1920, 1080)),
                urls: vec!["example.com".into(), "foo bar".into()]
            }
        );
        assert_eq!(Options::parse(vec!["--size=0x5".into()]).size, None);
    }
}
