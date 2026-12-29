//! The report JSON is a contract with the web UI (docs/DESIGN.md).
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Scenario};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn keys(v: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

fn report(seed: u64, bugs: BugSet) -> Value {
    let s = Scenario::generate(seed, bugs);
    serde_json::from_str(&run(&s, &TRACED).to_json(&s)).unwrap()
}

#[test]
fn top_level_shape() {
    let r = report(1, BugSet::NONE);
    assert_eq!(
        keys(&r),
        ["hash", "history", "scenario", "stats", "trace", "violation"]
    );
    assert_eq!(r["violation"], Value::Null);
    let hash = r["hash"].as_str().unwrap();
    assert!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    let stats = [
        "crashes",
        "dropped",
        "elections",
        "end_us",
        "events",
        "fsyncs",
        "lin_unknown",
        "messages",
        "ops_ok",
        "ops_total",
    ];
    assert_eq!(keys(&r["stats"]), stats);
    assert_eq!(r["scenario"]["seed"], "1");
}

#[test]
fn every_kind_of_event_has_exactly_the_documented_fields() {
    let mut shapes = BTreeMap::<String, BTreeSet<String>>::new();
    let mut replies = BTreeSet::new();
    for seed in 0..60 {
        let r = report(seed, BugSet::NONE.with(Bug::NoDedup));
        let mut now = 0;
        for e in r["trace"].as_array().unwrap() {
            let t = e["t"].as_u64().unwrap();
            assert!(t >= now, "trace is ordered");
            now = t;
            let kind = e["k"].as_str().unwrap().to_owned();
            shapes.entry(kind).or_default().insert(keys(e).join(" "));
        }
        for op in r["history"].as_array().unwrap() {
            let fields = [
                "arg", "call", "client", "done", "expect", "id", "key", "op", "ret",
            ];
            assert_eq!(keys(op), fields);
            replies.insert(match &op["ret"] {
                Value::Object(o) => o.keys().next().unwrap().clone(),
                other => other.to_string(),
            });
        }
    }
    let expected = json!({
        "node": ["applied commit k log n role snap t term up vote voters",
                 "applied commit k n role snap t term up vote voters"],
        "send": ["arrive from id info k t term to type"],
        "recv": ["id k t"],
        "drop": ["id k t why"],
        "fault": ["i k on t"],
        "invoke": ["client k op t to"],
        "return": ["k op t"],
        "violation": ["k rule t"],
    });
    assert_eq!(serde_json::to_value(&shapes).unwrap(), expected);
    let expected = ["\"done\"", "swapped", "value"].map(str::to_owned);
    assert_eq!(replies, BTreeSet::from(expected));
}

/// Replays the log deltas the way the UI does and compares with what the nodes claim.
#[test]
fn log_deltas_add_up() {
    for seed in 0..60 {
        let r = report(seed, BugSet::NONE);
        let mut logs = BTreeMap::<u64, (u64, Vec<Value>)>::new();
        for e in r["trace"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["k"] == "node")
        {
            let number = |v: &Value| v.as_u64().unwrap();
            let (snap, log) = logs.entry(number(&e["n"])).or_default();
            let new_snap = number(&e["snap"]);
            if let Some(delta) = e.get("log") {
                let from = number(&delta["from"]);
                let end = *snap + 1 + log.len() as u64;
                assert!(
                    from <= end || from == new_snap + 1,
                    "gap in seed {seed}: {e}"
                );
                log.truncate(from.saturating_sub(*snap + 1) as usize);
                if from > end {
                    // A snapshot replaced the log.
                    log.clear();
                    *snap = from - 1;
                }
                if from <= *snap {
                    log.clear();
                    *snap = from - 1;
                }
                log.extend(delta["entries"].as_array().unwrap().iter().cloned());
            }
            if new_snap > *snap {
                let covered = (new_snap - *snap) as usize;
                log.drain(..covered.min(log.len()));
                *snap = new_snap;
            }
            if e["up"] == true {
                let end = *snap + log.len() as u64;
                assert!(number(&e["commit"]) <= end, "seed {seed}: {e} vs {end}");
                assert!(number(&e["applied"]) == number(&e["commit"]));
            }
        }
    }
}

#[test]
fn violations_point_at_the_evidence() {
    let bugs = BugSet::NONE.with(Bug::NoDedup);
    let r = (0..500)
        .map(|seed| report(seed, bugs))
        .find(|r| r["violation"]["rule"] == "linearizability")
        .expect("a double append within 500 seeds");
    let v = &r["violation"];
    assert_eq!(keys(v), ["detail", "nodes", "ops", "rule", "t"]);
    let ops = v["ops"].as_array().unwrap();
    assert!(!ops.is_empty() && !v["nodes"].as_array().unwrap().is_empty());
    let history = r["history"].as_array().unwrap();
    assert!(ops.iter().all(|id| history.iter().any(|h| h["id"] == *id)));
}
