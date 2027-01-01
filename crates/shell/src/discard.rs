//! Tab discarding policy (PLAN.md §1.4): hidden tabs stay live as long as
//! they need little enough memory together ([`Live::Memory`]), or, if the
//! user says so, up to a number of them and for a time.

use std::time::{Duration, Instant};

use lumen_common::msg::TabId;

/// So many stay whatever they need, the visible one included.
pub const FEWEST: usize = 3;
/// Hidden ones at most.
pub const MOST_HIDDEN: usize = 12;

/// How many tabs stay live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    AtMost(usize),
    /// What memory allows.
    Memory,
}

/// The policy at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// Live tabs, the visible one included.
    pub most: usize,
    /// Bytes the hidden ones may take together.
    pub budget: u64,
    /// Hidden for longer: gone (`Duration::MAX`: never).
    pub timeout: Duration,
}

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
    /// Since when the group it is in is folded away: nobody misses it for a
    /// while.
    pub folded_since: Option<Instant>,
    /// The tabs with this number hold on to each other (a page and the
    /// windows it opened): they stay, or go, together.
    pub family: u64,
    /// What it takes.
    pub bytes: u64,
}

/// So long a folded tab stays (somebody may have folded the wrong group).
pub const FOLDED: Duration = Duration::from_secs(60);

/// When a hidden tab has been so for too long (`None` also when that is too
/// long to represent, e.g. `Duration::MAX` = never).
fn end(t: &TabActivity, timeout: Duration) -> Option<Instant> {
    let hidden = t.hidden_since?;
    let folded = t.folded_since.map(|f| f.max(hidden) + FOLDED);
    folded.into_iter().chain(hidden.checked_add(timeout)).min()
}

/// Tabs to shut down now: expired hidden tabs first, then the least recently
/// used background tabs until at most `most` engines remain, then the oldest
/// and largest ones until the rest is within the budget.
pub fn tabs_to_discard(tabs: &[TabActivity], now: Instant, rules: &Rules) -> Vec<TabId> {
    let tabs = &together(tabs);
    let mut discard = Vec::new();
    let mut keep: Vec<&TabActivity> = Vec::new();
    for t in tabs.iter().filter(|t| t.live) {
        let expired =
            !t.visible && !t.needed && end(t, rules.timeout).is_some_and(|end| now >= end);
        if expired {
            discard.push(t.id);
        } else {
            keep.push(t);
        }
    }
    // Visible first, then those that are needed, then most recently used.
    keep.sort_by(|a, b| {
        b.visible
            .cmp(&a.visible)
            .then(b.needed.cmp(&a.needed))
            .then(b.last_used.cmp(&a.last_used))
    });
    let go = keep.split_off(rules.most.max(1).min(keep.len()));
    // Whether it may go when `stay` stay.
    let may_go = |t: &TabActivity, stay: &[&TabActivity]| {
        !t.visible && !t.needed && stay.iter().all(|s| s.family != t.family)
    };
    let (go, stays): (Vec<&TabActivity>, Vec<_>) = go.into_iter().partition(|t| may_go(t, &keep));
    discard.extend(go.iter().map(|t| t.id));
    keep.extend(stays);

    let mut hidden: u64 = keep.iter().filter(|t| !t.visible).map(|t| t.bytes).sum();
    while hidden > rules.budget && keep.len() > FEWEST {
        // Its bytes, and for how long nobody missed it.
        let weight = |t: &TabActivity| {
            let unused = now.saturating_duration_since(t.last_used).as_secs() + 60;
            u128::from(t.bytes) * u128::from(unused)
        };
        let (stay, others) = keep.split_at(FEWEST);
        let candidates = others.iter().filter(|t| may_go(t, stay));
        let Some(family) = candidates.max_by_key(|t| weight(t)).map(|t| t.family) else {
            break;
        };
        keep.retain(|t| {
            let goes = t.family == family;
            if goes {
                hidden -= t.bytes;
                discard.push(t.id);
            }
            !goes
        });
    }
    discard
}

/// The background tabs nobody used for longest (one, and those it holds on
/// to), and when one of them was.
pub fn longest_unused(tabs: &[TabActivity]) -> Option<(Instant, Vec<TabId>)> {
    let tabs = together(tabs);
    let spare = tabs.iter().filter(|t| t.live && !t.visible && !t.needed);
    let oldest = spare.min_by_key(|t| t.last_used)?;
    let family = tabs.iter().filter(|t| t.live && t.family == oldest.family);
    Some((oldest.last_used, family.map(|t| t.id).collect()))
}

/// The tabs as active as the most active one of their family.
fn together(tabs: &[TabActivity]) -> Vec<TabActivity> {
    let share = |t: &TabActivity| {
        let family = || tabs.iter().filter(|o| o.live && o.family == t.family);
        TabActivity {
            visible: family().any(|o| o.visible),
            needed: family().any(|o| o.needed),
            last_used: family().map(|o| o.last_used).max().unwrap_or(t.last_used),
            folded_since: match family().any(|o| o.folded_since.is_none()) {
                true => None,
                false => family().filter_map(|o| o.folded_since).max(),
            },
            hidden_since: match family().any(|o| o.hidden_since.is_none()) {
                true => None,
                false => family().filter_map(|o| o.hidden_since).max(),
            },
            ..*t
        }
    };
    tabs.iter().map(share).collect()
}

/// When the next hidden tab has to go, if any.
pub fn next_deadline(tabs: &[TabActivity], timeout: Duration) -> Option<Instant> {
    together(tabs)
        .iter()
        .filter(|t| t.live && !t.visible && !t.needed)
        .filter_map(|t| end(t, timeout))
        .min()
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
            folded_since: None,
            family: id,
            bytes: 0,
        }
    }

    const MAX_LIVE: usize = 3;
    const HIDDEN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

    fn tabs_to_discard(
        tabs: &[TabActivity],
        now: Instant,
        most: usize,
        timeout: Duration,
    ) -> Vec<TabId> {
        let budget = u64::MAX;
        let rules = Rules {
            most,
            budget,
            timeout,
        };
        super::tabs_to_discard(tabs, now, &rules)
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
    fn the_longest_unused_family_goes_first() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let mut tabs = [
            tab(1, true, true, 0, None, now),
            tab(2, true, false, 900, Some(900), now),
            tab(3, true, false, 500, Some(500), now),
            tab(4, true, false, 400, Some(400), now),
            tab(5, false, false, 5000, Some(5000), now),
            tab(6, true, false, 5000, Some(5000), now),
        ];
        tabs[5].needed = true;
        let ids = |tabs: &[TabActivity]| longest_unused(tabs).map(|(_, ids)| ids);
        assert_eq!(ids(&tabs), Some(vec![TabId(2)]));
        // A page as recent as the window it opened.
        tabs[1].family = 4;
        assert_eq!(ids(&tabs), Some(vec![TabId(3)]));
        tabs[2].live = false;
        assert_eq!(ids(&tabs), Some(vec![TabId(2), TabId(4)]));
        assert_eq!(ids(&tabs[..1]), None);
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

    #[test]
    fn hidden_tabs_stay_within_the_budget() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let sized = |id, ago, bytes| TabActivity {
            bytes,
            ..tab(id, true, id == 1, ago, (id != 1).then_some(ago), now)
        };
        let discard = |tabs: &[TabActivity], budget| {
            let rules = Rules {
                most: 1 + MOST_HIDDEN,
                budget,
                timeout: Duration::MAX,
            };
            super::tabs_to_discard(tabs, now, &rules)
        };
        let tabs = [
            sized(1, 0, 900),
            sized(2, 10, 300),
            sized(3, 20, 50),
            sized(4, 3000, 50),
            sized(5, 3600, 200),
            sized(6, 30, 100),
        ];
        // The visible one does not count.
        assert_eq!(discard(&tabs, 700), []);
        // Old and large ones go first, the last two used never.
        assert_eq!(discard(&tabs, 699), [TabId(5)]);
        assert_eq!(discard(&tabs, 499), [TabId(5), TabId(4)]);
        assert_eq!(discard(&tabs, 0), [TabId(5), TabId(4), TabId(6)]);
        // What the user needs stays, and counts.
        let mut needed = tabs;
        needed[4].needed = true;
        assert_eq!(discard(&needed, 699), [TabId(4)]);
        // A page and its window go together.
        let mut pair = tabs;
        pair[3].family = 5;
        pair[4].family = 5;
        assert_eq!(discard(&pair, 699), [TabId(4), TabId(5)]);
        let many: Vec<_> = (1..=20).map(|id| sized(id, id * 10, 1)).collect();
        let gone: Vec<_> = (14..=20).map(TabId).collect();
        assert_eq!(discard(&many, 700), gone);
    }
}
