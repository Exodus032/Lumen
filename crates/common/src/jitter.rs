//! Artificial delays where threads hand work over (`LUMEN_JITTER=<seed>`,
//! debug builds): what goes wrong only when one of them is late goes wrong
//! often.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Be late here, sometimes.
pub fn point() {
    static STATE: LazyLock<Option<AtomicU64>> = LazyLock::new(|| {
        let seed: u64 = std::env::var("LUMEN_JITTER").ok()?.parse().ok()?;
        Some(AtomicU64::new(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)))
    });
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(state) = STATE.as_ref() else { return };
    let mut x = state.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let late = match (x >> 32) % 64 {
        0 => 150,
        1..=3 => 40,
        4..=9 => 8,
        10..=19 => 1,
        _ => return,
    };
    std::thread::sleep(Duration::from_millis(late));
}
