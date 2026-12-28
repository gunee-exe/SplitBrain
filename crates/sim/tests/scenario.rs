//! The scenario format is a contract with the web UI and with every permalink ever shared.
use sb_raft::{Bug, BugSet};
use sb_sim::{DiskCfg, Fault, FaultKind, Net, Scenario, DEFAULT_MAX_BATCH};

fn sample() -> Scenario {
    Scenario {
        seed: u64::MAX,
        nodes: 3,
        clients: 2,
        ops_per_client: 10,
        keys: 2,
        horizon_ms: 1500,
        net: Net {
            min_us: 200,
            max_us: 5_000,
            drop_ppm: 1_000,
            dup_ppm: 500,
        },
        disk: DiskCfg {
            min_us: 100,
            max_us: 900,
        },
        snapshot_every: 16,
        max_batch: 8,
        bugs: vec!["stale-read".into()],
        faults: vec![
            Fault {
                at_us: 120_000,
                dur_us: 300_000,
                kind: FaultKind::Crash { node: 2 },
            },
            Fault {
                at_us: 5,
                dur_us: 6,
                kind: FaultKind::Partition { group: vec![1, 3] },
            },
            Fault {
                at_us: 7,
                dur_us: 8,
                kind: FaultKind::CutLink { from: 1, to: 2 },
            },
            Fault {
                at_us: 9,
                dur_us: 10,
                kind: FaultKind::ClockRate {
                    node: 1,
                    permille: 500,
                },
            },
        ],
    }
}

#[test]
fn json_matches_the_documented_shape() {
    let expected = concat!(
        r#"{"seed":"18446744073709551615","nodes":3,"clients":2,"ops_per_client":10,"keys":2,"#,
        r#""horizon_ms":1500,"net":{"min_us":200,"max_us":5000,"drop_ppm":1000,"dup_ppm":500},"#,
        r#""disk":{"min_us":100,"max_us":900},"snapshot_every":16,"max_batch":8,"bugs":["stale-read"],"faults":["#,
        r#"{"at_us":120000,"dur_us":300000,"kind":"crash","node":2},"#,
        r#"{"at_us":5,"dur_us":6,"kind":"partition","group":[1,3]},"#,
        r#"{"at_us":7,"dur_us":8,"kind":"cut-link","from":1,"to":2},"#,
        r#"{"at_us":9,"dur_us":10,"kind":"clock-rate","node":1,"permille":500}]}"#,
    );
    assert_eq!(sample().to_json(), expected);
    assert_eq!(Scenario::from_json(expected).unwrap(), sample());

    let old_link = expected.replace(r#","max_batch":8"#, "");
    let defaulted = Scenario::from_json(&old_link).unwrap();
    assert_eq!(defaulted.max_batch, DEFAULT_MAX_BATCH);
    assert_eq!(defaulted.to_json(), old_link);
}

#[test]
fn generated_scenarios_round_trip() {
    for seed in 0..500 {
        for bugs in [BugSet::NONE, BugSet::NONE.with(Bug::EarlyReconfig)] {
            let s = Scenario::generate(seed, bugs);
            s.validate().unwrap();
            assert_eq!(Scenario::from_json(&s.to_json()).unwrap(), s);
            assert_eq!(s, Scenario::generate(seed, bugs));
        }
    }
}

#[test]
fn invalid_scenarios_are_rejected_at_the_door() {
    let reject = |edit: fn(&mut Scenario), expected: &str| {
        let mut s = sample();
        edit(&mut s);
        let err = Scenario::from_json(&s.to_json()).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    };
    reject(|s| s.nodes = 0, "nodes");
    reject(|s| s.nodes = 8, "nodes");
    reject(|s| s.horizon_ms = u32::MAX, "horizon_ms");
    reject(|s| s.keys = 0, "keys");
    reject(|s| s.bugs = vec!["heisenbug".into()], "heisenbug");
    reject(
        |s| {
            s.faults[3].kind = FaultKind::ClockRate {
                node: 1,
                permille: 0,
            }
        },
        "clock rate",
    );
    let number_seed = sample().to_json().replace("\"18446744073709551615\"", "18");
    assert!(Scenario::from_json(&number_seed).is_err());
}

#[test]
fn every_fault_kind_is_generated() {
    let mut seen = std::collections::BTreeSet::new();
    for seed in 0..300 {
        for f in Scenario::generate(seed, BugSet::NONE).faults {
            let json = serde_json::to_value(&f).unwrap();
            seen.insert(json["kind"].as_str().unwrap().to_owned());
        }
    }
    let all = [
        "add-node",
        "clock-rate",
        "crash",
        "cut-link",
        "partition",
        "pause",
        "remove-node",
        "slow",
    ];
    assert_eq!(seen.iter().map(String::as_str).collect::<Vec<_>>(), all);
}
