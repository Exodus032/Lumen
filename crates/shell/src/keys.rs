//! Keyboard routing (window-free, unit-tested): shell shortcuts first, then
//! the focused omnibox, a tab-modal dialog, an open `<select>` list, or the
//! page. Keys the page gets are translated to DOM keys ([`msg::KeyEvent`]);
//! editing keys (Ctrl+A/C/V/X/Z/Y, Shift/Ctrl+Insert, Backspace, Home/End, …)
//! are not shell shortcuts, so a focused text control receives them; scrolling
//! keys act only when the engine answers [`EngineEvent::KeyUnhandled`]
//! (`lumen_common::msg::EngineEvent`), via [`scroll_for`].

use crate::zoom::ZoomStep;
use lumen_common::msg::{self, Modifiers, NamedKey as DomKey};
use winit::keyboard::{Key, NamedKey};

/// Arrow-key scroll step, CSS px.
pub const ARROW_SCROLL: f32 = 40.0;
/// Page scroll as a fraction of the viewport height.
const PAGE_FRACTION: f32 = 0.875;

/// A browser-level command bound to a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    NewTab,
    CloseTab,
    FocusOmnibox,
    Reload,
    /// Everything from the server again.
    HardReload,
    /// Ctrl+1..8 (0-based index).
    ActivateTab(usize),
    /// Ctrl+9.
    ActivateLastTab,
    CycleTab {
        forward: bool,
    },
    Back,
    Forward,
    /// Escape while the active tab is loading.
    Stop,
    /// Find in page: Ctrl+F, F3 / Ctrl+G and their Shift variants.
    Find(FindKey),
    /// Page zoom: Ctrl+= / Ctrl++ / numpad + (in), Ctrl+- (out), Ctrl+0.
    Zoom(ZoomStep),
    /// Ctrl+Shift+T: reopen the most recently closed tab.
    ReopenTab,
    /// Alt+Home: the active tab goes to the home (new-tab) page.
    Home,
    /// F11: toggle window fullscreen.
    Fullscreen,
    /// Ctrl+H: `about:history` (switch to an open one or a new tab).
    History,
    /// Ctrl+J: `about:downloads`.
    Downloads,
    /// Ctrl+D: bookmark the active page, or remove its bookmark.
    Bookmark,
    /// Ctrl+U: the active page's source in a new tab.
    ViewSource,
    /// Ctrl+P: print the active page.
    Print,
    /// Ctrl+N: a new browser window (new-tab page).
    NewWindow,
    /// Ctrl+Shift+N: a new incognito window.
    NewIncognitoWindow,
    /// Ctrl+Shift+W: close the window and all its tabs.
    CloseWindow,
    /// Ctrl+K / Ctrl+E: focus the omnibox for a search (`?` prefix).
    SearchOmnibox,
    /// Ctrl+Shift+Delete: the "Clear browsing data" settings section.
    ClearBrowsingData,
    /// Ctrl+S: save the page.
    SavePage,
    /// Ctrl+Shift+PageUp/PageDown: move the active tab left/right.
    MoveTab {
        right: bool,
    },
    /// Ctrl+Shift+B: show or hide the bookmarks bar.
    ToggleBookmarksBar,
    /// Ctrl+Shift+O: `about:bookmarks`.
    BookmarkManager,
    /// Alt+F / Alt+E: the toolbar's menu.
    AppMenu,
    /// The developer tools.
    Tools(ToolsKey),
    /// Ctrl+Shift+A: find a tab.
    SearchTabs,
    /// Alt+Shift+T: the keys go to the tab strip.
    FocusTabs,
    /// A group of tabs.
    Group(GroupKey),
}

/// What to do with the group of the tab in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKey {
    /// Alt+Shift+P: put the tab into a new one.
    New,
    /// Alt+Shift+C: a new tab in it.
    NewTab,
    /// Alt+Shift+W
    Close,
}

/// What to do with the developer tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolsKey {
    /// F12 / Ctrl+Shift+I: open or close them.
    Toggle,
    /// Ctrl+Shift+J: open them at the console.
    Console,
    /// Ctrl+Shift+C: pick an element of the page.
    Pick,
    /// "Inspect" in the page's menu: the element clicked last.
    Clicked,
}

/// A find-in-page shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKey {
    /// Ctrl+F: open the find bar (or refocus it).
    Open,
    /// F3 / Ctrl+G (next), Shift+F3 / Ctrl+Shift+G (previous).
    Step { forward: bool },
}

/// The shell shortcut bound to DOM `key` with `m`: every binding a DOM key
/// can express (the automation channel's keys are DOM keys, so `key …`
/// lines reach the same actions as real presses).
pub fn dom_shortcut(key: &msg::Key, m: Modifiers) -> Option<Action> {
    let (ctrl, alt, shift) = (m.ctrl, m.alt, m.shift);
    match *key {
        msg::Key::Character(c) if ctrl && !alt => match c.to_ascii_lowercase() {
            'f' if !shift => Some(Action::Find(FindKey::Open)),
            'g' => Some(Action::Find(FindKey::Step { forward: !shift })),
            't' if shift => Some(Action::ReopenTab),
            't' => Some(Action::NewTab),
            '=' | '+' => Some(Action::Zoom(ZoomStep::In)),
            '-' | '_' => Some(Action::Zoom(ZoomStep::Out)),
            '0' => Some(Action::Zoom(ZoomStep::Reset)),
            'w' if shift => Some(Action::CloseWindow),
            'w' => Some(Action::CloseTab),
            'n' if shift => Some(Action::NewIncognitoWindow),
            'n' => Some(Action::NewWindow),
            'k' | 'e' if !shift => Some(Action::SearchOmnibox),
            's' if !shift => Some(Action::SavePage),
            // Ctrl+B alone is bold in editors: only the Shift chord.
            'b' if shift => Some(Action::ToggleBookmarksBar),
            'o' if shift => Some(Action::BookmarkManager),
            'h' => Some(Action::History),
            'a' if shift => Some(Action::SearchTabs),
            'i' if shift => Some(Action::Tools(ToolsKey::Toggle)),
            'c' if shift => Some(Action::Tools(ToolsKey::Pick)),
            'j' if shift => Some(Action::Tools(ToolsKey::Console)),
            'j' => Some(Action::Downloads),
            'd' => Some(Action::Bookmark),
            'u' => Some(Action::ViewSource),
            'p' if !shift => Some(Action::Print),
            'l' => Some(Action::FocusOmnibox),
            'r' if shift => Some(Action::HardReload),
            'r' => Some(Action::Reload),
            '9' => Some(Action::ActivateLastTab),
            d @ '1'..='8' => Some(Action::ActivateTab(usize::from(d as u8 - b'1'))),
            _ => None,
        },
        msg::Key::Character(c) if alt && !ctrl && c.eq_ignore_ascii_case(&'d') => {
            Some(Action::FocusOmnibox)
        }
        msg::Key::Character('f' | 'F' | 'e' | 'E') if alt && !ctrl && !shift => {
            Some(Action::AppMenu)
        }
        msg::Key::Character(c) if alt && shift && !ctrl => match c.to_ascii_lowercase() {
            't' => Some(Action::FocusTabs),
            'p' => Some(Action::Group(GroupKey::New)),
            'c' => Some(Action::Group(GroupKey::NewTab)),
            'w' => Some(Action::Group(GroupKey::Close)),
            _ => None,
        },
        msg::Key::Named(DomKey::F(3)) if !ctrl && !alt && !m.meta => {
            Some(Action::Find(FindKey::Step { forward: !shift }))
        }
        msg::Key::Named(DomKey::Tab) if ctrl => Some(Action::CycleTab { forward: !shift }),
        msg::Key::Named(DomKey::PageDown) if ctrl && shift => Some(Action::MoveTab { right: true }),
        msg::Key::Named(DomKey::PageUp) if ctrl && shift => Some(Action::MoveTab { right: false }),
        msg::Key::Named(DomKey::PageDown) if ctrl => Some(Action::CycleTab { forward: true }),
        msg::Key::Named(DomKey::PageUp) if ctrl => Some(Action::CycleTab { forward: false }),
        msg::Key::Named(DomKey::F(4)) if ctrl && !alt => Some(Action::CloseTab),
        msg::Key::Named(DomKey::Delete) if ctrl && shift && !alt => Some(Action::ClearBrowsingData),
        msg::Key::Named(DomKey::F(5)) if ctrl || shift => Some(Action::HardReload),
        msg::Key::Named(DomKey::F(5)) => Some(Action::Reload),
        msg::Key::Named(DomKey::F(6)) => Some(Action::FocusOmnibox),
        msg::Key::Named(DomKey::F(11)) => Some(Action::Fullscreen),
        msg::Key::Named(DomKey::F(12)) if !(ctrl || alt || shift) => {
            Some(Action::Tools(ToolsKey::Toggle))
        }
        msg::Key::Named(DomKey::ArrowLeft) if alt && !ctrl => Some(Action::Back),
        msg::Key::Named(DomKey::ArrowRight) if alt && !ctrl => Some(Action::Forward),
        msg::Key::Named(DomKey::Home) if alt && !ctrl => Some(Action::Home),
        _ => None,
    }
}

/// Where a key press goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Run the shell action now (reserved shortcuts, or the page does not
    /// have keyboard focus).
    Shell(Action),
    /// A shortcut the page may override: its `keydown` goes to the page
    /// first; the action runs only if the engine answers `KeyUnhandled`
    /// (the page neither canceled it nor used it for editing).
    PageFirst(Action),
    Omnibox,
    Dialog,
    /// The active tab's open `<select>` drop-down list.
    Popup,
    /// The focused find bar field.
    Find,
    Page,
}

/// Keyboard focus facts the routing depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyContext {
    pub omnibox_focused: bool,
    /// The active tab shows a JavaScript dialog.
    pub dialog_shown: bool,
    /// The active tab shows a `<select>` list (page input is blocked).
    pub popup_shown: bool,
    /// The active tab is loading (Escape stops it).
    pub loading: bool,
    /// The active tab's find bar field has keyboard focus.
    pub find_focused: bool,
    /// The window is fullscreen (F11): only leaving it stays reserved.
    pub fullscreen: bool,
}

/// Chrome's reserved shortcuts (`IsReservedCommandOrKey`, the
/// `kReservedCommandIds` of `accelerator_table.cc`): new tab/window/incognito
/// window, close tab/window, reopen closed tab, next/previous tab. Pages
/// never see these first. In fullscreen only leaving fullscreen is
/// reserved; every other shortcut goes to the page first.
pub fn reserved(action: Action, fullscreen: bool) -> bool {
    if fullscreen {
        return action == Action::Fullscreen;
    }
    matches!(
        action,
        Action::NewTab
            | Action::NewWindow
            | Action::NewIncognitoWindow
            | Action::CloseTab
            | Action::CloseWindow
            | Action::ReopenTab
            | Action::CycleTab { .. }
    )
}

/// Where shortcut `action` (bound to a key the page can receive) goes:
/// reserved ones, and every one while browser UI (omnibox, find bar, a
/// dialog, a select list or menu) has the keys, run in the shell; the rest
/// go to the page first.
pub fn shortcut_route(action: Action, ctx: KeyContext) -> Route {
    let page_has_keys =
        !(ctx.omnibox_focused || ctx.dialog_shown || ctx.popup_shown || ctx.find_focused);
    if page_has_keys && !reserved(action, ctx.fullscreen) {
        Route::PageFirst(action)
    } else {
        Route::Shell(action)
    }
}

/// A [`Route::PageFirst`] shortcut whose `keydown` went to tab `tab`'s
/// page, waiting for the engine's `KeyUnhandled`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingShortcut {
    pub tab: msg::TabId,
    pub key: msg::KeyEvent,
    pub action: Action,
    /// A busy page may answer late; after this the answer is ignored (a
    /// hung page never answers, as in Chrome, where the shortcut waits for
    /// the renderer's ack).
    pub until: std::time::Instant,
}

impl PendingShortcut {
    /// How long a page's answer is accepted.
    pub const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

    /// The action to run for `KeyUnhandled(key)` from `tab` at `now`, when
    /// it answers this shortcut.
    pub fn answer(
        &self,
        tab: msg::TabId,
        key: &msg::KeyEvent,
        now: std::time::Instant,
    ) -> Option<Action> {
        (self.tab == tab
            && self.key.key == key.key
            && self.key.modifiers == key.modifiers
            && now <= self.until)
            .then_some(self.action)
    }
}

/// The shell shortcut bound to `key` with `m`, if any: [`dom_shortcut`] plus
/// the browser keys that have no DOM key.
pub fn shortcut(key: &Key, m: Modifiers) -> Option<Action> {
    match key {
        Key::Named(NamedKey::BrowserRefresh) => Some(Action::Reload),
        Key::Named(NamedKey::BrowserHome) => Some(Action::Home),
        Key::Named(NamedKey::BrowserBack) => Some(Action::Back),
        Key::Named(NamedKey::BrowserForward) => Some(Action::Forward),
        _ => dom_key(key).and_then(|k| dom_shortcut(&k, m)),
    }
}

/// Route a key press: shortcuts first ([`shortcut_route`]; browser keys
/// without a DOM key never reach the page), then the omnibox (when
/// focused), the active tab's dialog, its select list, Escape-stops-loading,
/// else the page.
pub fn route(key: &Key, m: Modifiers, ctx: KeyContext) -> Route {
    if let Some(action) = shortcut(key, m) {
        if dom_key(key).is_none() {
            return Route::Shell(action);
        }
        return shortcut_route(action, ctx);
    }
    if ctx.omnibox_focused {
        return Route::Omnibox;
    }
    if ctx.dialog_shown {
        return Route::Dialog;
    }
    if ctx.popup_shown {
        return Route::Popup;
    }
    if ctx.find_focused {
        return Route::Find;
    }
    if ctx.loading && *key == Key::Named(NamedKey::Escape) && m == Modifiers::default() {
        return Route::Shell(Action::Stop);
    }
    Route::Page
}

const F_KEYS: [NamedKey; 24] = [
    NamedKey::F1,
    NamedKey::F2,
    NamedKey::F3,
    NamedKey::F4,
    NamedKey::F5,
    NamedKey::F6,
    NamedKey::F7,
    NamedKey::F8,
    NamedKey::F9,
    NamedKey::F10,
    NamedKey::F11,
    NamedKey::F12,
    NamedKey::F13,
    NamedKey::F14,
    NamedKey::F15,
    NamedKey::F16,
    NamedKey::F17,
    NamedKey::F18,
    NamedKey::F19,
    NamedKey::F20,
    NamedKey::F21,
    NamedKey::F22,
    NamedKey::F23,
    NamedKey::F24,
];

/// The DOM `KeyboardEvent.key` for a winit logical key; `None` for keys the
/// page model has no name for (media keys, dead keys, …).
pub fn dom_key(key: &Key) -> Option<msg::Key> {
    let named = match key {
        Key::Character(s) => return s.chars().next().map(msg::Key::Character),
        Key::Named(NamedKey::Space) => return Some(msg::Key::Character(' ')),
        Key::Named(n) => n,
        _ => return None,
    };
    Some(msg::Key::Named(match named {
        NamedKey::Enter => DomKey::Enter,
        NamedKey::Tab => DomKey::Tab,
        NamedKey::Backspace => DomKey::Backspace,
        NamedKey::Delete => DomKey::Delete,
        NamedKey::Escape => DomKey::Escape,
        NamedKey::ArrowLeft => DomKey::ArrowLeft,
        NamedKey::ArrowRight => DomKey::ArrowRight,
        NamedKey::ArrowUp => DomKey::ArrowUp,
        NamedKey::ArrowDown => DomKey::ArrowDown,
        NamedKey::Home => DomKey::Home,
        NamedKey::End => DomKey::End,
        NamedKey::PageUp => DomKey::PageUp,
        NamedKey::PageDown => DomKey::PageDown,
        NamedKey::Insert => DomKey::Insert,
        NamedKey::Shift => DomKey::Shift,
        NamedKey::Control => DomKey::Control,
        NamedKey::Alt | NamedKey::AltGraph => DomKey::Alt,
        NamedKey::Super | NamedKey::Meta => DomKey::Meta,
        NamedKey::CapsLock => DomKey::CapsLock,
        NamedKey::ContextMenu => DomKey::ContextMenu,
        NamedKey::Process => DomKey::Process,
        n => DomKey::F(F_KEYS.iter().position(|f| f == n)? as u8 + 1),
    }))
}

/// [`dom_key`], falling back to the committed text's first character for keys
/// winit cannot name (`Key::Unidentified` with text: some layouts, injected
/// input), so typing still reaches the page.
pub fn dom_key_or_text(key: &Key, text: Option<&str>) -> Option<msg::Key> {
    dom_key(key).or_else(|| {
        text.and_then(|t| t.chars().next())
            .filter(|c| !c.is_control())
            .map(msg::Key::Character)
    })
}

/// Committed characters of a key press for `InputEvent::Text`: none for
/// Ctrl combinations (AltGr = Ctrl+Alt still types) and no control chars.
pub fn text_chars(text: Option<&str>, m: Modifiers) -> impl Iterator<Item = char> + '_ {
    let typing = !(m.ctrl && !m.alt);
    text.filter(|_| typing)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
}

/// Default scroll for a key the page did not consume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scroll {
    By(f32, f32),
    Top,
    Bottom,
}

/// The scrolling default action of an unhandled key (`viewport_h` in CSS px).
pub fn scroll_for(ev: &msg::KeyEvent, viewport_h: f32) -> Option<Scroll> {
    let m = ev.modifiers;
    if m.alt || m.meta {
        return None;
    }
    // Chromium's `ScrollableArea::PageStep` truncates to whole pixels.
    let page = (viewport_h * PAGE_FRACTION).floor();
    Some(match ev.key {
        msg::Key::Named(DomKey::PageDown) => Scroll::By(0.0, page),
        msg::Key::Named(DomKey::PageUp) => Scroll::By(0.0, -page),
        msg::Key::Character(' ') if !m.ctrl => Scroll::By(0.0, if m.shift { -page } else { page }),
        msg::Key::Named(DomKey::ArrowDown) => Scroll::By(0.0, ARROW_SCROLL),
        msg::Key::Named(DomKey::ArrowUp) => Scroll::By(0.0, -ARROW_SCROLL),
        msg::Key::Named(DomKey::ArrowRight) => Scroll::By(ARROW_SCROLL, 0.0),
        msg::Key::Named(DomKey::ArrowLeft) => Scroll::By(-ARROW_SCROLL, 0.0),
        msg::Key::Named(DomKey::Home) => Scroll::Top,
        msg::Key::Named(DomKey::End) => Scroll::Bottom,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn mods(ctrl: bool, alt: bool, shift: bool) -> Modifiers {
        Modifiers {
            ctrl,
            alt,
            shift,
            meta: false,
        }
    }

    const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    #[test]
    fn shortcuts_vs_forwarded() {
        let ctx = KeyContext::default();
        let ctrl = mods(true, false, false);
        assert_eq!(route(&ch("t"), ctrl, ctx), Route::Shell(Action::NewTab));
        assert_eq!(route(&ch("W"), ctrl, ctx), Route::Shell(Action::CloseTab));
        assert_eq!(
            route(&ch("A"), mods(true, false, true), ctx),
            Route::PageFirst(Action::SearchTabs)
        );
        assert_eq!(
            route(&ch("P"), mods(false, true, true), ctx),
            Route::PageFirst(Action::Group(GroupKey::New))
        );
        assert_eq!(
            route(&ch("3"), ctrl, ctx),
            Route::PageFirst(Action::ActivateTab(2))
        );
        assert_eq!(
            route(&ch("9"), ctrl, ctx),
            Route::PageFirst(Action::ActivateLastTab)
        );
        assert_eq!(
            route(&Key::Named(NamedKey::Tab), mods(true, false, true), ctx),
            Route::Shell(Action::CycleTab { forward: false })
        );
        assert_eq!(
            route(
                &Key::Named(NamedKey::ArrowLeft),
                mods(false, true, false),
                ctx
            ),
            Route::PageFirst(Action::Back)
        );
        assert_eq!(
            route(&Key::Named(NamedKey::F5), NONE, ctx),
            Route::PageFirst(Action::Reload)
        );
        assert_eq!(
            route(&ch("d"), mods(false, true, false), ctx),
            Route::PageFirst(Action::FocusOmnibox)
        );
        // Browser keys have no DOM key: never the page's.
        assert_eq!(
            route(&Key::Named(NamedKey::BrowserBack), NONE, ctx),
            Route::Shell(Action::Back)
        );
        // Everything else reaches the page: typing, AltGr chars, plain
        // arrows, Tab, Backspace (no "back" binding).
        for (key, m) in [
            (ch("a"), NONE),
            (ch("t"), mods(true, true, false)),
            (Key::Named(NamedKey::ArrowLeft), NONE),
            (Key::Named(NamedKey::Tab), NONE),
            (Key::Named(NamedKey::Backspace), NONE),
            (Key::Named(NamedKey::Space), NONE),
            (Key::Named(NamedKey::Escape), NONE),
        ] {
            assert_eq!(route(&key, m, ctx), Route::Page, "{key:?} {m:?}");
        }
    }

    #[test]
    fn editing_keys_reach_the_page() {
        let ctx = KeyContext::default();
        let ctrl = mods(true, false, false);
        let ctrl_shift = mods(true, false, true);
        let shift = mods(false, false, true);
        let insert = Key::Named(NamedKey::Insert);
        for (key, m) in [
            (ch("a"), ctrl),
            (ch("c"), ctrl),
            (ch("v"), ctrl),
            (ch("x"), ctrl),
            (ch("z"), ctrl),
            (ch("y"), ctrl),
            (ch("Z"), ctrl_shift),
            (insert.clone(), shift),
            (insert.clone(), ctrl),
            (Key::Named(NamedKey::Backspace), ctrl),
            (Key::Named(NamedKey::Delete), NONE),
            (Key::Named(NamedKey::Home), shift),
            (Key::Named(NamedKey::End), ctrl),
            (Key::Named(NamedKey::ArrowLeft), ctrl_shift),
            (Key::Named(NamedKey::Enter), NONE),
        ] {
            assert_eq!(route(&key, m, ctx), Route::Page, "{key:?} {m:?}");
            assert!(dom_key(&key).is_some());
        }
        // No committed text for Ctrl shortcuts: Ctrl+V must not type a 'v'.
        assert_eq!(text_chars(Some("v"), ctrl).count(), 0);
    }

    #[test]
    fn popup_takes_keys_before_the_page() {
        let popup = KeyContext {
            popup_shown: true,
            loading: true,
            ..KeyContext::default()
        };
        for key in [
            Key::Named(NamedKey::Escape),
            Key::Named(NamedKey::Enter),
            Key::Named(NamedKey::ArrowDown),
            ch("b"),
        ] {
            assert_eq!(route(&key, NONE, popup), Route::Popup, "{key:?}");
        }
        assert_eq!(
            route(&Key::Named(NamedKey::Tab), mods(true, false, false), popup),
            Route::Shell(Action::CycleTab { forward: true }),
            "shortcuts still win (switching tabs dismisses the list)"
        );
        let dialog = KeyContext {
            dialog_shown: true,
            ..popup
        };
        assert_eq!(route(&ch("b"), NONE, dialog), Route::Dialog);
    }

    #[test]
    fn browser_shortcuts() {
        let ctx = KeyContext {
            omnibox_focused: true,
            ..KeyContext::default()
        };
        let ctrl = mods(true, false, false);
        let ctrl_shift = mods(true, false, true);
        let shift = mods(false, false, true);
        let alt = mods(false, true, false);
        let zoom_in = Route::Shell(Action::Zoom(ZoomStep::In));
        let zoom_out = Route::Shell(Action::Zoom(ZoomStep::Out));
        for (key, m, want) in [
            (ch("="), ctrl, zoom_in),
            (ch("+"), ctrl, zoom_in),
            (ch("+"), ctrl_shift, zoom_in),
            (ch("-"), ctrl, zoom_out),
            (ch("_"), ctrl_shift, zoom_out),
            (ch("0"), ctrl, Route::Shell(Action::Zoom(ZoomStep::Reset))),
            (ch("T"), ctrl_shift, Route::Shell(Action::ReopenTab)),
            (ch("t"), ctrl, Route::Shell(Action::NewTab)),
            (ch("R"), ctrl_shift, Route::Shell(Action::HardReload)),
            (
                Key::Named(NamedKey::F5),
                ctrl,
                Route::Shell(Action::HardReload),
            ),
            (
                Key::Named(NamedKey::F5),
                shift,
                Route::Shell(Action::HardReload),
            ),
            (Key::Named(NamedKey::Home), alt, Route::Shell(Action::Home)),
            (
                Key::Named(NamedKey::BrowserHome),
                NONE,
                Route::Shell(Action::Home),
            ),
            (
                Key::Named(NamedKey::F11),
                NONE,
                Route::Shell(Action::Fullscreen),
            ),
        ] {
            assert_eq!(route(&key, m, ctx), want, "{key:?} {m:?}");
        }
        // Plain Home, AltGr+0 and Ctrl+Alt+- stay editing/typing keys.
        assert_eq!(
            route(&Key::Named(NamedKey::Home), NONE, ctx),
            Route::Omnibox
        );
        assert_eq!(
            route(&ch("0"), mods(true, true, false), ctx),
            Route::Omnibox
        );
        assert_eq!(
            route(&ch("-"), mods(true, true, false), ctx),
            Route::Omnibox
        );
    }

    #[test]
    fn automation_keys_reach_shortcuts() {
        use crate::automation::{Command, parse};
        for (line, want) in [
            ("key Ctrl+=", Action::Zoom(ZoomStep::In)),
            ("key Ctrl+Shift+t", Action::ReopenTab),
            ("key Ctrl+f", Action::Find(FindKey::Open)),
            ("key Alt+Left", Action::Back),
            ("key F11", Action::Fullscreen),
            ("key Ctrl+h", Action::History),
            ("key Ctrl+j", Action::Downloads),
            ("key Ctrl+d", Action::Bookmark),
            ("key Ctrl+u", Action::ViewSource),
            ("key Ctrl+p", Action::Print),
        ] {
            let Ok(Command::Key(key, m)) = parse(line) else {
                panic!("{line}: not a key command");
            };
            assert_eq!(dom_shortcut(&key, m), Some(want), "{line}");
        }
        assert_eq!(
            dom_shortcut(&msg::Key::Character('t'), Modifiers::default()),
            None
        );
    }

    #[test]
    fn reserved_shortcuts_stay_with_the_browser() {
        let page = KeyContext::default();
        let ctrl = mods(true, false, false);
        let ctrl_shift = mods(true, false, true);
        // Chrome's reserved set: the page never sees them first.
        for (key, m) in [
            (ch("t"), ctrl),
            (ch("n"), ctrl),
            (ch("N"), ctrl_shift),
            (ch("w"), ctrl),
            (ch("W"), ctrl_shift),
            (ch("T"), ctrl_shift),
            (Key::Named(NamedKey::F4), ctrl),
            (Key::Named(NamedKey::Tab), ctrl),
            (Key::Named(NamedKey::Tab), ctrl_shift),
            (Key::Named(NamedKey::PageDown), ctrl),
            (Key::Named(NamedKey::PageUp), ctrl),
        ] {
            assert!(
                matches!(route(&key, m, page), Route::Shell(_)),
                "{key:?} {m:?} is reserved"
            );
        }
        // Everything else goes to the page first: Google Docs' Ctrl+S/P/F,
        // Figma's Ctrl+D, VS Code's Ctrl+P/G, …
        for (key, m, action) in [
            (ch("s"), ctrl, Action::SavePage),
            (ch("p"), ctrl, Action::Print),
            (ch("f"), ctrl, Action::Find(FindKey::Open)),
            (ch("d"), ctrl, Action::Bookmark),
            (ch("g"), ctrl, Action::Find(FindKey::Step { forward: true })),
            (ch("l"), ctrl, Action::FocusOmnibox),
            (ch("h"), ctrl, Action::History),
            (ch("="), ctrl, Action::Zoom(ZoomStep::In)),
            (
                Key::Named(NamedKey::F3),
                NONE,
                Action::Find(FindKey::Step { forward: true }),
            ),
            (Key::Named(NamedKey::F11), NONE, Action::Fullscreen),
            (
                Key::Named(NamedKey::PageDown),
                ctrl_shift,
                Action::MoveTab { right: true },
            ),
        ] {
            assert_eq!(
                route(&key, m, page),
                Route::PageFirst(action),
                "{key:?} {m:?}"
            );
        }
        // Browser UI with the keys: the shortcut runs at once.
        for ui in [
            KeyContext {
                omnibox_focused: true,
                ..page
            },
            KeyContext {
                find_focused: true,
                ..page
            },
            KeyContext {
                dialog_shown: true,
                ..page
            },
            KeyContext {
                popup_shown: true,
                ..page
            },
        ] {
            assert_eq!(route(&ch("s"), ctrl, ui), Route::Shell(Action::SavePage));
        }
        // Fullscreen: only leaving it is reserved (Chrome, crbug.com/40501396).
        let full = KeyContext {
            fullscreen: true,
            ..page
        };
        assert_eq!(
            route(&Key::Named(NamedKey::F11), NONE, full),
            Route::Shell(Action::Fullscreen)
        );
        assert_eq!(
            route(&ch("t"), ctrl, full),
            Route::PageFirst(Action::NewTab)
        );
    }

    #[test]
    fn page_answers_match_only_their_shortcut() {
        let now = std::time::Instant::now();
        let key = |c: char, ctrl: bool| msg::KeyEvent {
            key: msg::Key::Character(c),
            modifiers: Modifiers {
                ctrl,
                ..Modifiers::default()
            },
            repeat: false,
        };
        let pending = PendingShortcut {
            tab: msg::TabId(4),
            key: key('s', true),
            action: Action::SavePage,
            until: now + PendingShortcut::WAIT,
        };
        assert_eq!(
            pending.answer(msg::TabId(4), &key('s', true), now),
            Some(Action::SavePage)
        );
        assert_eq!(
            pending.answer(msg::TabId(5), &key('s', true), now),
            None,
            "other tab"
        );
        assert_eq!(
            pending.answer(msg::TabId(4), &key('s', false), now),
            None,
            "plain s"
        );
        assert_eq!(pending.answer(msg::TabId(4), &key('f', true), now), None);
        assert_eq!(
            pending.answer(
                msg::TabId(4),
                &key('s', true),
                pending.until + std::time::Duration::from_millis(1)
            ),
            None,
            "too late"
        );
    }

    #[test]
    fn window_tab_and_data_shortcuts() {
        let ctx = KeyContext {
            omnibox_focused: true,
            ..KeyContext::default()
        };
        let ctrl = mods(true, false, false);
        let ctrl_shift = mods(true, false, true);
        for (key, m, want) in [
            (ch("n"), ctrl, Action::NewWindow),
            (ch("N"), ctrl_shift, Action::NewIncognitoWindow),
            (ch("W"), ctrl_shift, Action::CloseWindow),
            (ch("w"), ctrl, Action::CloseTab),
            (Key::Named(NamedKey::F4), ctrl, Action::CloseTab),
            (ch("k"), ctrl, Action::SearchOmnibox),
            (ch("e"), ctrl, Action::SearchOmnibox),
            (
                Key::Named(NamedKey::Delete),
                ctrl_shift,
                Action::ClearBrowsingData,
            ),
            (ch("s"), ctrl, Action::SavePage),
            (
                Key::Named(NamedKey::PageDown),
                ctrl_shift,
                Action::MoveTab { right: true },
            ),
            (
                Key::Named(NamedKey::PageUp),
                ctrl_shift,
                Action::MoveTab { right: false },
            ),
            (
                Key::Named(NamedKey::PageDown),
                ctrl,
                Action::CycleTab { forward: true },
            ),
            (ch("B"), ctrl_shift, Action::ToggleBookmarksBar),
            (ch("O"), ctrl_shift, Action::BookmarkManager),
            (
                Key::Named(NamedKey::F12),
                NONE,
                Action::Tools(ToolsKey::Toggle),
            ),
            (ch("I"), ctrl_shift, Action::Tools(ToolsKey::Toggle)),
            (ch("J"), ctrl_shift, Action::Tools(ToolsKey::Console)),
            (ch("C"), ctrl_shift, Action::Tools(ToolsKey::Pick)),
        ] {
            assert_eq!(route(&key, m, ctx), Route::Shell(want), "{key:?} {m:?}");
        }
        // Editing keys keep reaching the focused field or page: Ctrl+B
        // (bold), Ctrl+Delete (word delete), Alt+F4 (the OS closes the
        // window), Ctrl+I and Ctrl+C.
        for (key, m) in [
            (ch("b"), ctrl),
            (Key::Named(NamedKey::Delete), ctrl),
            (Key::Named(NamedKey::F4), mods(false, true, false)),
            (ch("i"), ctrl),
            (ch("c"), ctrl),
        ] {
            assert_eq!(shortcut(&key, m), None, "{key:?} {m:?}");
        }
    }

    #[test]
    fn automation_keys_reach_window_shortcuts() {
        use crate::automation::{Command, parse};
        for (line, want) in [
            ("key Ctrl+n", Action::NewWindow),
            ("key Ctrl+Shift+n", Action::NewIncognitoWindow),
            ("key Ctrl+Shift+w", Action::CloseWindow),
            ("key Ctrl+F4", Action::CloseTab),
            ("key Ctrl+k", Action::SearchOmnibox),
            ("key Ctrl+e", Action::SearchOmnibox),
            ("key Ctrl+Shift+Delete", Action::ClearBrowsingData),
            ("key Ctrl+s", Action::SavePage),
            ("key Ctrl+Shift+PageDown", Action::MoveTab { right: true }),
            ("key Ctrl+Shift+PageUp", Action::MoveTab { right: false }),
            ("key Ctrl+Shift+b", Action::ToggleBookmarksBar),
            ("key Ctrl+Shift+o", Action::BookmarkManager),
            ("key F12", Action::Tools(ToolsKey::Toggle)),
            ("key Ctrl+Shift+j", Action::Tools(ToolsKey::Console)),
        ] {
            let Ok(Command::Key(key, m)) = parse(line) else {
                panic!("{line}: not a key command");
            };
            assert_eq!(dom_shortcut(&key, m), Some(want), "{line}");
        }
    }

    #[test]
    fn find_bar_keys() {
        let find = KeyContext {
            find_focused: true,
            loading: true,
            ..KeyContext::default()
        };
        let ctrl = mods(true, false, false);
        let ctrl_shift = mods(true, false, true);
        let shift = mods(false, false, true);
        for (key, m, action) in [
            (ch("f"), ctrl, FindKey::Open),
            (ch("g"), ctrl, FindKey::Step { forward: true }),
            (ch("G"), ctrl_shift, FindKey::Step { forward: false }),
            (
                Key::Named(NamedKey::F3),
                NONE,
                FindKey::Step { forward: true },
            ),
            (
                Key::Named(NamedKey::F3),
                shift,
                FindKey::Step { forward: false },
            ),
        ] {
            let action = Action::Find(action);
            assert_eq!(route(&key, m, find), Route::Shell(action), "{key:?} {m:?}");
            assert_eq!(
                route(&key, m, KeyContext::default()),
                Route::PageFirst(action),
                "bar unfocused: the page may take it"
            );
        }
        // Typing, editing, Enter and Escape (even while loading) go to the field.
        for (key, m) in [
            (ch("a"), NONE),
            (ch("a"), ctrl),
            (ch("v"), ctrl),
            (Key::Named(NamedKey::Enter), shift),
            (Key::Named(NamedKey::Escape), NONE),
            (Key::Named(NamedKey::Backspace), NONE),
        ] {
            assert_eq!(route(&key, m, find), Route::Find, "{key:?} {m:?}");
        }
        assert_eq!(
            route(&ch("t"), ctrl, find),
            Route::Shell(Action::NewTab),
            "other shortcuts still win"
        );
        let dialog = KeyContext {
            dialog_shown: true,
            ..find
        };
        assert_eq!(route(&ch("a"), NONE, dialog), Route::Dialog);
        let popup = KeyContext {
            popup_shown: true,
            ..find
        };
        assert_eq!(route(&ch("a"), NONE, popup), Route::Popup);
        assert_eq!(route(&ch("f"), mods(true, true, false), find), Route::Find);
    }

    #[test]
    fn focus_decides_the_target() {
        let omnibox = KeyContext {
            omnibox_focused: true,
            dialog_shown: true,
            popup_shown: false,
            loading: true,
            find_focused: true,
            fullscreen: false,
        };
        assert_eq!(route(&ch("a"), NONE, omnibox), Route::Omnibox);
        assert_eq!(
            route(&Key::Named(NamedKey::Escape), NONE, omnibox),
            Route::Omnibox
        );
        assert_eq!(
            route(&ch("l"), mods(true, false, false), omnibox),
            Route::Shell(Action::FocusOmnibox),
            "shortcuts work everywhere"
        );
        let dialog = KeyContext {
            omnibox_focused: false,
            ..omnibox
        };
        assert_eq!(
            route(&Key::Named(NamedKey::Enter), NONE, dialog),
            Route::Dialog
        );
        assert_eq!(
            route(&Key::Named(NamedKey::Escape), NONE, dialog),
            Route::Dialog
        );
        let loading = KeyContext {
            loading: true,
            ..KeyContext::default()
        };
        assert_eq!(
            route(&Key::Named(NamedKey::Escape), NONE, loading),
            Route::Shell(Action::Stop)
        );
        assert_eq!(
            route(
                &Key::Named(NamedKey::Escape),
                mods(false, false, true),
                loading
            ),
            Route::Page
        );
    }

    #[test]
    fn dom_keys_and_text() {
        assert_eq!(dom_key(&ch("a")), Some(msg::Key::Character('a')));
        let unidentified = Key::Unidentified(winit::keyboard::NativeKey::Windows(0x41));
        assert_eq!(dom_key(&unidentified), None);
        assert_eq!(
            dom_key_or_text(&unidentified, Some("a")),
            Some(msg::Key::Character('a'))
        );
        assert_eq!(dom_key_or_text(&unidentified, Some("\r")), None);
        assert_eq!(dom_key_or_text(&unidentified, None), None);
        assert_eq!(
            dom_key(&Key::Named(NamedKey::Space)),
            Some(msg::Key::Character(' '))
        );
        assert_eq!(
            dom_key(&Key::Named(NamedKey::PageDown)),
            Some(msg::Key::Named(DomKey::PageDown))
        );
        assert_eq!(
            dom_key(&Key::Named(NamedKey::F12)),
            Some(msg::Key::Named(DomKey::F(12)))
        );
        assert_eq!(dom_key(&Key::Named(NamedKey::MediaPlay)), None);
        assert_eq!(dom_key(&Key::Dead(Some('^'))), None);

        let typed: String = text_chars(Some("é"), NONE).collect();
        assert_eq!(typed, "é");
        assert_eq!(
            text_chars(Some("\u{3}"), mods(true, false, false)).count(),
            0
        );
        assert_eq!(
            text_chars(Some("@"), mods(true, true, false)).collect::<String>(),
            "@",
            "AltGr types"
        );
        assert_eq!(text_chars(Some("\r"), NONE).count(), 0);
        assert_eq!(text_chars(None, NONE).count(), 0);
    }

    #[test]
    fn unhandled_keys_scroll() {
        let ev = |key, modifiers| msg::KeyEvent {
            key,
            modifiers,
            repeat: false,
        };
        let pd = msg::Key::Named(DomKey::PageDown);
        assert_eq!(
            scroll_for(&ev(pd, NONE), 800.0),
            Some(Scroll::By(0.0, 700.0))
        );
        assert_eq!(
            scroll_for(
                &ev(msg::Key::Character(' '), mods(false, false, true)),
                800.0
            ),
            Some(Scroll::By(0.0, -700.0))
        );
        assert_eq!(
            scroll_for(&ev(msg::Key::Named(DomKey::End), NONE), 800.0),
            Some(Scroll::Bottom)
        );
        assert_eq!(
            scroll_for(&ev(msg::Key::Named(DomKey::ArrowLeft), NONE), 800.0),
            Some(Scroll::By(-ARROW_SCROLL, 0.0))
        );
        assert_eq!(scroll_for(&ev(msg::Key::Character('a'), NONE), 800.0), None);
        assert_eq!(scroll_for(&ev(pd, mods(false, true, false)), 800.0), None);
    }
}
