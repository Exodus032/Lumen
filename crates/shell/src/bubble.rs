//! The constraint-validation bubble (PLAN.md §9.2 "Validation bubble"),
//! window-free: what it shows and when it times out. It is hidden by
//! `ValidationMessage(None)`, after [`TIMEOUT`], on the next key/mouse input
//! to the page, on scroll, navigation and tab switch — see
//! [`crate::tabs::TabManager`]; `chrome` draws it.

use std::time::{Duration, Instant};

use lumen_common::msg::ValidationMessage;

/// How long a bubble stays without input.
pub const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub struct Bubble {
    pub message: ValidationMessage,
    shown: Instant,
}

impl Bubble {
    pub fn new(message: ValidationMessage, now: Instant) -> Bubble {
        Bubble {
            message,
            shown: now,
        }
    }

    /// When it hides on its own.
    pub fn deadline(&self) -> Instant {
        self.shown + TIMEOUT
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::Rect;

    #[test]
    fn times_out_after_five_seconds() {
        let t0 = Instant::now();
        let b = Bubble::new(
            ValidationMessage {
                anchor: Rect::new(0.0, 0.0, 10.0, 10.0),
                text: "Please fill out this field.".into(),
            },
            t0,
        );
        assert_eq!(b.deadline(), t0 + TIMEOUT);
        assert!(!b.expired(t0 + Duration::from_millis(4_999)));
        assert!(b.expired(t0 + TIMEOUT));
    }
}
