//! What every shrunk scenario must satisfy, checked on failures of very different kinds.
mod common;

use common::{broken_rule, find};
use sb_explore::{shrink, Shrinker, Size};
use sb_raft::{Bug, BugSet};
use sb_sim::Scenario;

/// Bugs that are quick to find and to shrink, between them breaking most rules.
const BUGS: [Bug; 7] = [
    Bug::SkipFsync,
    Bug::VoteStaleLog,
    Bug::QuorumOffByOne,
    Bug::OptimisticMatch,
    Bug::ReadBeforeNoop,
    Bug::NoDedup,
    Bug::SnapshotDropsSessions,
];

fn assert_no_larger(small: &Size, large: &Size) {
    let numbers = |s: &Size| {
        [
            s.faults as u64,
            s.nodes.into(),
            s.clients.into(),
            s.ops.into(),
            s.horizon_ms.into(),
        ]
    };
    let grew = numbers(small)
        .iter()
        .zip(numbers(large))
        .any(|(s, l)| *s > l);
    assert!(!grew, "{small} is not smaller than {large}");
}

#[test]
fn breaks_the_same_rule_with_less() {
    for bug in BUGS {
        for from in [0, 1_000] {
            let found = find(bug, from);
            let mut sizes = Vec::new();
            let shrunk = shrink(&found.scenario, |p| sizes.push(p.size)).unwrap();
            let name = bug.name();
            assert_eq!(broken_rule(&shrunk), Some(found.violation.rule), "{name}");
            assert_eq!(shrunk.bugs, found.scenario.bugs);
            sizes.insert(0, Size::of(&found.scenario));
            for pair in sizes.windows(2) {
                assert_no_larger(&pair[1], &pair[0]);
            }
            assert_eq!(sizes.last(), Some(&Size::of(&shrunk)));
            // What comes out is meant to be read by a person.
            let size = Size::of(&shrunk);
            assert!(
                size.faults <= 3 && size.ops <= 20,
                "{name}: {size}, {}",
                shrunk.to_json()
            );
            assert_eq!(Scenario::from_json(&shrunk.to_json()), Ok(shrunk));
        }
    }
}

#[test]
fn shrinking_again_changes_nothing() {
    for bug in [Bug::SkipFsync, Bug::VoteStaleLog, Bug::NoDedup] {
        let once = shrink(&find(bug, 0).scenario, |_| {}).unwrap();
        assert_eq!(shrink(&once, |_| {}).unwrap(), once, "{}", bug.name());
    }
}

#[test]
fn the_step_size_does_not_matter() {
    let scenario = find(Bug::VoteStaleLog, 0).scenario;
    let whole = shrink(&scenario, |_| {}).unwrap();
    let mut shrinker = Shrinker::new(&scenario).unwrap();
    let mut runs = 1;
    loop {
        let progress = shrinker.step(7);
        assert!(progress.runs <= runs + 7, "stays within its budget");
        assert_eq!(progress.size, Size::of(shrinker.best()));
        assert_eq!(broken_rule(shrinker.best()), Some(shrinker.rule()));
        runs = progress.runs;
        if progress.done {
            break;
        }
    }
    assert_eq!(*shrinker.best(), whole);
    let after = shrinker.step(100);
    assert!(after.done && after.runs == runs, "there is nothing left");
}

#[test]
fn a_healthy_run_cannot_be_shrunk() {
    let healthy = Scenario::generate(1, BugSet::NONE);
    assert!(Shrinker::new(&healthy).is_none());
}
