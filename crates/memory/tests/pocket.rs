//! Small blocks come from a thread's pocket once the browser runs.

use std::sync::mpsc::channel;

#[global_allocator]
static ALLOCATOR: lumen_memory::Allocator = lumen_memory::Allocator;

/// Blocks of all sizes, grown, shrunk and freed in other orders and by other
/// threads, keep what is in them.
#[test]
fn blocks_are_whole_wherever_they_come_from() {
    let early: Vec<Vec<u8>> = (1..400).map(|n| vec![n as u8; n]).collect();
    lumen_memory::start(|| ());
    let pocket = lumen_memory::expendable();
    drop(early);
    let (send, receive) = channel::<(u8, Vec<u8>)>();
    let other = std::thread::spawn(move || {
        let _pocket = lumen_memory::expendable();
        for (with, block) in receive {
            assert!(block.iter().all(|&b| b == with));
        }
    });
    let mut kept: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut at = 1usize;
    for i in 0..200_000usize {
        if i % 1000 == 999 {
            lumen_memory::rest();
        }
        at = at.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let (with, len) = (i as u8, 1 + (at >> 40) % 300);
        match (at >> 33) % 5 {
            0 | 1 => kept.push((with, vec![with; len])),
            2 if !kept.is_empty() => {
                let n = kept.len();
                let (with, block) = &mut kept[(at >> 20) % n];
                block.resize(len, *with);
                block.shrink_to_fit();
            }
            3 if !kept.is_empty() => send
                .send(kept.swap_remove((at >> 20) % kept.len()))
                .unwrap(),
            _ => {
                // (Zeros, also in a block that was used before.)
                assert!(vec![0u8; len].iter().all(|&b| b == 0));
                if let Some((with, block)) = kept.pop() {
                    assert!(block.iter().all(|&b| b == with));
                }
            }
        }
    }
    // (What came from a pocket goes back without one.)
    drop(pocket);
    drop(send);
    other.join().unwrap();
    assert!(kept.iter().all(|(with, b)| b.iter().all(|b| b == with)));
}
