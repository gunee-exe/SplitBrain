#![allow(dead_code)] // each test binary uses a part of this
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Profile, Report, RunOpts, Scenario};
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

/// Half the seeds use the generic profile. The others go where the bugs are: the profile that
/// provokes a bug is also the harshest test of the code that avoids it.
pub fn soak_scenario(seed: u64) -> Scenario {
    let bug = Bug::ALL[(seed / 2) as usize % Bug::ALL.len()];
    let provoked = BugSet::NONE.with(bug);
    let profile = match seed % 2 {
        0 => Profile::GENERIC,
        _ => Profile::for_bugs(provoked),
    };
    Scenario::generate_from(seed, BugSet::NONE, &profile)
}

/// Runs `generate(seed)` for all `seeds` on `SB_THREADS` threads and hands each report to
/// `visit`, in no particular order.
pub fn sweep(
    seeds: std::ops::Range<u64>,
    generate: impl Fn(u64) -> Scenario + Sync,
    mut visit: impl FnMut(&Scenario, &Report) + Send,
) {
    let examine = |scenario: Scenario| {
        let report = run(&scenario, &HUNT);
        (scenario, report)
    };
    sweep_with(
        seeds,
        |seed| examine(generate(seed)),
        |(s, r)| visit(&s, &r),
    );
}

/// Calls `examine(seed)` for all `seeds` on `SB_THREADS` threads and hands each result to
/// `visit`, in no particular order.
pub fn sweep_with<T>(
    seeds: std::ops::Range<u64>,
    examine: impl Fn(u64) -> T + Sync,
    mut visit: impl FnMut(T) + Send,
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
                let result = examine(seed);
                visit.lock().unwrap()(result);
            });
        }
    });
}
