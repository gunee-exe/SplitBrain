//! Making a failing scenario small enough to understand.
//!
//! Delta debugging, greedy and in small steps: propose a simpler scenario, run it, keep it if
//! it still breaks the *same* rule. `simplify` proposes local edits (drop these faults, round
//! that time). When none helps any more, `redraw` proposes different draws of an even smaller
//! shape; this is what gets from "client 3's fourteenth operation" to "the second operation".
//! The search ends when a full circuit of proposals was fruitless.
//!
//! Three properties follow from the construction:
//!
//! - It terminates: every accepted scenario is strictly smaller in a well-founded order.
//! - It is deterministic: proposals are a pure function of the current scenario.
//! - It is idempotent: the end result has been compared with all of its own proposals.
mod redraw;
mod simplify;
mod size;

pub use size::Size;

use crate::hunt::QUICK;
use sb_sim::{run, Rule, Scenario};
use size::cost;
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

type Candidates = Box<dyn Iterator<Item = Scenario>>;

/// Lists simpler variants of a scenario, the most drastic first.
type Pass = fn(&Scenario) -> Candidates;

/// Ordered by how much they speed up everything after them. The last one starts the circuit
/// over when it succeeds, since it replaces the whole run rather than editing it.
const PASSES: [Pass; 9] = [
    simplify::drop_faults,
    simplify::merge_faults,
    simplify::fewer_nodes,
    simplify::less_load,
    simplify::fewer_features,
    simplify::plainer_faults,
    simplify::shorter,
    simplify::rounder_times,
    redraw::redraw,
];

pub struct Shrinker {
    best: Scenario,
    rule: Rule,
    runs: u64,
    pass: usize,
    /// Position within the candidates of the current pass.
    cursor: usize,
    candidates: Candidates,
    /// Passes exhausted since the last success.
    fruitless: usize,
    /// Fingerprints of everything run so far.
    tried: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Nothing simpler fails any more.
    pub done: bool,
    /// Scenarios run so far, the original included.
    pub runs: u64,
    pub size: Size,
}

impl Shrinker {
    /// `None` if the scenario breaks no rule.
    pub fn new(scenario: &Scenario) -> Option<Shrinker> {
        let rule = run(scenario, &QUICK).violation?.rule;
        Some(Shrinker {
            best: scenario.clone(),
            rule,
            runs: 1,
            pass: 0,
            cursor: 0,
            candidates: PASSES[0](scenario),
            fruitless: 0,
            tried: BTreeSet::from([fingerprint(scenario)]),
        })
    }

    /// The simplest scenario so far that breaks [`Shrinker::rule`].
    pub fn best(&self) -> &Scenario {
        &self.best
    }

    pub fn rule(&self) -> Rule {
        self.rule
    }

    /// Runs up to `budget` scenarios.
    pub fn step(&mut self, budget: u64) -> Progress {
        let limit = self.runs.saturating_add(budget);
        while !self.is_done() && self.runs < limit {
            self.advance();
        }
        Progress {
            done: self.is_done(),
            runs: self.runs,
            size: Size::of(&self.best),
        }
    }

    /// The pass that brought the last success was joined midway, hence one more than a circuit.
    fn is_done(&self) -> bool {
        self.fruitless > PASSES.len()
    }

    /// Looks at one candidate.
    fn advance(&mut self) {
        let Some(candidate) = self.candidates.next() else {
            self.fruitless += 1;
            return self.enter((self.pass + 1) % PASSES.len(), 0);
        };
        self.cursor += 1;
        if cost(&candidate) >= cost(&self.best) || !self.tried.insert(fingerprint(&candidate)) {
            return;
        }
        self.runs += 1;
        let violation = run(&candidate, &QUICK).violation;
        if violation.is_none_or(|v| v.rule != self.rule) {
            return;
        }
        self.best = candidate;
        self.fruitless = 0;
        if self.pass == PASSES.len() - 1 {
            self.enter(0, 0);
        } else {
            // The candidates before this one just failed on a very similar scenario. What
            // stood at this position is gone, so its successor is now here.
            self.enter(self.pass, self.cursor - 1);
        }
    }

    fn enter(&mut self, pass: usize, cursor: usize) {
        self.pass = pass;
        self.cursor = cursor;
        self.candidates = Box::new(PASSES[pass](&self.best).skip(cursor));
    }
}

/// Shrinks to the end. `progress` is called after every improvement and now and then between.
pub fn shrink(scenario: &Scenario, mut progress: impl FnMut(&Progress)) -> Option<Scenario> {
    let mut shrinker = Shrinker::new(scenario)?;
    loop {
        let now = shrinker.step(100);
        progress(&now);
        if now.done {
            return Some(shrinker.best);
        }
    }
}

fn fingerprint(scenario: &Scenario) -> u64 {
    let mut hasher = DefaultHasher::new();
    scenario.to_json().hash(&mut hasher);
    hasher.finish()
}
