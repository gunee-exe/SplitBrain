//! Measuring the bug zoo: how long random search takes to expose each bug, and how much
//! shrinking helps.
use crate::hunt::{hunt, Hunt, HuntStats};
use crate::shrink::{Shrinker, Size};
use sb_raft::{Bug, BugSet};
use sb_sim::{Rule, Scenario};
use serde::Serialize;
use std::fmt::Write;

#[derive(Clone, Copy, Debug)]
pub struct ZooPlan {
    /// Independent hunts per bug, one after the other through the seeds.
    pub hunts: usize,
    /// How many of the failures to shrink.
    pub shrinks: usize,
    /// Seeds after which a hunt gives up.
    pub max_seeds: u64,
    pub threads: usize,
}

/// All durations are simulated time, all counts are runs, so the numbers are reproducible.
#[derive(Clone, Debug, Serialize)]
pub struct ZooRow {
    pub bug: &'static str,
    /// Successful hunts of those attempted.
    pub found: usize,
    pub hunts: usize,
    /// How often each rule was the first to break, most frequent first.
    pub rules: Vec<(&'static str, usize)>,
    /// Medians over the successful hunts.
    pub seeds: Option<u64>,
    pub simulated_ms: Option<u64>,
    /// Componentwise medians over the shrunk failures.
    pub original: Option<Size>,
    pub shrunk: Option<Size>,
    pub shrink_runs: Option<u64>,
    /// The simplest failure seen.
    pub example: Option<Scenario>,
}

pub fn measure(bug: Bug, plan: &ZooPlan) -> ZooRow {
    let bugs = BugSet::NONE.with(bug);
    let mut from = 0;
    let mut finds = Vec::new();
    let mut costs: Vec<HuntStats> = Vec::new();
    for _ in 0..plan.hunts {
        let search = Hunt {
            bugs,
            from,
            count: plan.max_seeds,
            threads: plan.threads,
        };
        let outcome = hunt(&search, |_| {});
        // Failing to find it from here means the next hunt would search the same seeds again.
        let Some(found) = outcome.found else { break };
        from = found.scenario.seed + 1;
        finds.push(found);
        costs.push(outcome.stats);
    }

    let mut rules: Vec<(&'static str, usize)> = Vec::new();
    for rule in finds.iter().map(|f| f.violation.rule) {
        match rules.iter_mut().find(|(name, _)| *name == rule.name()) {
            Some((_, n)) => *n += 1,
            None => rules.push((Rule::name(rule), 1)),
        }
    }
    rules.sort_by_key(|&(name, n)| (std::cmp::Reverse(n), name));

    let mut shrunk = Vec::new();
    let mut runs = Vec::new();
    for found in finds.iter().take(plan.shrinks) {
        let mut shrinker = Shrinker::new(&found.scenario).expect("a found scenario fails");
        runs.push(shrinker.step(u64::MAX).runs);
        shrunk.push(shrinker.best().clone());
    }
    let sizes = |scenarios: &mut dyn Iterator<Item = &Scenario>| {
        let sizes: Vec<Size> = scenarios.map(Size::of).collect();
        median_size(&sizes)
    };
    ZooRow {
        bug: bug.name(),
        found: finds.len(),
        hunts: plan.hunts,
        rules,
        seeds: median(costs.iter().map(|s| s.runs)),
        simulated_ms: median(costs.iter().map(|s| s.simulated_us / 1_000)),
        original: sizes(&mut finds.iter().take(plan.shrinks).map(|f| &f.scenario)),
        shrunk: sizes(&mut shrunk.iter()),
        shrink_runs: median(runs),
        example: shrunk.into_iter().min_by_key(|s| {
            let size = Size::of(s);
            (size.faults, size.nodes, size.ops, size.horizon_ms)
        }),
    }
}

/// The upper median, so that it is a value that occurred.
fn median<T: Ord + Copy>(values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut values: Vec<T> = values.into_iter().collect();
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

fn median_size(sizes: &[Size]) -> Option<Size> {
    Some(Size {
        faults: median(sizes.iter().map(|s| s.faults))?,
        nodes: median(sizes.iter().map(|s| s.nodes))?,
        clients: median(sizes.iter().map(|s| s.clients))?,
        ops: median(sizes.iter().map(|s| s.ops))?,
        horizon_ms: median(sizes.iter().map(|s| s.horizon_ms))?,
    })
}

pub fn markdown(rows: &[ZooRow]) -> String {
    let mut text = String::from(
        "| bug | found | median seeds | median simulated time | rules broken | median size, as found | shrunk | shrink runs |\n\
         |---|--:|--:|--:|---|---|---|--:|\n",
    );
    let or_dash = |n: Option<u64>| n.map_or("-".to_owned(), |n| n.to_string());
    for row in rows {
        let rules: Vec<_> = row
            .rules
            .iter()
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        let size = |s: Option<Size>| s.map_or("-".to_owned(), |s| s.to_string());
        let time = row.simulated_ms.map_or("-".to_owned(), seconds);
        let _ = writeln!(
            text,
            "| `{}` | {}/{} | {} | {time} | {} | {} | {} | {} |",
            row.bug,
            row.found,
            row.hunts,
            or_dash(row.seeds),
            rules.join(", "),
            size(row.original),
            size(row.shrunk),
            or_dash(row.shrink_runs),
        );
    }
    text
}

fn seconds(ms: u64) -> String {
    match ms / 1_000 {
        s @ 0..=119 => format!("{s} s"),
        s @ 120..=7_199 => format!("{} min", s / 60),
        s => format!("{} h", s / 3_600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians() {
        assert_eq!(median::<u64>([]), None);
        assert_eq!(median([3, 1, 2]), Some(2));
        assert_eq!(median([4, 1, 2, 3]), Some(3));
    }
}
