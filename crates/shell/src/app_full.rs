//! Full screen for an element of a page (`requestFullscreen()`): the page
//! gets the whole screen, without tabs and toolbar, until it or the user
//! (Escape, F11, another tab) ends it.

use lumen_common::msg::{EngineCommand, TabId};
use winit::event::WindowEvent;

use super::App;

const HOW_OUT: &str = "Press Esc to exit full screen";

/// Which page has the screen.
pub(super) struct PageFull {
    tab: TabId,
    /// The window was full screen before (F11), and stays so.
    before: bool,
}

impl App {
    /// The page has the screen for itself.
    pub(super) fn page_full(&self) -> bool {
        self.page_full.is_some()
    }

    /// A page wants the screen, or no longer.
    pub(super) fn ask_page_full(&mut self, tab: TabId, wanted: bool) {
        let shown = self.tabs.active().is_some_and(|t| t.id() == tab);
        if !wanted {
            if self.page_full.as_ref().is_some_and(|f| f.tab == tab) {
                self.end_page_full();
            } else {
                self.tabs.send_to(tab, EngineCommand::Fullscreen(false));
            }
            return;
        }
        if !shown || self.dialog_layout().is_some() {
            self.tabs.send_to(tab, EngineCommand::Fullscreen(false));
            return;
        }
        if self.page_full.is_none() {
            let before = self.fullscreen;
            self.page_full = Some(PageFull { tab, before });
            if !before {
                self.toggle_fullscreen();
            }
            self.fit_page();
            self.show_message(HOW_OUT);
        }
        self.tabs.send_to(tab, EngineCommand::Fullscreen(true));
    }

    /// The tabs and the toolbar come back (nothing if they are there).
    pub(super) fn end_page_full(&mut self) {
        let Some(full) = self.page_full.take() else {
            return;
        };
        if self.fullscreen && !full.before {
            self.toggle_fullscreen();
        }
        self.message.take_if(|(said, _)| said == HOW_OUT);
        self.fit_page();
        self.tabs
            .send_to(full.tab, EngineCommand::Fullscreen(false));
    }

    /// End it when the user sees another tab or left full screen.
    pub(super) fn check_page_full(&mut self) {
        let Some(full) = &self.page_full else {
            return;
        };
        let shown = self.tabs.active().is_some_and(|t| t.id() == full.tab);
        if !shown || !self.fullscreen {
            self.end_page_full();
        }
    }

    /// The page's new size, before it hears of the change.
    fn fit_page(&mut self) {
        let Some(size) = self.gfx.as_ref().map(|g| g.window.inner_size()) else {
            return;
        };
        self.window_event(WindowEvent::Resized(size));
        self.viewport_sent_at = None;
        self.send_viewport(std::time::Instant::now());
    }
}
