//! Pinned runs. A changed hash means that every seed and permalink now tells another story: fine
//! if intended (rerun with `SB_BLESS=1 -- --nocapture` and paste), a platform bug otherwise.
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Rule, Scenario};

/// `(seed, bug or "", hash, events)` of generated scenarios.
const GOLDEN: &[(u64, &str, u64, u64)] = &[
    (0, "", 0x59b2b773854f4e90, 2297),
    (1, "", 0xa57762895f8ccc7d, 1000),
    (2, "", 0xb3a6ff99a766aacf, 1708),
    (7, "", 0xbb3e0a38d39826b4, 732),
    (12, "", 0x074c364dd81cab8b, 3222),
    (31, "commit-prior-term", 0xa1fdd2dc876bfc9d, 3306),
    (5, "skip-fsync", 0x953daf291f05dff6, 392),
    (18, "lease-read", 0x79b99889b2a6628b, 2165),
    (12, "accept-torn-writes", 0xa7a82334e87bf9ba, 3817),
    (291, "early-reconfig", 0xe7156817212cb386, 2189),
    (14, "snapshot-drops-sessions", 0xe69a6f14449deb97, 1200),
];

#[test]
fn generated_runs_hash_as_recorded() {
    for &(seed, bug, hash, events) in GOLDEN {
        let bugs = Bug::from_name(bug).into_iter().collect::<BugSet>();
        let report = run(&Scenario::generate(seed, bugs), &TRACED);
        let actual = (report.hash, report.stats.events);
        if std::env::var_os("SB_BLESS").is_some() {
            println!("    ({seed}, {bug:?}, {:#018x}, {}),", actual.0, actual.1);
        } else {
            assert_eq!(actual, (hash, events), "seed {seed} {bug}");
        }
    }
}

/// Runs a scenario with its bug and without: the bug must be the only culprit.
fn assert_textbook(json: &str, rule: Rule) {
    let buggy = Scenario::from_json(json).unwrap();
    let violation = run(&buggy, &HUNT).violation.expect("the textbook failure");
    assert_eq!(violation.rule, rule, "{}", violation.detail);
    let fixed = Scenario {
        bugs: Vec::new(),
        ..buggy
    };
    assert_eq!(run(&fixed, &HUNT).violation, None);
}

/// Figure 8 of the Raft paper, found by random search and shrunk. Node 1 leads and is cut off
/// with unreplicated entries; node 2 takes over and is cut off before it replicates anything;
/// node 1 returns and spreads its old entries to a majority, but nothing of its new term. With
/// the bug it now calls them committed, and node 2 comes back to overwrite them.
#[test]
fn figure_8() {
    let scenario = r#"
    {"seed":"332","nodes":3,"clients":3,"ops_per_client":8,"keys":1,"horizon_ms":3000
    ,"net":{"min_us":4000,"max_us":40000,"drop_ppm":0,"dup_ppm":0},"disk":{"min_us":1000,"max_us":1000},"snapshot_every":0,"max_batch":1,"bugs":["commit-prior-term"]
    ,"faults":[
    {"at_us":100000,"dur_us":400000,"kind":"partition","group":[2]},
    {"at_us":500000,"dur_us":400000,"kind":"partition","group":[3]},
    {"at_us":1900000,"dur_us":500000,"kind":"partition","group":[1]},
    {"at_us":2300000,"dur_us":500000,"kind":"partition","group":[2]},
    {"at_us":2800000,"dur_us":200000,"kind":"partition","group":[1]}]}
    "#;
    assert_textbook(scenario, Rule::LeaderCompleteness);
}

/// The single-server membership change bug of 2015, likewise. Node 1 removes node 4, which
/// nobody learns. Node 3 is elected by the old cluster and removes node 2 before anything of its
/// own term is committed. {1, 2} and {3, 4} are now majorities of different clusters.
#[test]
fn two_membership_changes_at_once() {
    let scenario = r#"
    {"seed":"1052","nodes":4,"clients":0,"ops_per_client":0,"keys":1,"horizon_ms":1500
    ,"net":{"min_us":1000,"max_us":10000,"drop_ppm":0,"dup_ppm":0},"disk":{"min_us":6000,"max_us":60000},"snapshot_every":0,"bugs":["early-reconfig"]
    ,"faults":[
    {"at_us":800000,"dur_us":400000,"kind":"partition","group":[1]},
    {"at_us":800000,"dur_us":100000,"kind":"remove-node","node":4},
    {"at_us":900000,"dur_us":100000,"kind":"partition","group":[2]},
    {"at_us":1100000,"dur_us":40000,"kind":"partition","group":[3]},
    {"at_us":1300000,"dur_us":200000,"kind":"remove-node","node":2}]}
    "#;
    assert_textbook(scenario, Rule::LeaderCompleteness);
}
