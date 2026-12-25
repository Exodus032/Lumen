//! Which tabs hold a camera or microphone open, or see the screen: the
//! shell's in-use indicator. A tab counts from the moment its device opens
//! until the device was told to close, whatever became of the page meanwhile.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use crate::msg::TabId;
use crate::tracks::TrackKind;

/// The devices a tab uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureUse {
    pub camera: bool,
    pub microphone: bool,
    /// The tab shows a screen, window or tab to its page, or is the tab
    /// shown to another.
    pub display: bool,
}

impl CaptureUse {
    pub fn any(self) -> bool {
        self.camera || self.microphone || self.display
    }
}

type Listener = Arc<dyn Fn(TabId, CaptureUse) + Send + Sync>;

#[derive(Default)]
struct Registry {
    /// Open cameras, microphones and displays.
    tabs: HashMap<TabId, [u32; 3]>,
    listener: Option<Listener>,
}

fn registry() -> MutexGuard<'static, Registry> {
    static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `tab` uses now.
pub fn of(tab: TabId) -> CaptureUse {
    let [cameras, microphones, displays] = registry().tabs.get(&tab).copied().unwrap_or_default();
    CaptureUse {
        camera: cameras > 0,
        microphone: microphones > 0,
        display: displays > 0,
    }
}

/// Call `listener` whenever a tab's use changed (on any thread; one listener).
pub fn listen(listener: impl Fn(TabId, CaptureUse) + Send + Sync + 'static) {
    registry().listener = Some(Arc::new(listener));
}

/// A device in use, until dropped.
#[derive(Debug)]
pub struct Guard {
    tab: TabId,
    slot: usize,
}

/// `tab` opened a device.
pub fn begin(tab: TabId, kind: TrackKind) -> Guard {
    count(
        tab,
        match kind {
            TrackKind::Video => 0,
            TrackKind::Audio => 1,
        },
    )
}

/// `tab` takes part in sharing a display ([`CaptureUse::display`]).
pub fn begin_display(tab: TabId) -> Guard {
    count(tab, 2)
}

fn count(tab: TabId, slot: usize) -> Guard {
    change(tab, |counts| counts[slot] += 1);
    Guard { tab, slot }
}

impl Drop for Guard {
    fn drop(&mut self) {
        change(self.tab, |counts| counts[self.slot] -= 1);
    }
}

fn change(tab: TabId, change: impl FnOnce(&mut [u32; 3])) {
    let before = of(tab);
    let listener = {
        let mut registry = registry();
        let counts = registry.tabs.entry(tab).or_default();
        change(counts);
        if *counts == [0; 3] {
            registry.tabs.remove(&tab);
        }
        registry.listener.clone()
    };
    let now = of(tab);
    if now != before
        && let Some(listener) = listener
    {
        listener(tab, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_is_marked_until_its_last_device_closes() {
        let tab = TabId(990_001);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        listen(move |t, now| {
            if t == tab {
                sink.lock().unwrap().push((now.camera, now.microphone));
            }
        });
        assert!(!of(tab).any());
        let camera = begin(tab, TrackKind::Video);
        let again = begin(tab, TrackKind::Video);
        let microphone = begin(tab, TrackKind::Audio);
        drop(camera);
        assert!(of(tab).camera && of(tab).microphone && !of(tab).display);
        drop(again);
        drop(microphone);
        assert!(!of(tab).any());
        assert_eq!(
            *seen.lock().unwrap(),
            [(true, false), (true, true), (false, true), (false, false)]
        );
    }
}
