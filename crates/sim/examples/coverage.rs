//! How often do the situations occur that consensus implementations get wrong? A simulator that
//! never reaches one of them proves nothing about it, however many seeds it runs.
//!
//! `cargo run --release -p sb-sim --example coverage -- [seeds]`
//!
//! Runs the scenarios of the correct-mode soak and prints a Markdown table.
#[path = "../tests/common/mod.rs"]
mod common;
#[path = "../tests/common/coverage.rs"]
mod coverage;

use common::*;
use coverage::measure;
use sb_sim::run;
use std::collections::BTreeMap;

fn main() {
    let seeds: u64 = std::env::args().nth(1).map_or(50_000, |n| {
        n.parse().expect("the argument is a number of seeds")
    });
    // Situation -> (runs in which it occurred, occurrences).
    let mut table = BTreeMap::<(u8, &str), (u64, u64)>::new();
    let mut violations = 0;
    let examine = |seed| {
        let scenario = soak_scenario(seed);
        let report = run(&scenario, &TRACED);
        (measure(&scenario, &report), report.violation.is_some())
    };
    sweep_with(0..seeds, examine, |(counts, violated)| {
        violations += u64::from(violated);
        for (what, n) in counts.0 {
            let row = table.entry(what).or_default();
            row.0 += u64::from(n > 0);
            row.1 += n;
        }
    });
    println!("| situation | runs | share of runs | occurrences |\n|---|---:|---:|---:|");
    for ((_, what), (runs, n)) in &table {
        let share = *runs as f64 * 100.0 / seeds as f64;
        println!("| {what} | {runs} | {share:.2} % | {n} |");
    }
    println!("\n{seeds} seeds, {violations} violations");
}
