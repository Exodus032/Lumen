//! Alone in its program, because it counts every allocation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

use lumen_av1::{Decoder, Settings};

static BYTES: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: everything is passed on to the system's allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        BYTES.fetch_add(layout.size() as isize, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        BYTES.fetch_sub(layout.size() as isize, Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

#[test]
fn frames_leave_nothing_behind() {
    let red = include_bytes!("../../paint/tests/fixtures/red.obu");
    let settings = Settings {
        max_pixels: 1 << 20,
        operating_point: 0,
        all_layers: false,
    };
    let mut decoder = Decoder::new(&settings).expect("a decoder");
    let mut decode = |times: u32| {
        for _ in 0..times {
            decoder.push(red, 0, 0).expect("good data");
            assert!(decoder.pull().expect("a picture").is_some());
            assert!(decoder.pull().expect("no error").is_none());
        }
        BYTES.load(Relaxed)
    };
    let before = decode(20);
    let after = decode(200);
    assert!(after - before < 1000, "{} bytes", after - before);
}
