//! Where links, forms and `window.open` with a target go
//! ([`DocState::open`]): every navigation with a target goes through here.

use std::sync::Arc;

use lumen_common::dom::ElementData;
use lumen_common::msg::{Disposition, EngineEvent, PostData};
use lumen_common::net::{Initiator, ReferrerPolicy};
use lumen_common::script::{ScriptHost as _, Targeted};
use lumen_common::security::Sandbox;
use lumen_common::{Url, external};

use crate::group::Found;
use crate::state::DocState;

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
            Ok(Found::Context(to)) => {
                if external::is_external(&url) {
                    self.consume_activation();
                }
                self.place.navigate(to, url, post, initiator, false);
                self.place.focus(to, self.activation());
                Targeted::Context(to)
            }
            Ok(Found::Nowhere) => {
                if !noopener {
                    let named = !target.eq_ignore_ascii_case("_blank");
                    let name = if named { target.as_str() } else { "" };
                    self.new_window(Some(url), post, name, initiator, None, None);
                } else {
                    if !target.eq_ignore_ascii_case("_blank") {
                        self.next_window(&target, None);
                    }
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
        if let Found::Context(to) = found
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
            // (It may still have a window there is.)
            return match self.aim(target, None) {
                Ok(Found::Context(to)) if url.is_none() => Targeted::Context(to),
                _ => Targeted::Refused,
            };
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
            Ok(Found::Context(to)) => {
                let acted = self.activation();
                if let Some(url) = url {
                    let initiator = self.client().initiator;
                    if external::is_external(&url) {
                        self.consume_activation();
                    }
                    self.place.navigate(to, url, None, initiator, false);
                }
                self.place.focus(to, acted);
                Targeted::Context(to)
            }
            Ok(Found::Nowhere) => Targeted::Missing,
            Err(()) => Targeted::Refused,
        }
    }

    /// Navigate the context `id` for script (`replace`: in its current
    /// entry); whether this document may.
    pub(crate) fn navigate_other(&mut self, id: u32, url: Url, replace: bool) -> bool {
        if self.dismissed() {
            return true;
        }
        if let Err(why) = self.place.may_navigate(
            id,
            Some(&url),
            &self.doc.origin(),
            self.doc.sandbox(),
            self.activation(),
            self.user_activated,
        ) {
            self.console_error(why);
            return false;
        }
        let initiator = self.client().initiator;
        if external::is_external(&url) {
            self.consume_activation();
        }
        self.place.navigate(id, url, None, initiator, replace);
        true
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
