//! Groups of tabs: a name and a color over tabs that stand side by side, which
//! can be folded away together. A child module of `tabs`.
//!
//! The tabs of a group are always next to each other, pinned tabs are in none,
//! a group without tabs is gone, and the tab in front is never folded away.

use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use lumen_common::Url;
use lumen_common::msg::{EngineCommand, TabId, WindowPlace};

use super::{OpenMode, Tab, TabManager};
use crate::discard::Live;
use crate::omnibox::NEW_TAB_URL;
use crate::settings::{SavedGroup, SavedSession, SavedTab};

/// The same in whatever window the group is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupId(u32);

impl GroupId {
    pub fn fresh() -> GroupId {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        GroupId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// The theme has the colors (`Theme::groups`, in this order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupColor {
    #[default]
    Grey,
    Blue,
    Red,
    Orange,
    Green,
    Pink,
    Purple,
    Cyan,
}

impl GroupColor {
    pub const ALL: [GroupColor; 8] = [
        GroupColor::Grey,
        GroupColor::Blue,
        GroupColor::Red,
        GroupColor::Orange,
        GroupColor::Green,
        GroupColor::Pink,
        GroupColor::Purple,
        GroupColor::Cyan,
    ];

    pub fn label(self) -> &'static str {
        match self {
            GroupColor::Grey => "Grey",
            GroupColor::Blue => "Blue",
            GroupColor::Red => "Red",
            GroupColor::Orange => "Orange",
            GroupColor::Green => "Green",
            GroupColor::Pink => "Pink",
            GroupColor::Purple => "Purple",
            GroupColor::Cyan => "Cyan",
        }
    }

    pub fn parse(s: &str) -> Option<GroupColor> {
        let named = |c: &GroupColor| c.label().eq_ignore_ascii_case(s);
        GroupColor::ALL.into_iter().find(named)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    /// What the user calls it; may be empty.
    pub name: String,
    pub color: GroupColor,
    pub folded: bool,
}

/// A group on its way to another window: with its tabs, and which of them was
/// in front.
#[derive(Debug)]
pub struct Moving {
    pub group: Group,
    pub tabs: Vec<Tab>,
    pub front: Option<TabId>,
}

impl Tab {
    pub fn group(&self) -> Option<GroupId> {
        self.group
    }
}

impl TabManager {
    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    fn group_mut(&mut self, id: GroupId) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    /// The groups and where their tabs are, in the order of the strip.
    pub fn groups(&self) -> Vec<(&Group, Range<usize>)> {
        let mut found: Vec<(&Group, Range<usize>)> = Vec::new();
        for (i, t) in self.tabs.iter().enumerate() {
            let Some(id) = t.group else { continue };
            match found.last_mut() {
                Some((g, range)) if g.id == id => range.end = i + 1,
                _ => found.extend(self.group(id).map(|g| (g, i..i + 1))),
            }
        }
        found
    }

    pub fn group_range(&self, id: GroupId) -> Range<usize> {
        let of = |t: &Tab| t.group == Some(id);
        let start = self.tabs.iter().position(of).unwrap_or(0);
        let n = self.tabs[start..].iter().take_while(|t| of(t)).count();
        start..start + n
    }

    /// What to call a group: its name, else its tabs.
    pub fn group_label(&self, id: GroupId) -> String {
        match self.group(id) {
            Some(g) if !g.name.trim().is_empty() => g.name.clone(),
            _ => {
                let range = self.group_range(id);
                let first = self.tabs.get(range.start).map_or("", Tab::display_title);
                match range.len() {
                    0 | 1 => first.to_owned(),
                    n => format!("{first} and {} more", n - 1),
                }
            }
        }
    }

    /// Whether tab `idx` is folded away.
    pub fn is_folded(&self, idx: usize) -> bool {
        let group = self.tabs.get(idx).and_then(|t| t.group);
        group
            .and_then(|id| self.group(id))
            .is_some_and(|g| g.folded)
    }

    /// The group both neighbours of a tab at `idx` are in.
    pub(super) fn group_around(&self, idx: usize) -> Option<GroupId> {
        let before = self.tabs.get(idx.checked_sub(1)?)?.group?;
        let after = self.tabs.get(idx)?.group?;
        (before == after).then_some(before)
    }

    /// Where a tab opened by tab `at` for itself goes: into its group.
    pub(super) fn end_of_group(&self, at: usize) -> Option<usize> {
        let id = self.tabs.get(at)?.group?;
        Some(self.group_range(id).end)
    }

    /// Tab `idx`, next to a tab of the group or inside it, belongs to it.
    pub(super) fn join(&mut self, idx: usize, id: Option<GroupId>) {
        let Some(id) = id.filter(|_| !self.tabs[idx].pinned) else {
            return;
        };
        let of = |i: Option<usize>| {
            i.and_then(|i| self.tabs.get(i))
                .is_some_and(|t| t.group == Some(id))
        };
        if of(idx.checked_sub(1)) || of(Some(idx + 1)) {
            self.tabs[idx].group = Some(id);
        }
    }

    /// Groups without tabs are gone.
    pub(super) fn drop_empty_groups(&mut self) {
        let tabs = &self.tabs;
        self.groups
            .retain(|g| tabs.iter().any(|t| t.group == Some(g.id)));
    }

    /// A group that comes back, or the one it still is; its id here.
    pub(super) fn bring_group(&mut self, group: Group) -> GroupId {
        let id = group.id;
        if self.group(id).is_none() {
            self.groups.push(group);
        }
        id
    }

    /// Tab `from` to where it is the `to`th, in `group` if that is next to it.
    fn replace(&mut self, from: usize, to: usize, group: Option<GroupId>) {
        let active = self.tabs[self.active].id;
        let mut tab = self.tabs.remove(from);
        tab.group = None;
        self.tabs.insert(to, tab);
        self.active = self.tabs.iter().position(|t| t.id == active).unwrap_or(0);
        self.join(to, group);
        self.drop_empty_groups();
    }

    fn next_color(&self) -> GroupColor {
        // (Grey is for who wants none.)
        let all = GroupColor::ALL.into_iter().skip(1);
        let used = |c: GroupColor| self.groups.iter().filter(|g| g.color == c).count();
        all.min_by_key(|&c| used(c)).unwrap_or_default()
    }

    /// A new group with tab `idx`.
    pub fn new_group(&mut self, idx: usize) -> Option<GroupId> {
        let id = self.tabs.get(idx)?.id;
        self.pin(idx, false);
        self.ungroup_tab(self.index_of(id)?);
        let color = self.next_color();
        let group = Group {
            id: GroupId::fresh(),
            name: String::new(),
            color,
            folded: false,
        };
        let at = self.index_of(id)?;
        self.tabs[at].group = Some(group.id);
        self.groups.push(group);
        self.groups.last().map(|g| g.id)
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Tab `idx` becomes the last one of group `id`.
    pub fn add_to_group(&mut self, idx: usize, id: GroupId) {
        let Some(tab) = self.tabs.get(idx).filter(|t| t.group != Some(id)) else {
            return;
        };
        let (tab, range) = (tab.id, self.group_range(id));
        if range.is_empty() {
            return;
        }
        self.pin(idx, false);
        let idx = self.index_of(tab).unwrap_or(idx);
        let end = self.group_range(id).end;
        self.replace(idx, if idx < end { end - 1 } else { end }, Some(id));
        self.show_front();
    }

    /// Tab `idx` leaves its group, and stands behind it.
    pub fn ungroup_tab(&mut self, idx: usize) {
        if let Some(end) = self.end_of_group(idx) {
            self.replace(idx, end - 1, None);
        }
    }

    /// Group `id` is no more; its tabs stay.
    pub fn ungroup(&mut self, id: GroupId) {
        for t in self.tabs.iter_mut().filter(|t| t.group == Some(id)) {
            t.group = None;
        }
        self.drop_empty_groups();
    }

    pub fn set_group(&mut self, id: GroupId, name: &str, color: GroupColor) {
        if let Some(g) = self.group_mut(id) {
            name.clone_into(&mut g.name);
            g.color = color;
        }
    }

    /// Fold group `id` away, or show its tabs again. The tab in front goes to
    /// the next one outside, or a new one.
    pub fn fold(&mut self, id: GroupId, folded: bool, now: Instant) {
        if self.group(id).is_none_or(|g| g.folded == folded) {
            return;
        }
        let range = self.group_range(id);
        if folded && range.contains(&self.active) {
            let shown = |i: &usize| !range.contains(i) && !self.is_folded(*i);
            let next = (range.end..self.tabs.len()).find(shown);
            let next = next.or_else(|| (0..range.start).rev().find(shown));
            match next {
                Some(next) => self.activate(next, now),
                None => {
                    let url = Url::parse(NEW_TAB_URL).expect("static URL");
                    self.open_tab(url, OpenMode::Foreground, None, now);
                }
            }
        }
        if let Some(g) = self.group_mut(id) {
            g.folded = folded;
        }
        for t in self.tabs.iter_mut().filter(|t| t.group == Some(id)) {
            t.folded_since = folded.then_some(now);
        }
    }

    /// The group of the tab in front is not folded.
    pub(super) fn show_front(&mut self) {
        let Some(id) = self.active().and_then(|t| t.group) else {
            return;
        };
        if self.group(id).is_some_and(|g| g.folded) {
            if let Some(g) = self.group_mut(id) {
                g.folded = false;
            }
            for t in self.tabs.iter_mut().filter(|t| t.group == Some(id)) {
                t.folded_since = None;
            }
        }
    }

    /// Who is in front when the tab that was at `idx` is gone: the next one
    /// that is not folded away, else the one before.
    pub(super) fn neighbour(&self, idx: usize) -> usize {
        let mut after = idx..self.tabs.len();
        let next = after.find(|&i| !self.is_folded(i));
        let next = next.or_else(|| (0..idx).rev().find(|&i| !self.is_folded(i)));
        next.unwrap_or(idx.min(self.tabs.len().saturating_sub(1)))
    }

    /// The `n`th tab that is not folded away.
    pub fn shown_tab(&self, n: usize) -> Option<usize> {
        let mut shown = (0..self.tabs.len()).filter(|&i| !self.is_folded(i));
        shown.nth(n)
    }

    pub fn last_shown_tab(&self) -> Option<usize> {
        (0..self.tabs.len()).rev().find(|&i| !self.is_folded(i))
    }

    /// Ctrl+Shift+PageUp/PageDown: tab `idx` one step to the side. At the edge
    /// of a group the step is into it or out of it; a folded one is stepped
    /// over. Whether anything changed.
    pub fn step_tab(&mut self, idx: usize, right: bool) -> bool {
        let Some(tab) = self.tabs.get(idx) else {
            return false;
        };
        let (own, pinned) = (tab.group, tab.pinned);
        let next = if right {
            Some(idx + 1).filter(|&i| i < self.tabs.len())
        } else {
            idx.checked_sub(1)
        };
        let there = next.and_then(|i| self.tabs[i].group);
        if own.is_some() && there != own {
            self.tabs[idx].group = None;
            self.drop_empty_groups();
            return true;
        }
        let Some(next) = next.filter(|&i| self.tabs[i].pinned == pinned) else {
            return false;
        };
        match there {
            Some(id) if own.is_none() => {
                let range = self.group_range(id);
                if self.group(id).is_some_and(|g| g.folded) {
                    let to = if right { range.end - 1 } else { range.start };
                    self.replace(idx, to, None);
                } else {
                    self.tabs[idx].group = Some(id);
                }
            }
            _ => self.replace(idx, next, own),
        }
        true
    }

    /// Dragging: tab `from` becomes the `to`th one, in `group` (next to it) or
    /// none. Whether anything changed.
    pub fn move_tab(&mut self, from: usize, to: usize, group: Option<GroupId>) -> bool {
        let Some(tab) = self.tabs.get(from) else {
            return false;
        };
        let (own, pins) = (tab.group, self.pins());
        let (to, group) = match tab.pinned {
            true => (to.min(pins - 1), None),
            false => (to.clamp(pins, self.tabs.len() - 1), group),
        };
        if from == to && own == group {
            return false;
        }
        self.replace(from, to, group);
        // (Never between two tabs of a group it is not in.)
        if self.tabs[to].group.is_none() {
            let before = to.checked_sub(1).and_then(|i| self.tabs[i].group);
            let after = self.tabs.get(to + 1).and_then(|t| t.group);
            if before.is_some() && before == after {
                self.tabs[to].group = before;
            }
        }
        true
    }

    /// The `to`th place, as counted without group `id`, moved out of the other
    /// groups and the pinned tabs.
    fn place_for(&self, id: GroupId, to: usize) -> usize {
        let range = self.group_range(id);
        let others: Vec<&Tab> = (self.tabs[..range.start].iter())
            .chain(&self.tabs[range.end..])
            .collect();
        let mut to = to.clamp(self.pins(), others.len());
        while to > 0
            && to < others.len()
            && others[to].group.is_some()
            && others[to].group == others[to - 1].group
        {
            to += 1;
        }
        to
    }

    /// Group `id` goes to the `to`th place among the other tabs. Whether
    /// anything moved.
    pub fn move_group(&mut self, id: GroupId, to: usize) -> bool {
        let range = self.group_range(id);
        let to = self.place_for(id, to);
        if range.is_empty() || to == range.start {
            return false;
        }
        let active = self.tabs[self.active].id;
        let tabs: Vec<Tab> = self.tabs.drain(range).collect();
        self.tabs.splice(to..to, tabs);
        self.active = self.index_of(active).unwrap_or(0);
        true
    }

    /// The same by the keyboard: one tab or group to the side.
    pub fn step_group(&mut self, id: GroupId, right: bool) -> bool {
        let range = self.group_range(id);
        let beside = if right {
            self.tabs.get(range.end)
        } else {
            range.start.checked_sub(1).map(|i| &self.tabs[i])
        };
        let Some(beside) = beside.filter(|t| !t.pinned) else {
            return false;
        };
        let n = beside.group.map_or(1, |g| self.group_range(g).len());
        let to = if right {
            range.start + n
        } else {
            range.start - n
        };
        self.move_group(id, to)
    }

    /// Take group `id` out of this window, engines and all. The window may be
    /// left without tabs: then it closes.
    pub fn take_group(&mut self, id: GroupId, now: Instant) -> Option<Moving> {
        let range = self.group_range(id);
        let group = self.group(id)?.clone();
        let front = range.contains(&self.active).then(|| {
            self.hide(self.active, now);
            self.tabs[self.active].id
        });
        let active = self.tabs[self.active].id;
        let start = range.start;
        let mut tabs: Vec<Tab> = self.tabs.drain(range).collect();
        for t in &mut tabs {
            t.closing = None;
            t.let_go = false;
        }
        self.drop_empty_groups();
        if self.tabs.is_empty() {
            self.active = 0;
        } else if front.is_some() {
            self.active = self.neighbour(start);
            self.show_front();
            self.show(self.active, now);
        } else {
            self.active = self.index_of(active).unwrap_or(0);
        }
        Some(Moving { group, tabs, front })
    }

    /// Put a group from another window to the `to`th place, or the end; the
    /// tab that was in front is again.
    pub fn adopt_group(&mut self, moving: Moving, to: Option<usize>, now: Instant) {
        let Moving { group, tabs, front } = moving;
        let first = tabs.first().map(|t| t.id);
        let id = self.bring_group(group);
        let mut to = to
            .unwrap_or(self.tabs.len())
            .clamp(self.pins(), self.tabs.len());
        while self.group_around(to).is_some() {
            to += 1;
        }
        let active = self.active().map(|t| t.id);
        let place = self.place;
        let tabs = tabs.into_iter().map(|mut tab| {
            tab.group = Some(id);
            tab.hidden_since.get_or_insert(now);
            tab.sent_focus = None;
            if place != WindowPlace::default() {
                tab.send(EngineCommand::SetWindowPlace(place));
            }
            tab
        });
        self.tabs.splice(to..to, tabs);
        self.active = active.and_then(|a| self.index_of(a)).unwrap_or(0);
        let wanted = front.or(active.is_none().then_some(first).flatten());
        if let Some(idx) = wanted.and_then(|t| self.index_of(t)) {
            self.activate(idx, now);
        }
    }

    /// What is open, as it is written down.
    pub fn saved(&self) -> SavedSession {
        let groups = self.groups();
        let mut tabs: Vec<SavedTab> = self.tabs.iter().map(Tab::saved).collect();
        for (n, (_, range)) in groups.iter().enumerate() {
            for tab in &mut tabs[range.clone()] {
                tab.group = Some(n);
            }
        }
        let saved = groups.iter().map(|(g, _)| SavedGroup {
            name: g.name.clone(),
            color: g.color,
            folded: g.folded,
        });
        SavedSession {
            tabs,
            active: self.active,
            groups: saved.collect(),
        }
    }

    /// Group the `tabs` as they were written down: each with the number of its
    /// group in `saved`.
    pub(super) fn group_again(&mut self, saved: &[SavedGroup], tabs: &[(TabId, usize)]) {
        let now = Instant::now();
        let ids: Vec<GroupId> = saved
            .iter()
            .map(|g| {
                self.bring_group(Group {
                    id: GroupId::fresh(),
                    name: g.name.clone(),
                    color: g.color,
                    folded: g.folded,
                })
            })
            .collect();
        let mut done: Vec<GroupId> = Vec::new();
        for idx in 0..self.tabs.len() {
            let t = &self.tabs[idx];
            let Some(&(_, n)) = tabs.iter().find(|(id, _)| *id == t.id) else {
                continue;
            };
            let Some(&id) = ids.get(n).filter(|_| !t.pinned) else {
                continue;
            };
            // (Somebody edited the file: only tabs side by side.)
            let goes_on = idx > 0 && self.tabs[idx - 1].group == Some(id);
            if goes_on || !done.contains(&id) {
                done.push(id);
                self.tabs[idx].group = Some(id);
                self.tabs[idx].folded_since = saved[n].folded.then_some(now);
            }
        }
        self.drop_empty_groups();
        self.show_front();
    }

    /// Open a new tab at the end of group `id`.
    pub fn open_in_group(&mut self, id: GroupId, now: Instant) {
        let range = self.group_range(id);
        if range.is_empty() {
            return;
        }
        let url = Url::parse(NEW_TAB_URL).expect("static URL");
        let live = std::mem::replace(&mut self.live, Live::AtMost(0));
        let idx = self.open_tab(url, OpenMode::Background, Some(range.end), now);
        self.live = live;
        self.join(idx, Some(id));
        self.activate(idx, now);
    }
}
