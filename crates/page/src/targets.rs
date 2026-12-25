//! Where links, forms and `window.open` with a target go: the tree of a tab's
//! browsing contexts, who may navigate whom (Blink's `Frame::CanNavigate`),
//! and [`DocState::open`], which every navigation with a target goes
//! through.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::dom::ElementData;
use lumen_common::msg::{Disposition, EngineCommand, EngineEvent, FramePoint, LoadKind, PostData};
use lumen_common::net::{Initiator, ReferrerPolicy};
use lumen_common::script::{PostedMessage, ScriptHost as _, Targeted};
use lumen_common::security::Sandbox;
use lumen_common::web_storage::SessionStorage;
use lumen_common::{Origin, Url, external, site};

use crate::engine::{Outbox, Waker};
use crate::state::DocState;

/// One browsing context: the tab's own or a frame's.
struct Node {
    id: u32,
    /// Names it in the tab's history: the engine that takes over with a
    /// document of another site takes this over too.
    key: u32,
    parent: Option<u32>,
    name: String,
    url: Url,
    origin: Origin,
    /// Reaches its engine.
    engine: Waker,
}

/// The browsing contexts of one tab, shared by their engines. Parents come
/// before their children.
struct Tree {
    nodes: Mutex<Vec<Node>>,
    next: AtomicU32,
    /// Entries in the tab's history (`history.length`).
    length: AtomicU32,
    /// Navigations of the tab itself are the shell's business.
    tab: Outbox,
    session_storage: Mutex<SessionStorage>,
}

impl Tree {
    fn lock(&self) -> MutexGuard<'_, Vec<Node>> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An engine's place in its tab's [`Tree`].
#[derive(Clone)]
pub(crate) struct Place {
    tree: Arc<Tree>,
    id: u32,
}

/// What a target means in some document.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Found {
    Here,
    Frame(u32),
    /// `_blank`, or nothing has this name.
    Nowhere,
}

fn blank() -> Url {
    Url::parse("about:blank").expect("valid URL")
}

impl Place {
    /// Of a tab's own engine.
    pub fn of_tab(tab: Outbox, engine: Waker) -> Place {
        Place {
            id: 0,
            tree: Arc::new(Tree {
                nodes: Mutex::new(vec![Node {
                    id: 0,
                    key: 0,
                    parent: None,
                    name: String::new(),
                    url: blank(),
                    origin: Origin::new_opaque(),
                    engine,
                }]),
                next: AtomicU32::new(1),
                length: AtomicU32::new(1),
                tab,
                session_storage: Mutex::default(),
            }),
        }
    }

    /// Of a new frame `name` in this place's document.
    pub fn of_frame(&self, name: &str, origin: Origin, engine: Waker) -> Place {
        let id = self.tree.next.fetch_add(1, Ordering::Relaxed);
        self.tree.lock().push(Node {
            id,
            key: id,
            parent: Some(self.id),
            name: name.to_owned(),
            url: blank(),
            origin,
            engine,
        });
        Place {
            tree: Arc::clone(&self.tree),
            id,
        }
    }

    fn update(&self, change: impl FnOnce(&mut Node)) {
        if let Some(node) = self.tree.lock().iter_mut().find(|n| n.id == self.id) {
            change(node);
        }
    }

    pub fn name(&self) -> String {
        let nodes = self.tree.lock();
        nodes
            .iter()
            .find(|n| n.id == self.id)
            .map_or_else(String::new, |n| n.name.clone())
    }

    /// Deliver `message` of a document of `origin` here to the context `to`.
    pub fn post(&self, to: u32, message: PostedMessage, origin: &Origin, target: &str) {
        let origin = origin.ascii_serialization();
        let target = match target {
            "" | "/" => origin.clone(),
            target => target.to_owned(),
        };
        if let Some(node) = self.tree.lock().iter().find(|n| n.id == to) {
            node.engine.send(EngineCommand::ContextMessage {
                message,
                origin,
                from: self.id,
                target,
            });
        }
    }

    pub fn set_name(&self, name: &str) {
        self.update(|n| name.clone_into(&mut n.name));
    }

    /// It shows a document at `url` of `origin` now. `fresh`: another site in
    /// a tab nobody opened does not learn its `window.name`.
    pub fn set_document(&self, url: &Url, origin: &Origin, fresh: bool) {
        self.update(|n| {
            if fresh && n.id == 0 && n.origin.is_tuple() && !site::same_site(&n.origin, origin) {
                n.name.clear();
            }
            n.url = url.clone();
            n.origin = origin.clone();
        });
    }

    /// The engine ends.
    pub fn leave(&self) {
        self.tree.lock().retain(|n| n.id != self.id);
    }

    fn send(&self, to: u32, command: EngineCommand) {
        if let Some(node) = self.tree.lock().iter().find(|n| n.id == to) {
            node.engine.send(command);
        }
    }

    /// The tab's `sessionStorage`, whichever document it is for.
    pub fn session_storage(&self) -> SessionStorage {
        let storage = &self.tree.session_storage;
        storage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_session_storage(&self, storage: SessionStorage) {
        let own = &self.tree.session_storage;
        *own.lock().unwrap_or_else(PoisonError::into_inner) = storage;
    }

    pub fn history_length(&self) -> u32 {
        self.tree.length.load(Ordering::Relaxed)
    }

    pub fn set_history_length(&self, length: u32) {
        self.tree.length.store(length, Ordering::Relaxed);
    }

    /// This frame's next navigation makes a history entry.
    pub fn push_next(&self) {
        self.send(self.id, EngineCommand::PushEntry);
    }

    /// This frame went on `from` one place `to` another.
    pub fn pushed(&self, from: FramePoint, to: FramePoint) {
        let (from, to) = (Box::new(from), Box::new(to));
        let frame = self.key();
        self.send(0, EngineCommand::FramePushed { frame, from, to });
    }

    pub fn key(&self) -> u32 {
        let nodes = self.tree.lock();
        nodes
            .iter()
            .find(|n| n.id == self.id)
            .map_or(self.id, |n| n.key)
    }

    pub fn take_key(&self, key: u32) {
        self.update(|n| n.key = key);
    }

    /// Have the frame `key` show `point` again.
    pub fn show(&self, key: u32, point: &FramePoint) {
        let id = self
            .tree
            .lock()
            .iter()
            .rfind(|n| n.key == key)
            .map(|n| n.id);
        let Some(id) = id else { return };
        self.send(id, EngineCommand::SetSessionEntry(point.entry.clone()));
        let initiator = match point.url.scheme() {
            "file" => Initiator::LocalFile,
            _ => Initiator::of(&point.url),
        };
        self.send(
            id,
            EngineCommand::Navigate {
                url: point.url.clone(),
                kind: LoadKind::Traverse,
                post: None,
                initiator,
            },
        );
    }

    pub fn is_frame(&self) -> bool {
        self.id != 0
    }

    /// The chain from `id` to the tab's own node, both included.
    fn line(nodes: &[Node], id: u32) -> impl Iterator<Item = &Node> {
        let find = move |id: u32| nodes.iter().find(|n| n.id == id);
        std::iter::successors(find(id), move |n| find(n.parent?))
    }

    /// Frames between this one and the tab's own document.
    pub fn depth(&self) -> usize {
        Place::line(&self.tree.lock(), self.id)
            .count()
            .saturating_sub(1)
    }

    /// HTML "rules for choosing a navigable": this context, its descendants,
    /// then the whole tab.
    fn find(&self, target: &str) -> Found {
        let nodes = self.tree.lock();
        let here = |id: u32| {
            if id == self.id {
                Found::Here
            } else {
                Found::Frame(id)
            }
        };
        let is = |keyword: &str| target.eq_ignore_ascii_case(keyword);
        if target.is_empty() || is("_self") {
            return Found::Here;
        }
        if is("_blank") {
            return Found::Nowhere;
        }
        if is("_parent") {
            return here(
                Place::line(&nodes, self.id)
                    .nth(1)
                    .map_or(self.id, |n| n.id),
            );
        }
        if is("_top") {
            return here(0);
        }
        let named = |n: &&Node| n.name == target;
        let below = |n: &&Node| Place::line(&nodes, n.id).any(|a| a.id == self.id);
        nodes
            .iter()
            .filter(named)
            .find(below)
            .or_else(|| nodes.iter().find(named))
            .map_or(Found::Nowhere, |n| here(n.id))
    }

    /// Whether a document of `origin` here, restricted by `sandbox`, may
    /// navigate the context `to` to `url`; the error is for the console.
    /// `active`: the user is clicking right now, `touched`: ever did.
    fn may_navigate(
        &self,
        to: u32,
        url: Option<&Url>,
        origin: &Origin,
        sandbox: Sandbox,
        active: bool,
        touched: bool,
    ) -> Result<(), String> {
        let nodes = self.tree.lock();
        let Some(target) = nodes.iter().find(|n| n.id == to) else {
            return Err(String::new());
        };
        let refuse = |why: &str| {
            let own = nodes.iter().find(|n| n.id == self.id);
            Err(format!(
                "Unsafe attempt to initiate navigation for frame with URL '{}' from frame with URL '{}'. {why}",
                target.url,
                own.map_or("", |n| n.url.as_str())
            ))
        };
        let top = to == 0;
        // (Any `sandbox` restricts navigation to the frame's own subtree.)
        if sandbox != Sandbox::NONE {
            // (Chromium's console says nothing about opaque origins.)
            let refuse = |why: &str| {
                if sandbox.contains(Sandbox::ORIGIN) {
                    Err(String::new())
                } else {
                    refuse(why)
                }
            };
            if top {
                if sandbox.contains(Sandbox::TOP_NAVIGATION | Sandbox::TOP_NAVIGATION_BY_USER) {
                    return refuse(
                        "The frame attempting navigation of the top-level window is sandboxed, but the flag of 'allow-top-navigation' or 'allow-top-navigation-by-user-activation' is not set.",
                    );
                }
                if sandbox.contains(Sandbox::TOP_NAVIGATION) && !active {
                    return refuse(
                        "The frame attempting navigation of the top-level window is sandboxed with the 'allow-top-navigation-by-user-activation' flag, but has no user activation (aka gesture). See https://www.chromestatus.com/feature/5629582019395584.",
                    );
                }
                return Ok(());
            }
            if !Place::line(&nodes, to).any(|n| n.id == self.id) {
                return refuse(
                    "The frame attempting navigation is sandboxed, and is therefore disallowed from navigating its ancestors.",
                );
            }
        }
        // Whoever could script an ancestor of the target could do it anyway.
        if Place::line(&nodes, to).any(|n| n.origin == *origin || n.id == self.id) {
            return Ok(());
        }
        if !top {
            return refuse(
                "The frame attempting navigation is neither same-origin with the target, nor is it the target's parent or opener.",
            );
        }
        let same_site = url.is_some_and(|url| {
            url.domain().is_some()
                && url.scheme() == target.url.scheme()
                && site::same_site(&url.origin(), &target.origin)
        });
        if touched || same_site {
            return Ok(());
        }
        refuse(
            "The frame attempting navigation is targeting its top-level window, but is neither same-origin with its target nor has it received a user gesture. See https://www.chromestatus.com/feature/5851021045661696.",
        )
    }

    /// Have the context `to` load `url`.
    fn navigate(&self, to: u32, url: Url, post: Option<Arc<PostData>>, initiator: Initiator) {
        // (A `javascript:` URL replaces nothing: it runs in the document
        // there, if the initiator may.)
        if to == 0 && url.scheme() != "javascript" {
            self.tree.tab.emit(EngineEvent::OpenUrl {
                url,
                disposition: Disposition::CurrentTab,
                post,
                initiator,
            });
            return;
        }
        if let Some(node) = self.tree.lock().iter().find(|n| n.id == to) {
            node.engine.send(EngineCommand::Navigate {
                url,
                kind: LoadKind::Normal,
                post,
                initiator,
            });
        }
    }
}

/// Whether an element's `rel` keeps the window it opens at `target` from
/// knowing its opener.
pub(crate) fn opens_alone(rel: Option<&str>, target: &str) -> bool {
    let has = |word: &str| {
        let mut words = rel.unwrap_or_default().split_ascii_whitespace();
        words.any(|t| t.eq_ignore_ascii_case(word))
    };
    has("noopener")
        || has("noreferrer")
        || (target.eq_ignore_ascii_case("_blank") && !has("opener"))
}

/// The referrer policy an element that navigates has of its own.
pub(crate) fn own_referrer_policy(el: &ElementData) -> Option<ReferrerPolicy> {
    let named = |t: &str| t.eq_ignore_ascii_case("noreferrer");
    if el
        .attr("rel")
        .is_some_and(|rel| rel.split_ascii_whitespace().any(named))
    {
        return Some(ReferrerPolicy::NoReferrer);
    }
    ReferrerPolicy::parse(el.attr("referrerpolicy")?)
}

/// A navigation some element or script asks for.
pub(crate) struct Opening {
    pub url: Url,
    pub post: Option<Arc<PostData>>,
    pub target: String,
    /// The new window does not know who opened it.
    pub noopener: bool,
    pub initiator: Initiator,
}

impl DocState {
    /// The target the element's own attribute (`own`) or the document's
    /// `<base>` names.
    pub(crate) fn target_of(&self, own: Option<&str>) -> String {
        own.map(str::to_owned)
            .or_else(|| {
                self.doc
                    .elements_by_tag("base")
                    .find_map(|b| self.doc.element(b)?.attr("target").map(str::to_owned))
            })
            .unwrap_or_default()
    }

    /// `target` is this document's own browsing context.
    pub(crate) fn targets_itself(&self, target: &str) -> bool {
        self.place.find(target) == Found::Here
    }

    /// Follow `opening` in the context its target names; what became of it.
    pub(crate) fn open(&mut self, opening: Opening) -> Targeted {
        if self.dismissed() {
            return Targeted::Refused;
        }
        if self.awaits_frame(&opening.target) {
            self.early_openings.push(opening);
            return Targeted::Frame;
        }
        self.follow(opening)
    }

    /// `target` names a frame of this document that has no engine yet: the
    /// parser or a script just made it.
    fn awaits_frame(&self, target: &str) -> bool {
        self.place.find(target) == Found::Nowhere
            && !target.eq_ignore_ascii_case("_blank")
            && ["iframe", "frame"].into_iter().any(|tag| {
                self.doc.elements_by_tag(tag).any(|f| {
                    let name = self.doc.element(f).and_then(|e| e.attr("name"));
                    name == Some(target) && self.doc.is_connected(f)
                })
            })
    }

    /// The new frames have their engines now: what waited for them follows.
    pub(crate) fn follow_early(&mut self) {
        for opening in std::mem::take(&mut self.early_openings) {
            self.follow(opening);
        }
    }

    fn follow(&mut self, opening: Opening) -> Targeted {
        let Opening {
            url,
            post,
            target,
            noopener,
            initiator,
        } = opening;
        match self.aim(&target, Some(&url)) {
            Ok(Found::Here) => {
                self.emit(EngineEvent::OpenUrl {
                    url,
                    disposition: Disposition::CurrentTab,
                    post,
                    initiator,
                });
                Targeted::Here
            }
            Ok(Found::Frame(to)) => {
                if external::is_external(&url) {
                    self.consume_activation();
                } else if self.user_activated && to != 0 {
                    self.place.send(to, EngineCommand::PushEntry);
                }
                self.place.navigate(to, url, post, initiator);
                Targeted::Frame
            }
            Ok(Found::Nowhere) => {
                let named = !target.eq_ignore_ascii_case("_blank");
                if let Some(&handle) = self.popups.get(&target).filter(|_| named) {
                    self.emit(EngineEvent::NavigatePopup {
                        handle,
                        url,
                        post,
                        initiator,
                    });
                    return Targeted::Popup(handle);
                }
                if !noopener {
                    self.emit(EngineEvent::OpenPopup {
                        url,
                        handle: lumen_common::msg::next_popup_handle(),
                        name: if named { target } else { String::new() },
                        post,
                        initiator,
                    });
                } else {
                    self.emit(EngineEvent::OpenUrl {
                        url,
                        disposition: Disposition::NewForegroundTab,
                        post,
                        initiator,
                    });
                }
                Targeted::Missing
            }
            Err(()) => Targeted::Refused,
        }
    }

    /// Find `target` for a navigation to `url`; refused ones say so on the
    /// console.
    fn aim(&mut self, target: &str, url: Option<&Url>) -> Result<Found, ()> {
        let found = self.place.find(target);
        if let Found::Frame(to) = found
            && let Err(why) = self.place.may_navigate(
                to,
                url,
                &self.doc.origin(),
                self.doc.sandbox(),
                self.activation(),
                self.user_activated,
            )
        {
            if !why.is_empty() {
                self.console_error(why);
            }
            return Err(());
        }
        Ok(found)
    }

    /// `ScriptHost::navigate_target`: like [`Self::open`], but a window that
    /// does not exist is the caller's to make.
    pub(crate) fn navigate_named(&mut self, url: Option<Url>, target: &str) -> Targeted {
        if self.dismissed() {
            return Targeted::Refused;
        }
        if self.awaits_frame(target) {
            if let Some(url) = url {
                let initiator = self.client().initiator;
                self.early_openings.push(Opening {
                    url,
                    post: None,
                    target: target.to_owned(),
                    noopener: false,
                    initiator,
                });
            }
            return Targeted::Frame;
        }
        match self.aim(target, url.as_ref()) {
            Ok(Found::Here) => Targeted::Here,
            Ok(Found::Frame(to)) => {
                if let Some(url) = url {
                    let initiator = self.client().initiator;
                    if external::is_external(&url) {
                        self.consume_activation();
                    }
                    self.place.navigate(to, url, None, initiator);
                }
                Targeted::Frame
            }
            Ok(Found::Nowhere) => match self.popups.get(target).copied() {
                Some(handle) => {
                    if let Some(url) = url {
                        let initiator = self.client().initiator;
                        self.emit(EngineEvent::NavigatePopup {
                            handle,
                            url,
                            post: None,
                            initiator,
                        });
                    }
                    Targeted::Popup(handle)
                }
                None => Targeted::Missing,
            },
            Err(()) => Targeted::Refused,
        }
    }

    pub(crate) fn console_error(&self, text: String) {
        if text.is_empty() {
            return;
        }
        self.out
            .emit(EngineEvent::Console(lumen_common::msg::ConsoleMessage {
                level: lumen_common::msg::ConsoleLevel::Error,
                text,
                source: None,
            }));
    }

    /// `event` opens a new tab for this document: what its sandbox makes of
    /// it (`None`: nothing).
    pub(crate) fn sandboxed_popup(&self, event: EngineEvent) -> Option<EngineEvent> {
        let sandbox = self.doc.sandbox();
        if sandbox == Sandbox::NONE {
            return Some(event);
        }
        let (url, post, initiator) = match event {
            EngineEvent::OpenUrl {
                url,
                post,
                initiator,
                ..
            }
            | EngineEvent::OpenPopup {
                url,
                post,
                initiator,
                ..
            } => (url, post, initiator),
            other => return Some(other),
        };
        if sandbox.contains(Sandbox::POPUPS) {
            self.console_error(format!(
                "Blocked opening '{url}' in a new window because the request was made in a sandboxed frame whose 'allow-popups' permission is not set."
            ));
            return None;
        }
        let disposition = Disposition::NewForegroundTab;
        Some(if sandbox.contains(Sandbox::POPUPS_INHERIT) {
            EngineEvent::OpenSandboxed {
                url,
                disposition,
                post,
                initiator,
                sandbox,
            }
        } else {
            EngineEvent::OpenUrl {
                url,
                disposition,
                post,
                initiator,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use lumen_common::msg::{EventSink, TabId};

    use super::*;

    struct Nobody;

    impl EventSink for Nobody {
        fn send(&self, _: TabId, _: EngineEvent) {}
    }

    fn origin(s: &str) -> Origin {
        Url::parse(s).unwrap().origin()
    }

    fn waker() -> Waker {
        Waker::new(mpsc::channel().0, None)
    }

    fn frame(parent: &Place, name: &str, url: &str) -> Place {
        let place = parent.of_frame(name, Origin::new_opaque(), waker());
        place.set_document(&Url::parse(url).unwrap(), &origin(url), true);
        place
    }

    fn tab(url: &str) -> Place {
        let place = Place::of_tab(Outbox::new(Arc::new(Nobody), TabId(1)), waker());
        place.set_document(&Url::parse(url).unwrap(), &origin(url), true);
        place
    }

    #[test]
    fn names_are_looked_up_below_first() {
        let top = tab("https://a.test/");
        let left = frame(&top, "left", "https://b.test/");
        let twin = frame(&top, "deep", "https://b.test/");
        let deep = frame(&left, "deep", "https://b.test/");
        assert_eq!(left.find("deep"), Found::Frame(deep.id), "its own first");
        assert_eq!(top.find("deep"), Found::Frame(twin.id));
        assert_eq!(deep.find("left"), Found::Frame(left.id));
        assert_eq!(left.find("left"), Found::Here);
        assert_eq!(deep.find("_PARENT"), Found::Frame(left.id));
        assert_eq!(deep.find("_top"), Found::Frame(0));
        assert_eq!(top.find("_top"), Found::Here);
        assert_eq!(top.find("_parent"), Found::Here);
        assert_eq!(top.find("Left"), Found::Nowhere, "names have case");
        assert_eq!(deep.depth(), 2);
        deep.set_name("other");
        assert_eq!(top.find("other"), Found::Frame(deep.id));
        deep.leave();
        assert_eq!(top.find("other"), Found::Nowhere);
    }

    #[test]
    fn who_may_navigate_whom() {
        let top = tab("https://a.test/");
        let left = frame(&top, "left", "https://b.test/");
        let right = frame(&top, "right", "https://c.test/");
        let deep = frame(&right, "deep", "https://b.test/x");
        let to = Url::parse("https://elsewhere.test/").unwrap();
        let may = |from: &Place, target: u32, sandbox, active, touched| {
            let own = from
                .tree
                .lock()
                .iter()
                .find(|n| n.id == from.id)
                .unwrap()
                .origin
                .clone();
            from.may_navigate(target, Some(&to), &own, sandbox, active, touched)
                .is_ok()
        };
        let free = Sandbox::NONE;
        assert!(may(&top, deep.id, free, false, false), "every descendant");
        assert!(may(&left, deep.id, free, false, false), "own origin");
        assert!(!may(&left, right.id, free, true, true));
        assert!(!may(&deep, right.id, free, true, true), "a foreign parent");
        assert!(
            !may(&left, 0, free, false, false),
            "frame busting needs the user"
        );
        assert!(may(&left, 0, free, false, true));
        let own_top = Url::parse("https://www.a.test/").unwrap();
        assert!(
            left.may_navigate(
                0,
                Some(&own_top),
                &origin("https://b.test/"),
                free,
                false,
                false
            )
            .is_ok(),
            "within the tab's site"
        );
        let sandbox = Sandbox::parse;
        assert!(!may(&left, 0, sandbox("allow-scripts"), true, true));
        assert!(may(&left, 0, sandbox("allow-top-navigation"), false, false));
        let by_user = sandbox("allow-top-navigation-by-user-activation");
        assert!(!may(&left, 0, by_user, false, true) && may(&left, 0, by_user, true, true));
        assert!(!may(
            &left,
            deep.id,
            sandbox("allow-same-origin"),
            true,
            true
        ));
        assert!(may(&right, deep.id, sandbox(""), false, false));
    }
}
