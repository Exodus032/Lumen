//! Tab discarding policy (PLAN.md §1.4): at most [`MAX_LIVE`] live engines
//! (the active tab + the most recently used ones), and any background tab
//! hidden for longer than [`HIDDEN_TIMEOUT`] is shut down.

use std::time::{Duration, Instant};

use lumen_common::msg::TabId;

pub const MAX_LIVE: usize = 3;
pub const HIDDEN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// What the policy needs to know about one tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabActivity {
    pub id: TabId,
    /// Has a running engine.
    pub live: bool,
    /// The visible (active) tab; never discarded.
    pub visible: bool,
    /// Last time the tab was active (or opened).
    pub last_used: Instant,
    /// When the tab was last hidden (`None` while visible).
    pub hidden_since: Option<Instant>,
    /// Playing audio, using a camera or microphone, connected to a WebRTC
    /// peer, or with something the user entered: never discarded (a page would
    /// stop making sound, a call would end, a half-written text be gone).
    pub needed: bool,
    /// The tabs with this number hold on to each other (a page and the
    /// windows it opened): they stay, or go, together.
    pub family: u64,
}

/// Tabs to shut down now: expired hidden tabs first, then the least recently
/// used background tabs until at most `max_live` engines remain.
pub fn tabs_to_discard(
    tabs: &[TabActivity],
    now: Instant,
    max_live: usize,
    timeout: Duration,
) -> Vec<TabId> {
    let tabs = &together(tabs);
    let mut discard = Vec::new();
    let mut keep: Vec<&TabActivity> = Vec::new();
    for t in tabs.iter().filter(|t| t.live) {
        let expired = !t.visible
            && !t.needed
            && t.hidden_since
                .is_some_and(|h| now.saturating_duration_since(h) >= timeout);
        if expired {
            discard.push(t.id);
        } else {
            keep.push(t);
        }
    }
    if keep.len() > max_live {
        // Visible first, then audibly playing, then most recently used.
        keep.sort_by(|a, b| {
            b.visible
                .cmp(&a.visible)
                .then(b.needed.cmp(&a.needed))
                .then(b.last_used.cmp(&a.last_used))
        });
        let (stay, go) = keep.split_at(max_live.max(1));
        discard.extend(
            go.iter()
                .filter(|t| !t.visible && !t.needed)
                .filter(|t| stay.iter().all(|s| s.family != t.family))
                .map(|t| t.id),
        );
    }
    discard
}

/// The tabs as active as the most active one of their family.
fn together(tabs: &[TabActivity]) -> Vec<TabActivity> {
    let share = |t: &TabActivity| {
        let family = || tabs.iter().filter(|o| o.live && o.family == t.family);
        TabActivity {
            visible: family().any(|o| o.visible),
            needed: family().any(|o| o.needed),
            last_used: family().map(|o| o.last_used).max().unwrap_or(t.last_used),
            hidden_since: match family().any(|o| o.hidden_since.is_none()) {
                true => None,
                false => family().filter_map(|o| o.hidden_since).max(),
            },
            ..*t
        }
    };
    tabs.iter().map(share).collect()
}

/// When the next hidden-timeout discard is due, if any (`None` also when
/// the timeout is too long to represent, e.g. `Duration::MAX` = never).
pub fn next_deadline(tabs: &[TabActivity], timeout: Duration) -> Option<Instant> {
    together(tabs)
        .iter()
        .filter(|t| t.live && !t.visible && !t.needed)
        .filter_map(|t| t.hidden_since)
        .min()
        .and_then(|h| h.checked_add(timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(
        id: u64,
        live: bool,
        visible: bool,
        used_ago: u64,
        hidden_ago: Option<u64>,
        now: Instant,
    ) -> TabActivity {
        TabActivity {
            id: TabId(id),
            live,
            visible,
            last_used: now - Duration::from_secs(used_ago),
            hidden_since: hidden_ago.map(|s| now - Duration::from_secs(s)),
            needed: false,
            family: id,
        }
    }

    #[test]
    fn a_page_and_its_windows_go_together() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let mut tabs = [
            tab(1, true, false, 5000, Some(5000), now),
            tab(2, true, true, 0, None, now),
            tab(3, true, false, 1, Some(1), now),
        ];
        // The opener of the window in front stays, however long it is hidden.
        tabs[0].family = 2;
        assert_eq!(tabs_to_discard(&tabs, now, 1, HIDDEN_TIMEOUT), [TabId(3)]);
        assert_eq!(
            next_deadline(&tabs, HIDDEN_TIMEOUT),
            Some(now + HIDDEN_TIMEOUT - Duration::from_secs(1))
        );
        // Both long hidden, both go.
        tabs[1].visible = false;
        tabs[1].hidden_since = Some(now - Duration::from_secs(4000));
        tabs[2].visible = true;
        tabs[2].hidden_since = None;
        let gone = tabs_to_discard(&tabs, now, 3, HIDDEN_TIMEOUT);
        assert_eq!(gone, [TabId(1), TabId(2)]);
    }

    #[test]
    fn needed_tabs_are_never_discarded() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let mut playing = tab(1, true, false, 5000, Some(5000), now);
        playing.needed = true;
        let tabs = [
            playing,
            tab(2, true, true, 0, None, now),
            tab(3, true, false, 1, Some(1), now),
            tab(4, true, false, 2, Some(2), now),
        ];
        let d = tabs_to_discard(&tabs, now, 1, HIDDEN_TIMEOUT);
        assert!(
            !d.contains(&TabId(1)),
            "a page playing sound keeps its engine: {d:?}"
        );
        assert_eq!(d, [TabId(3), TabId(4)]);
        // … and it does not drive the hidden-timeout deadline.
        assert_eq!(
            next_deadline(&tabs, HIDDEN_TIMEOUT),
            Some(now + HIDDEN_TIMEOUT - Duration::from_secs(2))
        );
    }

    #[test]
    fn lru_cap() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let tabs = [
            tab(1, true, false, 50, Some(40), now),
            tab(2, true, true, 0, None, now),
            tab(3, true, false, 10, Some(5), now),
            tab(4, true, false, 30, Some(20), now),
            tab(5, true, false, 20, Some(15), now),
            tab(6, false, false, 1, Some(1), now),
        ];
        let d = tabs_to_discard(&tabs, now, MAX_LIVE, HIDDEN_TIMEOUT);
        assert_eq!(
            d,
            [TabId(4), TabId(1)],
            "active + 2 most recently used survive"
        );
        assert!(tabs_to_discard(&tabs[..3], now, MAX_LIVE, HIDDEN_TIMEOUT).is_empty());
    }

    #[test]
    fn visible_never_discarded_even_if_oldest() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let tabs = [
            tab(1, true, true, 5000, None, now),
            tab(2, true, false, 1, Some(1), now),
            tab(3, true, false, 2, Some(2), now),
            tab(4, true, false, 3, Some(3), now),
        ];
        assert_eq!(
            tabs_to_discard(&tabs, now, MAX_LIVE, HIDDEN_TIMEOUT),
            [TabId(4)]
        );
    }

    #[test]
    fn hidden_timeout() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let tabs = [
            tab(1, true, true, 0, None, now),
            tab(2, true, false, 700, Some(601), now),
            tab(3, true, false, 100, Some(599), now),
            tab(4, false, false, 9000, Some(9000), now),
        ];
        assert_eq!(
            tabs_to_discard(&tabs, now, MAX_LIVE, HIDDEN_TIMEOUT),
            [TabId(2)]
        );
        assert_eq!(
            next_deadline(&tabs, HIDDEN_TIMEOUT),
            Some(now - Duration::from_secs(1))
        );
        assert_eq!(
            next_deadline(&tabs[2..], HIDDEN_TIMEOUT),
            Some(now + Duration::from_secs(1))
        );
        assert_eq!(next_deadline(&tabs[..1], HIDDEN_TIMEOUT), None);
    }
}
