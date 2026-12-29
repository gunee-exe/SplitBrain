//! A situation that random scenarios never get into is not tested, however many of them run.
//! `examples/coverage.rs` prints the actual frequencies.
mod common;
#[path = "common/coverage.rs"]
mod coverage;

use common::*;
use coverage::measure;
use sb_sim::run;
use std::collections::BTreeMap;

const SEEDS: u64 = 3_000;

#[test]
fn random_scenarios_get_into_every_kind_of_trouble() {
    let mut runs = BTreeMap::new();
    let examine = |seed| {
        let scenario = soak_scenario(seed);
        measure(&scenario, &run(&scenario, &TRACED))
    };
    sweep_with(0..SEEDS, examine, |counts| {
        for (what, n) in counts.0 {
            *runs.entry(what).or_insert(0) += u64::from(n > 0);
        }
    });
    assert!(runs.len() > 30, "{runs:?}");
    let missing: Vec<_> = runs.iter().filter(|(_, n)| **n == 0).collect();
    assert!(missing.is_empty(), "never happened: {missing:?}");
}
