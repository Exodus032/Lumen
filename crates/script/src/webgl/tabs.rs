//! What the WebGL contexts of one tab share, in whichever of its realms and
//! threads (frames, workers) they are: a memory budget and the number of
//! live contexts.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use lumen_common::msg::TabId;

/// Live contexts per tab: one more loses the oldest (Chrome's limit).
const MAX_LIVE: usize = 16;

/// Memory of the textures, renderbuffers and buffers of a tab's contexts;
/// more reports `OUT_OF_MEMORY`.
const MAX_BYTES: u64 = 1 << 30;

/// The tabs with contexts, by id.
#[derive(Default)]
pub(crate) struct Tabs {
    tabs: Mutex<HashMap<TabId, Weak<Tab>>>,
    /// The workers no tab owns (shared and service workers) together.
    tabless: Arc<Tab>,
}

impl Tabs {
    pub fn get(&self, id: Option<TabId>) -> Arc<Tab> {
        let Some(id) = id else {
            return self.tabless.clone();
        };
        let mut tabs = lock(&self.tabs);
        if let Some(tab) = tabs.get(&id).and_then(Weak::upgrade) {
            return tab;
        }
        tabs.retain(|_, tab| tab.strong_count() > 0);
        let tab = Arc::<Tab>::default();
        tabs.insert(id, Arc::downgrade(&tab));
        tab
    }

    /// The tab if it has contexts.
    pub fn find(&self, id: TabId) -> Option<Arc<Tab>> {
        lock(&self.tabs).get(&id)?.upgrade()
    }

    /// A document is gone.
    pub fn leave(&self, realm: u64) {
        let tabs: Vec<_> = lock(&self.tabs)
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for tab in tabs {
            tab.watch.leave(realm);
        }
    }
}

#[derive(Default)]
pub(crate) struct Tab {
    /// The contexts, oldest first.
    members: Mutex<Vec<Member>>,
    /// What decides how often they draw.
    pub watch: super::pace::Watch,
    /// One of its contexts asked too much of the graphics card: the tab goes
    /// on without it.
    left_card: AtomicBool,
}

struct Member {
    id: u64,
    /// Lost, but its realm has yet to drop it.
    evicted: bool,
    /// Memory it holds, or has claimed before allocating it.
    bytes: u64,
    /// Tells the context's realm that it is lost.
    notify: Box<dyn Fn() + Send>,
}

/// A context's place in its tab; dropping it returns its memory.
pub(crate) struct Share {
    tab: Arc<Tab>,
    id: u64,
}

impl Tab {
    pub fn may_use_card(&self) -> bool {
        !self.left_card.load(Ordering::Relaxed)
    }

    pub fn leave_card(&self) {
        self.left_card.store(true, Ordering::Relaxed);
    }

    /// Add a context, losing the oldest one when there are too many.
    /// `notify` runs once this one is lost. Returns whether one was lost.
    pub fn join(self: &Arc<Tab>, notify: impl Fn() + Send + 'static) -> (Share, bool) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut members = lock(&self.members);
        let full = members.iter().filter(|m| !m.evicted).count() >= MAX_LIVE;
        if full && let Some(oldest) = members.iter_mut().find(|m| !m.evicted) {
            oldest.evicted = true;
            (oldest.notify)();
        }
        members.push(Member {
            id,
            evicted: false,
            bytes: 0,
            notify: Box::new(notify),
        });
        let share = Share {
            tab: self.clone(),
            id,
        };
        (share, full)
    }
}

impl Share {
    pub fn evicted(&self) -> bool {
        lock(&self.tab.members)
            .iter()
            .any(|m| m.id == self.id && m.evicted)
    }

    /// Record that the context holds `bytes`.
    pub fn set(&self, bytes: u64) {
        if let Some(m) = lock(&self.tab.members).iter_mut().find(|m| m.id == self.id) {
            m.bytes = bytes;
        }
    }

    /// The same if the tab's contexts stay within the budget with it.
    pub fn claim(&self, bytes: u64) -> bool {
        let mut members = lock(&self.tab.members);
        let others = members.iter().filter(|m| m.id != self.id).map(|m| m.bytes);
        let total = others.fold(bytes, u64::saturating_add);
        if total > MAX_BYTES {
            return false;
        }
        if let Some(m) = members.iter_mut().find(|m| m.id == self.id) {
            m.bytes = bytes;
        }
        true
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        lock(&self.tab.members).retain(|m| m.id != self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Memory a context may still allocate (`GlContext::room`).
/// It claims before allocating: a context of another thread may be at it at
/// the same time.
pub(crate) struct Room {
    share: Arc<Share>,
    /// What the context holds, with what was claimed from this.
    bytes: u64,
}

impl Room {
    pub fn new(share: &Arc<Share>, bytes: u64) -> Room {
        Room {
            share: share.clone(),
            bytes,
        }
    }

    pub fn claim(&mut self, bytes: u64) -> bool {
        let total = self.bytes.saturating_add(bytes);
        let ok = self.share.claim(total);
        if ok {
            self.bytes = total;
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_has_one_budget() {
        let tabs = Tabs::default();
        let join = |id| Arc::new(tabs.get(id).join(|| {}).0);
        let (a, b, other) = (
            join(Some(TabId(1))),
            join(Some(TabId(1))),
            join(Some(TabId(2))),
        );
        // (The second tab's contexts are its own business.)
        assert!(other.claim(MAX_BYTES));
        // Workers without a tab share one more budget.
        let (worker, second) = (join(None), join(None));
        assert!(worker.claim(MAX_BYTES));
        assert!(!second.claim(1));
        assert!(a.claim(MAX_BYTES / 2));
        let mut room = Room::new(&b, 0);
        assert!(room.claim(MAX_BYTES / 4));
        assert!(room.claim(MAX_BYTES / 4));
        assert!(!room.claim(1));
        assert!(!room.claim(u64::MAX));
        b.set(1);
        assert!(!a.claim(MAX_BYTES));
        drop((room, b));
        assert!(a.claim(MAX_BYTES));
    }

    #[test]
    fn the_oldest_live_context_is_lost() {
        let tabs = Tabs::default();
        let lost = Arc::new(Mutex::new(Vec::new()));
        let join = |n: usize| {
            let lost = lost.clone();
            let tab = tabs.get(Some(TabId(1)));
            tab.join(move || lock(&lost).push(n)).0
        };
        let mut contexts: Vec<Share> = (0..MAX_LIVE + 2).map(join).collect();
        assert_eq!(*lock(&lost), [0, 1]);
        assert!(contexts[1].evicted() && !contexts[2].evicted());
        // A freed one makes room for a new one.
        contexts.remove(5);
        contexts.push(join(99));
        assert_eq!(*lock(&lost), [0, 1]);
        contexts.push(join(100));
        assert_eq!(*lock(&lost), [0, 1, 2]);
    }
}
