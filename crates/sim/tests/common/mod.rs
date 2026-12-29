#![allow(dead_code)] // each test binary uses a part of this
use sb_sim::{run, Report, RunOpts, Scenario};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Stops at the first violation, as a hunt does.
pub const HUNT: RunOpts = RunOpts {
    trace: false,
    stop_on_violation: true,
};

pub const TRACED: RunOpts = RunOpts {
    trace: true,
    stop_on_violation: false,
};

pub fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |v| {
        v.replace('_', "")
            .parse()
            .unwrap_or_else(|_| panic!("{name}={v:?} is not a number"))
    })
}

/// Runs `generate(seed)` for all `seeds` on `SB_THREADS` threads and hands each report to
/// `visit`, in no particular order.
pub fn sweep(
    seeds: std::ops::Range<u64>,
    generate: impl Fn(u64) -> Scenario + Sync,
    mut visit: impl FnMut(&Scenario, &Report) + Send,
) {
    let next = AtomicU64::new(seeds.start);
    let visit = Mutex::new(&mut visit);
    std::thread::scope(|scope| {
        for _ in 0..env_u64("SB_THREADS", 2) {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= seeds.end {
                    return;
                }
                let scenario = generate(seed);
                let report = run(&scenario, &HUNT);
                visit.lock().unwrap()(&scenario, &report);
            });
        }
    });
}
