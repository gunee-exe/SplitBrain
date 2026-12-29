//! Every bug in the zoo must be found by nothing but random scenarios.
//!
//! `SB_ZOO_HITS=101 cargo test --release -p sb-sim --test bugs -- --ignored --nocapture`
//! measures how long that takes.
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Scenario};
use std::collections::BTreeMap;

/// Far above what it takes (see the measurement below), far below what a user would give up at.
const PATIENCE: u64 = 2_000;

#[test]
fn every_bug_is_found_and_is_to_blame() {
    for &bug in Bug::ALL {
        let bugs = BugSet::NONE.with(bug);
        let buggy = (0..PATIENCE)
            .map(|seed| Scenario::generate(seed, bugs))
            .find(|s| run(s, &HUNT).violation.is_some())
            .unwrap_or_else(|| panic!("{} not found in {PATIENCE} seeds", bug.name()));
        let fixed = Scenario {
            bugs: Vec::new(),
            ..buggy
        };
        assert_eq!(run(&fixed, &HUNT).violation, None, "{}", bug.name());
    }
}

/// Measures the seeds between consecutive finds. Every find is then run again without its bug,
/// everything else being equal, and must pass: otherwise something else broke it.
#[test]
#[ignore = "a measurement, not a test"]
fn how_many_seeds_each_bug_takes() {
    let hits = env_u64("SB_ZOO_HITS", 25) as usize;
    let max_seeds = env_u64("SB_ZOO_SEEDS", 200_000);
    let only = std::env::var("SB_ZOO_BUG").ok();
    println!("| bug | found/seeds | first | median gap | pass without the bug | rules |");
    println!("|---|---|---|---|---|---|");
    let mut unexplained = Vec::new();
    for &bug in Bug::ALL {
        if only.as_ref().is_some_and(|name| name != bug.name()) {
            continue;
        }
        let mut found = Vec::new();
        let mut rules = BTreeMap::<&str, u32>::new();
        let mut innocent = 0;
        let mut tried = 0;
        let examine = |seed| {
            let buggy = Scenario::generate(seed, BugSet::NONE.with(bug));
            let violation = run(&buggy, &HUNT).violation?;
            let fixed = Scenario {
                bugs: Vec::new(),
                ..buggy
            };
            let report = run(&fixed, &HUNT);
            let passes = report.violation.is_none() && report.stats.lin_unknown == 0;
            Some((seed, violation.rule, passes))
        };
        while tried < max_seeds && found.len() < hits {
            let batch = tried..(tried + 500).min(max_seeds);
            tried = batch.end;
            sweep_with(batch, examine, |find| {
                let Some((seed, rule, passes)) = find else {
                    return;
                };
                found.push(seed);
                *rules.entry(rule.name()).or_default() += 1;
                if passes {
                    innocent += 1;
                } else {
                    unexplained.push((bug.name(), seed));
                }
            });
        }
        found.sort_unstable();
        let mut gaps: Vec<u64> = found.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_unstable();
        let show = |n: Option<&u64>| n.map_or("-".into(), u64::to_string);
        println!(
            "| {} | {}/{tried} | {} | {} | {innocent}/{} | {rules:?} |",
            bug.name(),
            found.len(),
            show(found.first()),
            show(gaps.get(gaps.len() / 2)),
            found.len(),
        );
    }
    assert!(unexplained.is_empty(), "{unexplained:?}");
}
