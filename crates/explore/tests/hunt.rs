//! A hunt is a pure function of what to search, however many threads do it.
mod common;

use common::{broken_rule, plan};
use sb_explore::hunt;
use sb_raft::{Bug, BugSet};
use sb_sim::Scenario;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn finds_the_lowest_failing_seed_whatever_the_number_of_threads() {
    // Many seeds fail with this bug, so racing threads find different ones first.
    let bugs = BugSet::NONE.with(Bug::VoteStaleLog);
    let mut from = 0;
    for _ in 0..5 {
        let expected = (from..)
            .find(|&seed| broken_rule(&Scenario::generate(seed, bugs)).is_some())
            .unwrap();
        let single = hunt(&plan(bugs, from, 10_000, 1), |_| {});
        let found = single.found.as_ref().unwrap();
        assert_eq!(found.scenario, Scenario::generate(expected, bugs));
        assert_eq!(broken_rule(&found.scenario), Some(found.violation.rule));
        assert_eq!(single.stats.runs, expected - from + 1);
        for threads in [2, 3, 8] {
            let parallel = hunt(&plan(bugs, from, 10_000, threads), |_| {});
            assert_eq!(parallel, single, "{threads} threads, from {from}");
        }
        from = expected + 1;
    }
}

#[test]
fn a_failure_beyond_the_range_is_not_reported() {
    let bugs = BugSet::NONE.with(Bug::AcceptTornWrites);
    let first = hunt(&plan(bugs, 0, 50_000, 2), |_| {});
    let runs = first.stats.runs;
    assert!(runs > 1, "pick a rarer bug for this test");
    let before = hunt(&plan(bugs, 0, runs - 1, 2), |_| {});
    assert_eq!((before.found, before.stats.runs), (None, runs - 1));
    assert_eq!(hunt(&plan(bugs, 0, runs, 2), |_| {}), first);
}

#[test]
fn reports_progress_and_what_it_simulated() {
    let last = AtomicU64::new(0);
    let outcome = hunt(&plan(BugSet::NONE, 0, 100, 2), |runs| {
        last.fetch_max(runs, Ordering::Relaxed);
    });
    assert_eq!(outcome.found, None);
    assert_eq!((outcome.stats.runs, last.into_inner()), (100, 100));
    assert!(outcome.stats.events > 100 && outcome.stats.simulated_us > 100_000);
}

#[test]
fn the_range_may_touch_the_last_seed() {
    let end = hunt(&plan(BugSet::NONE, u64::MAX - 2, 1_000, 2), |_| {});
    assert_eq!(end.stats.runs, 3);
    let nothing = hunt(&plan(BugSet::NONE, 7, 0, 2), |_| {});
    assert_eq!(nothing.stats.runs, 0);
}
