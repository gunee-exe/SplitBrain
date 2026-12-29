//! Correct mode is sacred: no seed may ever produce a violation.
//!
//! `SB_SOAK_SEEDS=200000 SB_THREADS=4 cargo test --release -p sb-sim --test soak -- --nocapture`
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{Profile, Scenario, Stats};

/// Half the seeds use the generic profile. The others go where the bugs are: the profile that
/// provokes a bug is also the harshest test of the code that avoids it.
fn scenario(seed: u64) -> Scenario {
    let bug = Bug::ALL[(seed / 2) as usize % Bug::ALL.len()];
    let provoked = BugSet::NONE.with(bug);
    let profile = match seed % 2 {
        0 => Profile::GENERIC,
        _ => Profile::for_bugs(provoked),
    };
    Scenario::generate_from(seed, BugSet::NONE, &profile)
}

#[test]
fn correct_mode_survives() {
    let first = env_u64("SB_SOAK_FROM", 0);
    let seeds = env_u64("SB_SOAK_SEEDS", 2_000);
    let mut total = Stats::default();
    let mut failures = Vec::new();
    let started = std::time::Instant::now();
    sweep(first..first + seeds, scenario, |scenario, report| {
        let s = &report.stats;
        total.events += s.events;
        total.messages += s.messages;
        total.dropped += s.dropped;
        total.elections += s.elections;
        total.crashes += s.crashes;
        total.fsyncs += s.fsyncs;
        total.ops_ok += s.ops_ok;
        total.ops_total += s.ops_total;
        total.end_us += s.end_us;
        total.lin_unknown += s.lin_unknown;
        if let Some(v) = &report.violation {
            failures.push((scenario.seed, v.rule, v.detail.clone()));
        }
    });
    let secs = started.elapsed().as_secs_f64();
    println!(
        "{seeds} seeds in {secs:.1} s ({:.0}/s): {total:?}",
        seeds as f64 / secs
    );
    failures.sort();
    for (seed, rule, detail) in failures.iter().take(20) {
        println!("seed {seed}: {}: {detail}", rule.name());
    }
    assert!(failures.is_empty(), "{} seeds failed", failures.len());
    // A verdict we did not reach is not a pass.
    assert_eq!(total.lin_unknown, 0, "unverified histories");
    // Nor is a cluster that never did anything.
    assert!(total.ops_ok * 100 > total.ops_total * 95, "{total:?}");
    assert!(total.crashes > seeds / 4 && total.elections > seeds);
}
