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

use std::sync::atomic::{AtomicU64, Ordering};

use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::msg::{EngineEvent, FramePoint, SessionEntry};
use lumen_common::net::Initiator;
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, NavigateEvent, NavigateResult, NavigationType, ScriptHost,
    ScrollAlignment,
};

use lumen_common::{Point, Url};

use crate::engine::Engine;
use crate::input::is_focusable;
use crate::state::{DocState, Task};

/// Going back and forth concerns the frames of a tab too: their navigations
/// make entries in its list, of the tab's document as it is. This one keeps
/// which frame showed what at which of its entries: by browsing context, the
/// entries where that changed.
#[derive(Default)]
pub(crate) struct FramePoints(Vec<(u32, Vec<(u32, FramePoint)>)>);

impl FramePoints {
    /// Entries after `index` are gone.
    fn truncate(&mut self, index: u32) {
        for (_, points) in &mut self.0 {
            points.retain(|(at, _)| *at <= index);
        }
    }

    /// `frame` went on `from` one place `to` another with the entry `index`.
    fn push(&mut self, frame: u32, index: u32, from: FramePoint, to: FramePoint) {
        self.truncate(index.saturating_sub(1));
        let known = self.0.iter().position(|(f, _)| *f == frame);
        let known = known.unwrap_or_else(|| {
            self.0.push((frame, Vec::new()));
            self.0.len() - 1
        });
        let points = &mut self.0[known].1;
        if points.is_empty() {
            points.push((0, from));
        }
        points.push((index, to));
    }

    /// The frames that show something else at entry `to` than at `from`.
    fn changes(&self, from: u32, to: u32) -> impl Iterator<Item = (u32, &FramePoint)> {
        fn at(points: &[(u32, FramePoint)], index: u32) -> Option<&FramePoint> {
            let last = points.iter().rfind(|(i, _)| *i <= index);
            last.or(points.first()).map(|(_, p)| p)
        }
        self.0.iter().filter_map(move |(frame, points)| {
            let (old, new) = (at(points, from)?, at(points, to)?);
            (!std::ptr::eq(old, new)).then_some((*frame, new))
        })
    }
}

/// Names a frame's document among the entries (the shell names the tab's).
pub(crate) fn frame_document() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 48);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl DocState {
    fn frame_point(&self) -> FramePoint {
        FramePoint {
            url: self.doc.url.clone(),
            entry: self.entry.clone(),
            initiator: match self.doc.url.scheme() {
                "file" => Initiator::LocalFile,
                "about" => ScriptHost::client(self).initiator,
                _ => Initiator::of(&self.doc.url),
            },
            srcdoc: self.srcdoc.clone(),
        }
    }

    /// `history.length` of a tab's document is that of the entry it shows: a
    /// navigation that commits nothing leaves it alone.
    fn show_history_length(&self) {
        if !self.place.is_frame() {
            self.place.set_history_length(self.entry.length);
        }
    }

    /// The current entry changed, or (`pushed`) another one follows it.
    pub(crate) fn note_entry(&mut self, pushed: bool) {
        if !self.place.is_frame() {
            if pushed {
                self.frame_points
                    .truncate(self.entry.index.saturating_sub(1));
                self.place.set_history_length(self.entry.length);
            }
            return;
        }
        self.empty = false;
        let now = self.frame_point();
        let before = self.point.replace(now.clone());
        if pushed && let Some(before) = before {
            self.place.pushed(before, now);
        }
    }

    /// Whether navigating to `url` only moves within this document.
    pub(crate) fn is_fragment_navigation(&self, url: &Url) -> bool {
        !self.error_page
            && url.fragment().is_some()
            && without_fragment(&self.doc.url) == without_fragment(url)
    }

    /// Whether the document is the one `entry` belongs to.
    pub(crate) fn shows_document(&self, entry: &SessionEntry) -> bool {
        !self.error_page && entry.document != 0 && entry.document == self.entry.document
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
        let mut url = url.clone();
        self.text_directives = crate::text_fragment::take(&mut url);
        self.target_texts = Vec::new();
        self.highlights_changed();
        let url = &url;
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
        self.note_entry(!replace && !same);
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
    /// Open what hides `node` until someone looks for it: closed
    /// `<details>` and `hidden=until-found`.
    pub(crate) fn reveal(&mut self, node: NodeId) {
        let mut inside = node;
        let above: Vec<NodeId> = self.doc.ancestors(node).collect();
        for n in std::iter::once(node).chain(above) {
            let Some(e) = self.doc.element(n) else {
                continue;
            };
            if e.attr("hidden")
                .is_some_and(|h| h.eq_ignore_ascii_case("until-found"))
            {
                self.tasks.push_back(Task::Event(
                    EventTarget::Node(n),
                    DomEvent::simple("beforematch", true, false),
                ));
                self.doc.remove_attribute(n, "hidden");
            } else if n != node
                && e.is("details")
                && !e.has_attr("open")
                && !self.doc.element(inside).is_some_and(|e| e.is("summary"))
            {
                self.doc.set_attribute(n, "open", "");
            }
            inside = n;
        }
    }

    pub(crate) fn url_fragment_point(&mut self) -> Option<Point> {
        if !self.text_directives.is_empty() {
            self.update_style();
            self.flush_layout();
            if self.find_target_texts() {
                let node = self.target_texts[0].0.node;
                return self.scroll_into_view_all(
                    node,
                    ScrollAlignment::Center,
                    ScrollAlignment::Nearest,
                );
            }
        }
        let decoded = percent_decode(self.doc.url.fragment()?);
        if let Some(node) = fragment_element(&self.doc) {
            self.reveal(node);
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
    /// A frame of this tab went on: another entry of the document here.
    pub(crate) fn frame_pushed(&mut self, frame: u32, from: FramePoint, to: FramePoint) {
        let Some(state) = self.state() else { return };
        let mut st = state.borrow_mut();
        let url = st.doc.url.clone();
        st.entry = st.entry.pushed(st.entry.state.clone());
        st.entry.nav.push(url.clone());
        let index = st.entry.index;
        st.frame_points.push(frame, index, from, to);
        st.place.set_history_length(st.entry.length);
        st.out.emit(EngineEvent::HistoryUpdate {
            url,
            replace: false,
            state: st.entry.state.clone(),
        });
    }

    /// Back/forward between entries of the tab's document that differ in
    /// what its frames show: `true` when that is all.
    fn traverse_frames(&mut self, url: &Url, entry: &SessionEntry) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let mut st = state.borrow_mut();
        let mut any = false;
        for (frame, point) in st.frame_points.changes(st.entry.index, entry.index) {
            st.place.show(frame, point);
            any = true;
        }
        if !any || *url != st.doc.url || entry.state != st.entry.state {
            return false;
        }
        st.entry = entry.clone();
        drop(st);
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        true
    }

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
            st.show_history_length();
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
        let same = state.borrow().shows_document(entry);
        if same && self.traverse_frames(url, entry) {
            return true;
        }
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
            st.show_history_length();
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
