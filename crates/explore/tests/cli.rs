//! The binary as a user or a CI job sees it.
mod common;

use common::broken_rule;
use sb_explore::{decode, encode};
use sb_raft::{Bug, BugSet};
use sb_sim::{Rule, Scenario};
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn splitbrain(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_splitbrain"))
        .args(args)
        .output()
        .unwrap()
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("not killed")
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

/// A path in cargo's own scratch directory for integration tests.
fn scratch(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

#[test]
fn a_hunt_ends_in_an_explanation_and_ways_to_see_it_again() {
    let file = scratch("hunt.json");
    let output = splitbrain(&[
        "hunt",
        "--bug",
        "skip-fsync",
        "--threads",
        "2",
        "--web",
        "https://example.org/",
        "--out",
        file.to_str().unwrap(),
    ]);
    let text = stdout(&output);
    assert_eq!(code(&output), 0, "{text}");
    for expected in [
        "loses power",
        "✗ ",
        " violated at ",
        "https://example.org/#s=",
    ] {
        assert!(text.contains(expected), "{expected:?} is not in\n{text}");
    }

    let scenario = Scenario::from_json(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let last_word = |prefix: &str| {
        let line = text.lines().find(|l| l.starts_with(prefix)).unwrap();
        line.split_whitespace().last().unwrap().to_owned()
    };
    let link = last_word("watch");
    assert_eq!(decode(&link), Ok(scenario.clone()));

    // The printed link, its payload and the file all lead back to the same failure.
    for operand in [&link, &last_word("replay"), file.to_str().unwrap()] {
        let replay = splitbrain(&["replay", operand, "--json"]);
        assert_eq!(code(&replay), 1, "a violation fails a CI job");
        let report = json(&replay);
        assert_eq!(report["scenario"].to_string(), {
            let expected: Value = serde_json::from_str(&scenario.to_json()).unwrap();
            expected.to_string()
        });
        assert!(report["violation"]["rule"].is_string());
    }
}

#[test]
fn a_hunt_that_finds_nothing_fails() {
    let output = splitbrain(&["hunt", "--bug", "early-reconfig", "--seeds", "1"]);
    assert_eq!(code(&output), 1);
    assert!(stdout(&output).starts_with("not found in 1 run"));
    let output = splitbrain(&["hunt", "--bug", "early-reconfig", "--seeds", "1", "--json"]);
    assert_eq!((code(&output), stdout(&output)), (1, "null\n"));
}

#[test]
fn hunts_do_not_depend_on_the_number_of_threads() {
    let hunt = |threads| {
        let args = [
            "hunt",
            "--bug",
            "vote-stale-log",
            "--json",
            "--threads",
            threads,
        ];
        let output = splitbrain(&args);
        assert_eq!(code(&output), 0);
        json(&output)
    };
    let found = hunt("1");
    assert_eq!(found, hunt("3"));
    assert_eq!(found["shrunk"]["bugs"][0], "vote-stale-log");
    assert!(found["size"]["faults"].as_u64() <= Some(3));
}

#[test]
fn runs_and_replays_from_standard_input() {
    let healthy = splitbrain(&["run", "--seed", "5"]);
    assert_eq!(code(&healthy), 0);
    assert!(stdout(&healthy).contains("no rule violated"));

    let scenario = Scenario::generate(5, BugSet::NONE);
    for form in [scenario.to_json(), encode(&scenario)] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_splitbrain"))
            .args(["replay", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(form.as_bytes())
            .unwrap();
        let replayed = child.wait_with_output().unwrap();
        assert_eq!(stdout(&replayed), stdout(&healthy));
    }
}

#[test]
fn shrinks_what_fails_and_refuses_what_does_not() {
    let healthy = encode(&Scenario::generate(5, BugSet::NONE));
    let output = splitbrain(&["shrink", &healthy]);
    assert_eq!(code(&output), 1);
    assert!(String::from_utf8_lossy(&output.stderr).contains("breaks no rule"));

    let bugs = BugSet::NONE.with(Bug::QuorumOffByOne);
    let failing = (0..)
        .map(|seed| Scenario::generate(seed, bugs))
        .find(|s| broken_rule(s) == Some(Rule::ElectionSafety))
        .unwrap();
    let output = splitbrain(&["shrink", &encode(&failing), "--json"]);
    assert_eq!(code(&output), 0);
    let result = json(&output);
    assert_eq!(result["rule"], "election-safety");
    assert!(result["size"]["horizon_ms"].as_u64() < Some(failing.horizon_ms.into()));
}

#[test]
fn a_clean_soak_succeeds() {
    let output = splitbrain(&["soak", "--seeds", "200", "--threads", "2"]);
    let text = stdout(&output);
    assert_eq!(code(&output), 0, "{text}");
    assert!(text.starts_with("no rule violated in 200 runs"), "{text}");
}

#[test]
fn the_zoo_reports_a_table_and_json() {
    let args = ["zoo", "--bug", "no-dedup", "--hunts", "2", "--threads", "2"];
    let file = scratch("zoo.json");
    let table = splitbrain(&[&args[..], &["--out", file.to_str().unwrap()]].concat());
    assert_eq!(code(&table), 0);
    assert!(stdout(&table)
        .lines()
        .nth(2)
        .unwrap()
        .starts_with("| `no-dedup` | 2/2 |"));
    let rows: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(rows[0]["bug"], "no-dedup");
    assert!(rows[0]["seeds"].as_u64() >= Some(1));
    assert!(rows[0]["example"]["seed"].is_string());
}

#[test]
fn bench_measures() {
    let output = splitbrain(&["bench", "--seeds", "20", "--threads", "2", "--json"]);
    let speeds = json(&output);
    assert_eq!((code(&output), speeds[1]["threads"].as_u64()), (0, Some(2)));
    assert!(speeds[0]["events_per_s"].as_f64() > Some(0.0));
}

#[test]
fn misuse_is_told_apart_from_failure() {
    for args in [
        &["dance"][..],
        &["hunt"],
        &["replay", "missing.json"],
        &["replay", "eyJoZWxsbyI6MX0"],
    ] {
        let output = splitbrain(args);
        assert_eq!(code(&output), 2, "{args:?}");
        assert!(output.stderr.starts_with(b"splitbrain: "), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    let help = splitbrain(&["help"]);
    assert_eq!(code(&help), 0);
    assert!(stdout(&help).contains("hunt --bug stale-read"));
}
