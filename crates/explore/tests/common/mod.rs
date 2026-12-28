#![allow(dead_code)] // each test binary uses a part of this
use sb_explore::{hunt, Found, Hunt};
use sb_raft::{Bug, BugSet};
use sb_sim::{run, Rule, RunOpts, Scenario};

pub fn plan(bugs: BugSet, from: u64, count: u64, threads: usize) -> Hunt {
    Hunt {
        bugs,
        from,
        count,
        threads,
    }
}

/// The first failure at or after seed `from`.
pub fn find(bug: Bug, from: u64) -> Found {
    let plan = plan(BugSet::NONE.with(bug), from, 50_000, 2);
    hunt(&plan, |_| {}).found.expect("this bug is easy to find")
}

pub fn broken_rule(scenario: &Scenario) -> Option<Rule> {
    let opts = RunOpts {
        trace: false,
        stop_on_violation: true,
    };
    run(scenario, &opts).violation.map(|v| v.rule)
}
