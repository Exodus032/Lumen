//! Random writes to the tree (`data/random_writes.js`): the short ways script
//! takes when nobody watches do what the long ones do, and nothing breaks when
//! the memory ends in the middle. `LUMEN_RANDOM_SEEDS=from..to` for more, in
//! `LUMEN_RANDOM_STEPS` steps each.

mod support;

use std::panic::{AssertUnwindSafe, catch_unwind};

use lumen_common::dom::NodeId;
use lumen_common::fakes::MapFetcher;
use lumen_script::{ScriptEngine, ScriptLimits};
use support::*;

const PROGRAM: &str = include_str!("data/random_writes.js");

fn seeds() -> std::ops::Range<u32> {
    let all = std::env::var("LUMEN_RANDOM_SEEDS").unwrap_or_default();
    let ends = all
        .split_once("..")
        .and_then(|(from, to)| Some((from.parse().ok()?, to.parse().ok()?)));
    ends.map_or(1..13, |(from, to)| from..to)
}

fn steps() -> u32 {
    let steps = std::env::var("LUMEN_RANDOM_STEPS").ok();
    steps.and_then(|s| s.parse().ok()).unwrap_or(400)
}

/// What the program says.
fn run(seed: u32, slow: bool, steps: u32) -> Vec<String> {
    let mut f = fixture();
    f.run(PROGRAM);
    f.run(&format!(
        "document.documentElement.setAttribute('data-said', \
         randomWrites({seed}, {steps}, {{ slow: {slow}, custom: {} }}).join('\\x01'));",
        seed.is_multiple_of(3)
    ));
    let errors = f.errors();
    assert!(errors.is_empty(), "seed {seed}, slow {slow}: {errors:?}");
    // (The console takes a hundred lines a second.)
    let said = {
        let host = f.host.borrow();
        let html = host
            .doc
            .children(NodeId::ROOT)
            .find_map(|n| host.doc.element(n));
        let said = html.and_then(|e| e.attr("data-said"));
        said.unwrap_or_default()
            .split('\x01')
            .map(str::to_owned)
            .collect()
    };
    f.ctx.collect_garbage();
    said
}

#[test]
fn short_ways_do_what_long_ones_do() {
    for seed in seeds() {
        let (short, long) = (run(seed, false, steps()), run(seed, true, steps()));
        assert!(short.len() > steps() as usize, "seed {seed}: {short:?}");
        if let Some(at) = (0..short.len().max(long.len())).find(|&i| short.get(i) != long.get(i)) {
            let near = at.saturating_sub(3)..at;
            panic!(
                "seed {seed}, after {:#?}\nshort: {:#?}\nlong: {:#?}",
                &short[near],
                short.get(at),
                long.get(at)
            );
        }
    }
}

#[test]
fn the_memory_may_end_anywhere() {
    for seed in seeds() {
        let limits = ScriptLimits {
            memory_limit: (2 << 20) + (seed as usize * 7919 % 64) * (40 << 10),
            ..ScriptLimits::default()
        };
        let ended = catch_unwind(AssertUnwindSafe(|| {
            let engine = ScriptEngine::with_limits(limits);
            let mut f = fixture_with(&engine, doc(), MapFetcher::new());
            f.run(PROGRAM);
            f.run(&format!(
                "const fill = []; for (let i = 0; i < 40; i++) {{ \
                 randomWrites({seed} + i, {}, {{ hoard: true, custom: i === 0 }}); \
                 for (let k = 0; k < 400; k++) fill.push({{ k, s: 'x'.repeat(50) + k }}); }}",
                steps()
            ));
        }));
        if let Err(e) = ended {
            assert_eq!(
                e.downcast_ref::<&str>(),
                Some(&lumen_memory::MESSAGE),
                "seed {seed}"
            );
        }
    }
}
