//! What a run leaves behind: fingerprint, statistics, trace, history and the first violation.
use crate::dice::Fingerprint;
use crate::invariants::{Finding, Invariants, LeaderLog};
use crate::queue::Micros;
use crate::report::{HistoryOp, Probes, Report, Rule, Stats, Violation};
use crate::trace::{TraceEvent, TraceKind};
use sb_check::{check_kv, Operation, Verdict};
use sb_raft::Message;

/// Configurations the linearizability checker may explore per key. Generated scenarios need a
/// tiny fraction of this; the soak test insists on it.
const LINEARIZABILITY_BUDGET: u64 = 2_000_000;

pub(crate) struct Recorder {
    pub stats: Stats,
    pub probes: Probes,
    pub invariants: Invariants,
    pub history: Vec<HistoryOp>,
    fingerprint: Fingerprint,
    violation: Option<Violation>,
    trace: Option<Vec<TraceEvent>>,
}

impl Recorder {
    pub fn new(trace: bool) -> Self {
        Recorder {
            stats: Stats::default(),
            probes: Probes::default(),
            invariants: Invariants::default(),
            history: Vec::new(),
            fingerprint: Fingerprint::default(),
            violation: None,
            trace: trace.then(Vec::new),
        }
    }

    /// Folds `words` into the event-stream fingerprint. Must never depend on `is_tracing`.
    pub fn mix<const N: usize>(&mut self, words: [u64; N]) {
        words.into_iter().for_each(|w| self.fingerprint.mix(w));
    }

    pub fn is_tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// Appends to the trace. Takes a closure so that untraced runs do not pay for labels.
    pub fn trace(&mut self, t: Micros, what: impl FnOnce() -> TraceKind) {
        if let Some(trace) = &mut self.trace {
            trace.push(TraceEvent { t, what: what() });
        }
    }

    pub fn has_violation(&self) -> bool {
        self.violation.is_some()
    }

    /// Records the outcome of an invariant check. Only the first violation is kept: later ones
    /// are usually its consequences.
    pub fn check(&mut self, t: Micros, outcome: Result<(), Finding>) {
        if let Err(finding) = outcome {
            self.violate(t, finding, Vec::new());
        }
    }

    fn violate(&mut self, t: Micros, finding: Finding, ops: Vec<u64>) {
        if self.has_violation() {
            return;
        }
        let Finding {
            rule,
            detail,
            nodes,
        } = finding;
        self.mix([t, rule as u64]);
        self.trace(t, || TraceKind::Violation { rule: rule.name() });
        self.violation = Some(Violation {
            rule,
            t,
            detail,
            nodes,
            ops,
        });
    }

    /// Judges the recorded history as a whole.
    pub fn check_linearizability(&mut self) {
        let operations: Vec<_> = self
            .history
            .iter()
            .map(|h| Operation {
                id: h.id,
                client: h.client,
                op: h.op.clone(),
                ret: h.ret.clone(),
                call: h.call,
                done: h.done,
            })
            .collect();
        match check_kv(&operations, LINEARIZABILITY_BUDGET) {
            Verdict::Linearizable { .. } => {}
            Verdict::Unknown { .. } => self.stats.lin_unknown = 1,
            Verdict::Violation {
                culprits,
                explanation,
            } => {
                let involved = || self.history.iter().filter(|h| culprits.contains(&h.id));
                // The moment the last contradicting answer was given.
                let t = involved().filter_map(|h| h.done).max().unwrap_or(0);
                let mut nodes: Vec<_> = involved().filter_map(|h| h.answered_by).collect();
                nodes.sort_unstable();
                nodes.dedup();
                let finding = Finding {
                    rule: Rule::Linearizability,
                    detail: explanation,
                    nodes,
                };
                self.violate(t, finding, culprits);
            }
        }
    }

    pub fn finish(mut self, now: Micros) -> Report {
        self.mix([self.invariants.digest()]);
        self.stats.end_us = now;
        self.stats.ops_total = self.history.len() as u64;
        self.stats.ops_ok = self.history.iter().filter(|h| h.done.is_some()).count() as u64;
        let mut trace = self.trace.unwrap_or_default();
        // A linearizability violation is dated back to the answer that caused it.
        trace.sort_by_key(|e| e.t);
        Report {
            violation: self.violation,
            hash: self.fingerprint.value(),
            stats: self.stats,
            history: self.history,
            trace,
            probes: self.probes,
        }
    }
}

/// Mixes the parts of a message that distinguish it from any other the sender might have sent.
pub(crate) fn message_fingerprint(msg: &Message) -> u64 {
    let mut f = Fingerprint::default();
    let mut mix = |words: &[u64]| words.iter().for_each(|&w| f.mix(w));
    match msg {
        Message::Vote {
            term,
            last_index,
            last_term,
            pre,
        } => mix(&[1, *term, *last_index, *last_term, u64::from(*pre)]),
        Message::VoteReply { term, granted, pre } => {
            mix(&[2, *term, u64::from(*granted), u64::from(*pre)]);
        }
        Message::Append {
            term,
            prev_index,
            prev_term,
            entries,
            commit,
            seq,
        } => {
            mix(&[3, *term, *prev_index, *prev_term, *commit, *seq]);
            // Payloads enter the fingerprint when a node logs them.
            mix(&[entries.len() as u64, entries.last().map_or(0, |e| e.term)]);
        }
        Message::AppendReply {
            term,
            success,
            match_index,
            seq,
        } => mix(&[4, *term, u64::from(*success), *match_index, *seq]),
        Message::InstallSnapshot {
            term,
            snapshot,
            seq,
        } => {
            mix(&[5, *term, *seq, snapshot.meta.last_index]);
            f.mix_bytes(&snapshot.data);
        }
    }
    f.value()
}

/// A leader's log as the invariant checks want it.
pub(crate) fn leader_log(raft: &sb_raft::Raft) -> LeaderLog<'_> {
    let first_index = raft.first_index();
    LeaderLog {
        node: raft.id(),
        term: raft.term(),
        first_index,
        entries: raft.entries_from(first_index),
    }
}
