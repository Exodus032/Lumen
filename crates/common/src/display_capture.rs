//! Screen sharing (`getDisplayMedia`): what a page asks for, and what the
//! user gives it.
//!
//! A page never names what it wants to see. Script checks the request and
//! emits [`EngineEvent::DisplayCapture`]; the shell shows its picker, opens
//! what the user chose and answers with a [`Grant`]. Everything given ends
//! when its last track stops, or when the user stops it
//! ([`TrackSource::end`]).
//!
//! [`EngineEvent::DisplayCapture`]: crate::msg::EngineEvent::DisplayCapture

use std::fmt;
use std::sync::{Arc, Mutex};

use crate::tracks::TrackSource;

/// `displaySurface`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    /// A tab of this browser.
    Browser,
    Window,
    Monitor,
}

impl Surface {
    pub fn parse(s: &str) -> Option<Surface> {
        Some(match s {
            "browser" => Surface::Browser,
            "window" => Surface::Window,
            "monitor" => Surface::Monitor,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Surface::Browser => "browser",
            Surface::Window => "window",
            Surface::Monitor => "monitor",
        }
    }
}

/// What the picker offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Sound was asked for too.
    pub audio: bool,
    /// The pane shown first (`displaySurface`).
    pub prefer: Option<Surface>,
    /// Only the asking tab (`preferCurrentTab`).
    pub this_tab: bool,
    /// The asking tab is among the tabs (`selfBrowserSurface: "include"`).
    pub offer_self: bool,
    /// The user may go on with another tab (`surfaceSwitching`).
    pub switching: bool,
    /// Whole screens may come with the sound of the system.
    pub system_audio: bool,
    /// Whole screens (`monitorTypeSurfaces`).
    pub monitors: bool,
}

/// Brings what is shared to the front.
#[derive(Clone)]
pub struct Focus(pub Arc<dyn Fn() + Send + Sync>);

impl fmt::Debug for Focus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Focus")
    }
}

/// What the user gave.
#[derive(Clone, Debug)]
pub struct Grant {
    pub video: Arc<TrackSource>,
    pub audio: Option<Arc<TrackSource>>,
    pub surface: Surface,
    /// Show what is shared (a tab); the page may prefer to stay in front.
    pub focus: Option<Focus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The user cancelled.
    Denied,
    /// It could not be opened.
    Failed,
}

type Give = Box<dyn FnOnce(Result<Grant, Refusal>) + Send>;

/// Gives the answer, once. A request nobody answers is denied.
#[derive(Clone)]
pub struct Answer(Arc<Pending>);

struct Pending(Mutex<Option<Give>>);

impl Pending {
    fn give(&self, answer: Result<Grant, Refusal>) {
        let give = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(give) = give {
            give(answer);
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.give(Err(Refusal::Denied));
    }
}

impl Answer {
    pub fn new(give: impl FnOnce(Result<Grant, Refusal>) + Send + 'static) -> Answer {
        Answer(Arc::new(Pending(Mutex::new(Some(Box::new(give))))))
    }

    pub fn give(&self, answer: Result<Grant, Refusal>) {
        self.0.give(answer);
    }
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Answer")
    }
}

/// A page asks to see something.
#[derive(Clone, Debug)]
pub struct Request {
    /// The origin the user knows the page by.
    pub origin: String,
    pub options: Options,
    pub answer: Answer,
}

impl PartialEq for Request {
    fn eq(&self, other: &Request) -> bool {
        Arc::ptr_eq(&self.answer.0, &other.answer.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_nobody_answers_is_denied_once() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let ask = || {
            let seen = Arc::clone(&seen);
            Answer::new(move |a| seen.lock().unwrap().push(a.err()))
        };
        let answer = ask();
        let copy = answer.clone();
        drop(answer);
        assert!(seen.lock().unwrap().is_empty(), "someone still has it");
        drop(copy);
        let answer = ask();
        answer.give(Err(Refusal::Failed));
        answer.give(Err(Refusal::Denied));
        drop(answer);
        assert_eq!(
            *seen.lock().unwrap(),
            [Some(Refusal::Denied), Some(Refusal::Failed)]
        );
    }
}
