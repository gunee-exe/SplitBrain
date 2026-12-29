//! Runs the soak's scenarios until one fails: how many seeds does it take to notice that the
//! code is broken? `scripts/mutants.py` asks this about code broken on purpose.
//!
//! `cargo run --release -p sb-sim --example find_violation -- [max seeds]`
#[path = "../tests/common/mod.rs"]
mod common;

use common::*;

const BATCH: u64 = 200;

fn main() {
    let max_seeds = std::env::args().nth(1).map_or(100_000, |n| {
        n.parse().expect("the argument is a number of seeds")
    });
    // What a node says when it panics is part of the violation.
    std::panic::set_hook(Box::new(|_| {}));
    let mut from = 0;
    while from < max_seeds {
        let to = (from + BATCH).min(max_seeds);
        let mut found = Vec::new();
        sweep(from..to, soak_scenario, |scenario, report| {
            if let Some(v) = &report.violation {
                found.push((scenario.seed, v.rule.name(), v.detail.clone()));
            } else if report.stats.lin_unknown > 0 {
                found.push((scenario.seed, "unverified", String::new()));
            }
        });
        if let Some((seed, rule, detail)) = found.into_iter().min() {
            println!("{seed}\t{rule}\t{detail}");
            return;
        }
        from = to;
    }
    println!("-\tsurvived\t{max_seeds} seeds");
}
