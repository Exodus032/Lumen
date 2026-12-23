//! Session history inside one document: fragment navigations and
//! same-document traversals (HTML "navigate to a fragment", "update document
//! for history step application"), with events, focus and scrolling in
//! Chrome's order (recorded with `target/scratch/audit/nav.html`):
//!
//! * fragment navigation: commit → `popstate` (state `null`) → focus →
//!   scroll → `hashchange` (a task);
//! * traversal: commit → `popstate` (the entry's state) → scroll restored →
//!   `hashchange`.
//!
//! The shell owns the list of entries; the document keeps a copy of the
//! current one ([`DocState::entry`]).

use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::msg::{EngineEvent, SessionEntry};
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, NavigateEvent, NavigateResult, NavigationType,
    ScrollAlignment,
};

use lumen_common::{Point, Url};

use crate::engine::Engine;
use crate::input::is_focusable;
use crate::state::{DocState, Task};

impl DocState {
    /// Whether navigating to `url` only moves within this document.
    fn is_fragment_navigation(&self, url: &Url) -> bool {
        !self.error_page
            && url.fragment().is_some()
            && without_fragment(&self.doc.url) == without_fragment(url)
    }

    /// The document URL becomes `url`: `:target`, and `hashchange` queued
    /// when only the fragment changed.
    fn commit_same_document(&mut self, url: &Url) {
        let old = std::mem::replace(&mut self.doc.url, url.clone());
        let target = fragment_element(&self.doc);
        self.doc.set_target(target);
        if old.fragment() != url.fragment() && without_fragment(&old) == without_fragment(url) {
            self.tasks
                .push_back(Task::HashChange(Box::new((old, url.clone()))));
        }
    }

    /// Commit a fragment navigation the page started and report its entry;
    /// `false` (nothing done) when `url` is another document. Navigating to
    /// the current URL keeps the entry and its state.
    pub(crate) fn commit_fragment(&mut self, url: &Url, replace: bool) -> bool {
        if !self.is_fragment_navigation(url) {
            return false;
        }
        let same = *url == self.doc.url;
        if replace && !same {
            self.entry.state = None;
        } else if !same {
            self.entry = self.entry.pushed(None);
            self.entry.nav.push(url.clone());
        }
        if replace && !same {
            self.entry.nav.replace(url.clone());
        }
        self.commit_same_document(url);
        self.out.emit(EngineEvent::HistoryUpdate {
            url: url.clone(),
            replace: replace || same,
            state: self.entry.state.clone(),
        });
        true
    }

    /// Scroll position for the document URL's fragment (scrolling the inner
    /// scroll containers around its target): the target's first box, the
    /// document start for `#` and `#top` without such an element.
    pub(crate) fn url_fragment_point(&mut self) -> Option<Point> {
        let decoded = percent_decode(self.doc.url.fragment()?);
        if let Some(node) = fragment_element(&self.doc) {
            return self.scroll_into_view_all(
                node,
                ScrollAlignment::Start,
                ScrollAlignment::Nearest,
            );
        }
        (decoded.is_empty() || decoded.eq_ignore_ascii_case("top")).then_some(Point::ZERO)
    }
}

impl Engine {
    /// The user follows a link to `url` in this tab: `true` when that was a
    /// fragment navigation (done here).
    pub(crate) fn follow_fragment(&mut self, url: &Url, source: Option<NodeId>) -> bool {
        let fragment = self
            .state()
            .is_some_and(|s| s.borrow().is_fragment_navigation(url));
        let nav = NavigateEvent {
            source,
            user_initiated: true,
            ..NavigateEvent::new(NavigationType::Push, url, fragment)
        };
        if self.navigate_event(&nav) == NavigateResult::Stop {
            return true;
        }
        let committed = self
            .state()
            .is_some_and(|s| s.borrow_mut().commit_fragment(url, false));
        if committed {
            self.with_script(|ctx| ctx.navigated(NavigationType::Push));
            self.fragment_navigated();
        }
        committed
    }

    /// The `navigate` event of a page that uses the Navigation API.
    pub(crate) fn navigate_event(&mut self, nav: &NavigateEvent<'_>) -> NavigateResult {
        self.with_script(|ctx| ctx.navigate_event(nav))
            .unwrap_or_default()
    }

    /// The shell navigates to `url` as the new entry `entry`: `true` when
    /// that was a fragment navigation (done here).
    pub(crate) fn navigate_fragment(&mut self, url: &Url, entry: &SessionEntry) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        if !state.borrow().is_fragment_navigation(url) {
            return false;
        }
        // (The shell has committed it: nothing can stop it.)
        self.navigate_event(&NavigateEvent {
            user_initiated: true,
            cancelable: false,
            ..NavigateEvent::new(NavigationType::Push, url, true)
        });
        let manual = {
            let mut st = state.borrow_mut();
            // Another entry of this document.
            st.entry = SessionEntry {
                document: st.entry.document,
                manual_scroll: st.entry.manual_scroll,
                ..entry.clone()
            };
            st.commit_same_document(url);
            let (document, origin) = (st.entry.document, st.doc.origin());
            st.entry.nav.show(url.clone(), document, origin);
            st.entry.manual_scroll
        };
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        if manual {
            self.emit(EngineEvent::ScrollRestoration(true));
        }
        self.with_script(|ctx| ctx.navigated(NavigationType::Push));
        self.fragment_navigated();
        true
    }

    /// Back/forward onto `entry` with URL `url`: `true` when it belongs to
    /// the current document (done here).
    pub(crate) fn traverse(&mut self, url: &Url, entry: &SessionEntry) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let same = {
            let st = state.borrow();
            !st.error_page && entry.document != 0 && entry.document == st.entry.document
        };
        let answer = self.navigate_event(&NavigateEvent {
            user_initiated: true,
            cancelable: false,
            entry: entry.nav.current().map(|e| e.id),
            ..NavigateEvent::new(NavigationType::Traverse, url, same)
        });
        if !same {
            return false;
        }
        let first = {
            let mut st = state.borrow_mut();
            st.entry = entry.clone();
            st.commit_same_document(url);
            !entry.manual_scroll && !std::mem::replace(&mut st.scroll_restored, true)
        };
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        self.with_script(|ctx| ctx.navigated(NavigationType::Traverse));
        self.dispatch(EventTarget::Window, popstate(true));
        if answer == NavigateResult::KeepScroll {
            return true;
        }
        if !entry.manual_scroll {
            self.scroll_document_to(entry.scroll);
        }
        if first {
            // Until a scroll offset has been restored in the document, the
            // fragment still wins over it (Chrome's
            // `did_restore_from_history`).
            self.show_fragment();
        }
        true
    }

    /// After a fragment navigation was committed.
    fn fragment_navigated(&mut self) {
        self.dispatch(EventTarget::Window, popstate(false));
        self.show_fragment();
        self.pdf_open_fragment();
    }

    /// Move focus and scroll to the URL's fragment target.
    pub(crate) fn show_fragment(&mut self) {
        self.focus_fragment();
        let Some(state) = self.state() else { return };
        let point = state.borrow_mut().url_fragment_point();
        if let Some(point) = point {
            self.scroll_document_to(point);
        }
    }

    /// Focus goes to the fragment's target when it is focusable, else away;
    /// Tab continues from there either way.
    pub(crate) fn focus_fragment(&mut self) {
        let Some(state) = self.state() else { return };
        let (target, focus, ring) = {
            let st = state.borrow();
            let Some(target) = fragment_element(&st.doc) else {
                return;
            };
            let focus = st
                .doc
                .element(target)
                .is_some_and(is_focusable)
                .then_some(target);
            let ring = match st.doc.focused() {
                Some(old) => st
                    .doc
                    .element_state(old)
                    .contains(ElementState::FOCUS_VISIBLE),
                None => !st.doc.pointer_focus,
            };
            (target, focus, ring)
        };
        self.move_focus(focus, ring);
        state.borrow_mut().doc.focus_start = Some(target);
    }

    /// Bring the newly focused `element` into view, as Chrome does for
    /// focus moved by the keyboard.
    pub(crate) fn scroll_to_focus(&mut self, element: NodeId) {
        let Some(state) = self.state() else { return };
        let align = ScrollAlignment::CenterIfNeeded;
        let point = state
            .borrow_mut()
            .scroll_into_view_all(element, align, align);
        if let Some(point) = point
            && point != self.scroll
        {
            self.emit(EngineEvent::ScrollTo(point));
        }
    }

    /// Scroll the document to `point` (clamped) and tell the shell, also
    /// when the engine is there already: the shell may have moved on.
    pub(crate) fn scroll_document_to(&mut self, point: Point) {
        let Some(state) = self.state() else { return };
        let max = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            st.layout.document_size
        };
        let p = Point::new(
            point
                .x
                .clamp(0.0, (max.width - self.viewport.width).max(0.0)),
            point
                .y
                .clamp(0.0, (max.height - self.viewport.height).max(0.0)),
        );
        self.move_document_scroll(p);
        self.emit(EngineEvent::ScrollTo(p));
    }
}

fn popstate(traversal: bool) -> DomEvent {
    DomEvent {
        detail: EventDetail::PopState { traversal },
        ..DomEvent::simple("popstate", false, false)
    }
}

/// The element named by the document URL's fragment (`id`, then `<a name>`).
pub(crate) fn fragment_element(doc: &Document) -> Option<NodeId> {
    let raw = doc.url.fragment()?;
    let decoded = percent_decode(raw);
    [decoded.as_str(), raw]
        .into_iter()
        .filter(|n| !n.is_empty())
        .find_map(|name| {
            doc.element_by_id(name).or_else(|| {
                doc.elements_by_tag("a")
                    .find(|&id| doc.element(id).and_then(|el| el.attr("name")) == Some(name))
            })
        })
}

pub(crate) fn without_fragment(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    url
}

/// `%XX` decoding (invalid escapes kept literally), then lossy UTF-8.
fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&lumen_common::net::percent_decode(s.as_bytes())).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%zz"), "%zz");
    }
}
