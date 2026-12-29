//! Pinned runs. A changed hash means that every seed and permalink now tells another story: fine
//! if intended (rerun with `SB_BLESS=1 -- --nocapture` and paste), a platform bug otherwise.
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Rule, Scenario};

/// `(seed, bug or "", hash, events)` of generated scenarios.
const GOLDEN: &[(u64, &str, u64, u64)] = &[
    (0, "", 0xe67fa9594ac9f35d, 2298),
    (1, "", 0x208dba68eec90766, 1055),
    (2, "", 0x7e456bc61d7d7471, 1701),
    (7, "", 0x3c671fc7abf63648, 799),
    (12, "", 0x2ded98066213352b, 3228),
    (31, "commit-prior-term", 0xb2dd4f862a42e656, 3068),
    (5, "skip-fsync", 0x50cfa4e2e68d5c2a, 322),
    (18, "lease-read", 0x7a75f561cef697ac, 2199),
    (12, "accept-torn-writes", 0x65a4ac59a45fc1e7, 2870),
    (291, "early-reconfig", 0xd9f4b43547db1c8d, 2154),
    (14, "snapshot-drops-sessions", 0x4c7be5b9927afbb1, 1141),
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

/// Figure 8 of the Raft paper, found by random search and shrunk. Node 1 leads term 3 and is cut
/// off with an unreplicated entry 9; node 3 wins term 4 and is cut off before it replicates its
/// own entry 9; node 1 returns in term 5 and spreads its old entry to a majority, but nothing of
/// the new term. With the bug it now calls entry 9 committed, and node 3 comes back without it.
#[test]
fn figure_8() {
    let scenario = r#"
    {"seed":"1123","nodes":3,"clients":2,"ops_per_client":2,"keys":1,"horizon_ms":2100
    ,"net":{"min_us":4000,"max_us":40000,"drop_ppm":0,"dup_ppm":0},"disk":{"min_us":100,"max_us":100},"snapshot_every":0,"max_batch":1,"bugs":["commit-prior-term"]
    ,"faults":[
    {"at_us":200000,"dur_us":300000,"kind":"partition","group":[2]},
    {"at_us":500000,"dur_us":500000,"kind":"partition","group":[3]},
    {"at_us":900000,"dur_us":200000,"kind":"partition","group":[2]},
    {"at_us":1200000,"dur_us":300000,"kind":"partition","group":[1]},
    {"at_us":1500000,"dur_us":400000,"kind":"partition","group":[3]},
    {"at_us":1940000,"dur_us":140000,"kind":"partition","group":[1]}]}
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

/// Seed 1889275 of the soak, found once in a million: node 4 never joined and still named node 3
/// as leader, node 3 had been removed and named nobody. The client went back and forth between
/// the two and never asked the others.
#[test]
fn a_client_is_not_trapped_between_two_outsiders() {
    let scenario = r#"
    {"seed":"1889275","nodes":3,"clients":1,"ops_per_client":1,"keys":3,"horizon_ms":1610
    ,"net":{"min_us":6000,"max_us":60000,"drop_ppm":0,"dup_ppm":0},"disk":{"min_us":100,"max_us":1000},"snapshot_every":0,"max_batch":4,"bugs":[]
    ,"faults":[
    {"at_us":23554,"dur_us":345004,"kind":"partition","group":[1]},
    {"at_us":25235,"dur_us":627851,"kind":"add-node","node":4},
    {"at_us":210282,"dur_us":337720,"kind":"pause","node":2},
    {"at_us":320694,"dur_us":299341,"kind":"partition","group":[3]},
    {"at_us":445118,"dur_us":51903,"kind":"crash","node":2},
    {"at_us":519120,"dur_us":15750,"kind":"crash","node":1},
    {"at_us":713503,"dur_us":471789,"kind":"partition","group":[3]},
    {"at_us":1180362,"dur_us":7802,"kind":"crash","node":3},
    {"at_us":1271361,"dur_us":426908,"kind":"partition","group":[3]},
    {"at_us":1335185,"dur_us":652131,"kind":"remove-node","node":3}]}
    "#;
    let report = run(&Scenario::from_json(scenario).unwrap(), &HUNT);
    assert_eq!(report.violation, None);
    assert_eq!(report.stats.ops_ok, 1);
}
