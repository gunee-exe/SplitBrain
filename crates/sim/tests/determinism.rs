//! One scenario, one history. Everything else in this project leans on that.
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Fault, FaultKind, RunOpts, Scenario, TraceEvent, TraceKind};

fn assortment() -> impl Iterator<Item = Scenario> {
    let all = Bug::ALL.iter().map(|&b| BugSet::NONE.with(b));
    let sets: Vec<BugSet> = std::iter::once(BugSet::NONE).chain(all).collect();
    (0..150).map(move |seed| Scenario::generate(seed, sets[seed as usize % sets.len()]))
}

#[test]
fn the_same_scenario_gives_the_same_report() {
    for s in assortment() {
        let first = run(&s, &TRACED);
        assert_eq!(run(&s, &TRACED), first);
        // Also after a trip through JSON, which is how scenarios reach the browser.
        let copy = Scenario::from_json(&s.to_json()).unwrap();
        assert_eq!(run(&copy, &TRACED).to_json(&copy), first.to_json(&s));
    }
}

#[test]
fn tracing_changes_nothing_but_the_trace() {
    for s in assortment() {
        for stop_on_violation in [false, true] {
            let go = |trace| {
                run(
                    &s,
                    &RunOpts {
                        trace,
                        stop_on_violation,
                    },
                )
            };
            let (mut traced, plain) = (go(true), go(false));
            assert!(!traced.trace.is_empty() && plain.trace.is_empty());
            traced.trace.clear();
            assert_eq!(traced, plain, "seed {}", s.seed);
        }
    }
}

#[test]
fn different_seeds_give_different_runs() {
    let base = Scenario::generate(1, BugSet::NONE);
    let hash = |seed| {
        let s = Scenario {
            seed,
            ..base.clone()
        };
        run(&s, &HUNT).hash
    };
    let hashes: std::collections::BTreeSet<u64> = (0..100).map(hash).collect();
    assert_eq!(hashes.len(), 100);
}

/// Trace events before `t`, minus announcements of faults, whose numbering changes.
fn prefix(trace: &[TraceEvent], t: u64) -> Vec<&TraceEvent> {
    let events = trace.iter().take_while(|e| e.t < t);
    events
        .filter(|e| !matches!(e.what, TraceKind::Fault { .. }))
        .collect()
}

/// Shrinking depends on this: a fault may influence what happens after it, never before.
#[test]
fn removing_a_fault_leaves_everything_before_it_unchanged() {
    let mut compared = 0;
    for s in assortment() {
        let full = run(&s, &TRACED).trace;
        for i in 0..s.faults.len() {
            // Without the AddNode that introduces a spare, earlier faults on it become inert.
            if matches!(s.faults[i].kind, FaultKind::AddNode { .. }) {
                continue;
            }
            let mut fewer = s.clone();
            let removed = fewer.faults.remove(i);
            let without = run(&fewer, &TRACED).trace;
            let (a, b) = (
                prefix(&full, removed.at_us),
                prefix(&without, removed.at_us),
            );
            // A run ends early once nothing is left to happen.
            let n = a.len().min(b.len());
            assert_eq!(a[..n], b[..n], "seed {} without fault {i}", s.seed);
            compared += n;
        }
    }
    assert!(compared > 100_000, "{compared}");
}

/// Stronger: a fault that touches nobody leaves the whole rest of the run alone.
#[test]
fn an_irrelevant_fault_changes_no_event_at_all() {
    for seed in 0..50 {
        let mut s = Scenario::generate(seed, BugSet::NONE);
        let without = run(&s, &TRACED).trace;
        s.faults.push(Fault {
            at_us: 0,
            dur_us: 1,
            kind: FaultKind::Slow {
                node: 1,
                extra_us: 0,
            },
        });
        let with = run(&s, &TRACED).trace;
        assert_eq!(prefix(&with, u64::MAX), prefix(&without, u64::MAX));
    }
}
