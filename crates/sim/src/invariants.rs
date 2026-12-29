//! Raft's safety properties, checked continuously from the outside.
//!
//! The checker sees every log change, applied entry, snapshot and election of every node and
//! remembers what it learned for the whole run, across restarts and compaction. It never
//! consults the code under test about what *should* be true.
use crate::dice::Fingerprint;
use crate::report::Rule;
use sb_raft::{Entry, Index, Membership, NodeId, Payload, Term};
use std::collections::BTreeMap;

/// A broken invariant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    pub rule: Rule,
    pub detail: String,
    pub nodes: Vec<NodeId>,
}

type Check = Result<(), Finding>;

/// How far beyond every log seen so far an index may lie. Normally that is not at all, but a
/// one-node cluster that loses power in mid-fsync may boot with a few entries whose creation was
/// never observable. Anything further comes from a corrupted disk, and would have us allocate
/// tables for it.
const MAX_UNSEEN: usize = 100;

/// A leader and the uncompacted part of its log.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeaderLog<'a> {
    pub node: NodeId,
    pub term: Term,
    /// Everything before this index is covered by the leader's snapshot.
    pub first_index: Index,
    pub entries: &'a [Entry],
}

impl LeaderLog<'_> {
    /// `None` if the entry was compacted away: it was applied then, and
    /// state-machine-safety vouches for it.
    fn holds(&self, index: Index, term: Term) -> Option<bool> {
        let at = usize::try_from(index.checked_sub(self.first_index)?).ok()?;
        Some(self.entries.get(at).map(|e| e.term) == Some(term))
    }
}

/// An entry as some node's log had it at some point. There can be several per index (from
/// different terms), but only one per `(index, term)`.
#[derive(Clone, Copy, Debug)]
struct Seen {
    term: Term,
    prev_term: Term,
    payload: u64,
    node: NodeId,
}

#[derive(Clone, Copy, Debug)]
struct Committed {
    term: Term,
    /// `None` if only known from the metadata of a snapshot.
    payload: Option<u64>,
    /// The first node seen to have applied it.
    node: NodeId,
    /// An upper bound on the term in which it was committed.
    commit_term: Term,
}

#[derive(Debug, Default)]
pub(crate) struct Invariants {
    /// Per term: the node leading it, and which of its lives.
    leaders: BTreeMap<Term, (NodeId, u32)>,
    /// `seen[i]` belongs to index `i + 1`.
    seen: Vec<Vec<Seen>>,
    /// `committed[i]` belongs to index `i + 1`. Gaps are possible: a one-node cluster may
    /// lose power after snapshotting entries whose application was never observable.
    committed: Vec<Option<Committed>>,
    /// Fingerprint of the client-visible state after each index, and who produced it.
    states: BTreeMap<Index, (u64, NodeId)>,
    /// Likewise of the session tables.
    sessions: BTreeMap<Index, (u64, NodeId)>,
    /// Per node: the last index its state machine reached.
    reached: BTreeMap<NodeId, Index>,
    /// Accumulates every log write and applied entry; part of the run's hash.
    digest: Fingerprint,
}

impl Invariants {
    pub fn digest(&self) -> u64 {
        self.digest.value()
    }

    /// A node was seen leading `leader.term`. `life` distinguishes restarts: a node that
    /// forgot its own leadership may not lead the same term again either.
    pub fn on_leader(&mut self, leader: LeaderLog, life: u32) -> Check {
        let me = (leader.node, life);
        let term = leader.term;
        let first = *self.leaders.entry(term).or_insert(me);
        if first == me {
            return self.check_completeness(leader);
        }
        Err(Finding {
            rule: Rule::ElectionSafety,
            detail: if first.0 == me.0 {
                format!(
                    "node {} was elected twice in term {term}, before and after a restart",
                    me.0
                )
            } else {
                let (a, b) = (first.0.min(me.0), first.0.max(me.0));
                format!("nodes {a} and {b} both won term {term}")
            },
            nodes: distinct(&[first.0, me.0]),
        })
    }

    /// Rejects indexes that no log ever reached. Everything that sizes a table by an index, or
    /// converts one to `usize` (32 bits in the browser), has to pass through here first.
    fn check_plausible(&self, rule: Rule, node: NodeId, index: Index) -> Check {
        let limit = (self.seen.len() + MAX_UNSEEN) as Index;
        if (1..=limit).contains(&index) {
            return Ok(());
        }
        Err(Finding {
            rule,
            detail: format!(
                "node {node} claims to hold index {index}, but no log ever got beyond {}",
                self.seen.len()
            ),
            nodes: vec![node],
        })
    }

    /// Everything committed by the time of this leader's term must be in its log.
    fn check_completeness(&self, leader: LeaderLog) -> Check {
        let from = usize::try_from(leader.first_index - 1).unwrap_or(usize::MAX);
        for (index, committed) in (leader.first_index..).zip(self.committed.iter().skip(from)) {
            if let Some(committed) = committed {
                complete(leader, index, *committed)?;
            }
        }
        Ok(())
    }

    /// `node` replaced its log from `entries[0]` on. `prev_term` is the term of the entry
    /// before that.
    pub fn on_log_change(&mut self, node: NodeId, prev_term: Term, entries: &[Entry]) -> Check {
        if let Some(last) = entries.last() {
            self.check_plausible(Rule::LogMatching, node, last.index)?;
        }
        let mut prev_term = prev_term;
        for entry in entries {
            let new = Seen {
                term: entry.term,
                prev_term,
                payload: payload_fingerprint(&entry.payload),
                node,
            };
            self.digest.mix(new.payload ^ entry.term);
            let versions = slot(&mut self.seen, entry.index);
            // Uniqueness of (index, term) together with its predecessor's term implies the
            // full property by induction, without comparing whole logs.
            match versions.iter().find(|v| v.term == entry.term) {
                None => versions.push(new),
                Some(old) if (old.prev_term, old.payload) == (new.prev_term, new.payload) => {}
                Some(old) => {
                    let what = if old.payload == new.payload {
                        "are preceded by different entries"
                    } else {
                        "hold different commands"
                    };
                    return Err(Finding {
                        rule: Rule::LogMatching,
                        detail: format!(
                            "the entries at index {} of term {} on nodes {} and {node} {what}",
                            entry.index, entry.term, old.node
                        ),
                        nodes: distinct(&[old.node, node]),
                    });
                }
            }
            prev_term = entry.term;
        }
        Ok(())
    }

    /// `node`, currently in `node_term`, applied `entry`. `leaders` are all current leaders.
    pub fn on_apply<'a>(
        &mut self,
        node: NodeId,
        node_term: Term,
        entry: &Entry,
        leaders: impl Iterator<Item = LeaderLog<'a>>,
    ) -> Check {
        self.check_plausible(Rule::StateMachineSafety, node, entry.index)?;
        let payload = payload_fingerprint(&entry.payload);
        self.digest.mix(payload ^ node);
        let reached = self.reached.insert(node, entry.index).unwrap_or(0);
        if entry.index != reached + 1 {
            return Err(Finding {
                rule: Rule::StateMachineSafety,
                detail: format!(
                    "node {node} applied index {} right after index {reached}",
                    entry.index
                ),
                nodes: vec![node],
            });
        }
        let known = slot(&mut self.committed, entry.index);
        if let Some(old) = known {
            let same_payload = old.payload.is_none_or(|p| p == payload);
            if old.term != entry.term || !same_payload {
                return Err(diverged(node, entry.index, entry.term, *old));
            }
            old.payload = Some(payload);
            if node_term >= old.commit_term {
                return Ok(());
            }
            // It was committed earlier than we thought, so more leaders must have it.
            old.commit_term = node_term;
            let committed = *old;
            return check_all(leaders, entry.index, committed);
        }
        let committed = Committed {
            term: entry.term,
            payload: Some(payload),
            node,
            commit_term: node_term,
        };
        *known = Some(committed);
        // Leaders elected before we learned of this commit have not been checked against it.
        check_all(leaders, entry.index, committed)
    }

    /// `node` booted with a state machine that reflects everything up to `index`.
    pub fn on_boot(&mut self, node: NodeId, index: Index) {
        self.reached.insert(node, index);
    }

    /// `node` replaced its state machine by a snapshot that covers everything up to `index`.
    pub fn on_adopt(&mut self, node: NodeId, index: Index) {
        let reached = self.reached.entry(node).or_default();
        *reached = index.max(*reached);
    }

    /// `node` took a snapshot, received one, or booted from one: its state machine is now at
    /// `index`, or was when it installed it. `state` is the fingerprint of the client-visible
    /// data at exactly `index`, if the node was still there.
    pub fn on_snapshot(
        &mut self,
        node: NodeId,
        node_term: Term,
        index: Index,
        term: Term,
        state: Option<u64>,
    ) -> Check {
        self.check_plausible(Rule::StateMachineSafety, node, index)?;
        let known = slot(&mut self.committed, index);
        match known {
            Some(old) if old.term != term => return Err(diverged(node, index, term, *old)),
            Some(_) => {}
            None => {
                *known = Some(Committed {
                    term,
                    payload: None,
                    node,
                    commit_term: node_term,
                });
            }
        }
        state.map_or(Ok(()), |state| self.on_state(node, index, state))
    }

    /// `node` has applied exactly the entries up to `index`.
    pub fn on_state(&mut self, node: NodeId, index: Index, state: u64) -> Check {
        agree(&mut self.states, "data", node, index, state)
    }

    /// As [`Invariants::on_state`], for what the node knows about requests it has seen.
    pub fn on_sessions(&mut self, node: NodeId, index: Index, digest: u64) -> Check {
        agree(&mut self.sessions, "session tables", node, index, digest)
    }
}

fn agree(
    known: &mut BTreeMap<Index, (u64, NodeId)>,
    what: &str,
    node: NodeId,
    index: Index,
    value: u64,
) -> Check {
    let first = *known.entry(index).or_insert((value, node));
    if first.0 == value {
        return Ok(());
    }
    Err(Finding {
        rule: Rule::StateMachineSafety,
        detail: format!(
            "nodes {} and {node} hold different {what} after applying index {index}",
            first.1
        ),
        nodes: distinct(&[first.1, node]),
    })
}

fn check_all<'a>(
    leaders: impl Iterator<Item = LeaderLog<'a>>,
    index: Index,
    committed: Committed,
) -> Check {
    leaders
        .into_iter()
        .try_for_each(|leader| complete(leader, index, committed))
}

fn complete(leader: LeaderLog, index: Index, committed: Committed) -> Check {
    // Also the leader of that very term: whatever it has not committed itself was committed before
    // it was elected.
    let must_hold = committed.commit_term <= leader.term;
    if !must_hold || leader.holds(index, committed.term).unwrap_or(true) {
        return Ok(());
    }
    Err(Finding {
        rule: Rule::LeaderCompleteness,
        detail: format!(
            "node {} leads term {} without entry {index} of term {}, which node {} saw committed by term {}",
            leader.node, leader.term, committed.term, committed.node, committed.commit_term
        ),
        nodes: distinct(&[leader.node, committed.node]),
    })
}

fn diverged(node: NodeId, index: Index, term: Term, old: Committed) -> Finding {
    Finding {
        rule: Rule::StateMachineSafety,
        detail: format!(
            "node {node} applied an entry of term {term} at index {index}, but node {} applied {} of term {} there",
            old.node,
            if old.term == term { "a different entry" } else { "one" },
            old.term
        ),
        nodes: distinct(&[old.node, node]),
    }
}

fn distinct(nodes: &[NodeId]) -> Vec<NodeId> {
    let mut nodes = nodes.to_vec();
    nodes.sort_unstable();
    nodes.dedup();
    nodes
}

/// The slot of a plausible 1-based log index, growing the vector as needed.
fn slot<T: Default>(slots: &mut Vec<T>, index: Index) -> &mut T {
    let at = index as usize - 1;
    if at >= slots.len() {
        slots.resize_with(at + 1, T::default);
    }
    &mut slots[at]
}

fn payload_fingerprint(payload: &Payload) -> u64 {
    let mut f = Fingerprint::default();
    match payload {
        Payload::Noop => f.mix(1),
        Payload::Command(bytes) => {
            f.mix(2);
            f.mix_bytes(bytes);
        }
        Payload::Config(Membership { voters }) => {
            f.mix(3);
            voters.iter().for_each(|&v| f.mix(v));
        }
    }
    f.value()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(term: Term, index: Index, command: &str) -> Entry {
        Entry {
            term,
            index,
            payload: Payload::Command(command.into()),
        }
    }

    fn leader(node: NodeId, term: Term, entries: &[Entry]) -> LeaderLog<'_> {
        LeaderLog {
            node,
            term,
            first_index: 1,
            entries,
        }
    }

    fn assert_breaks(check: Check, rule: Rule, nodes: &[NodeId]) {
        let finding = check.expect_err("the checker must fire");
        assert_eq!(
            (finding.rule, finding.nodes.as_slice()),
            (rule, nodes),
            "{}",
            finding.detail
        );
    }

    #[test]
    fn two_leaders_in_one_term() {
        let mut inv = Invariants::default();
        inv.on_leader(leader(2, 5, &[]), 1).unwrap();
        inv.on_leader(leader(2, 5, &[]), 1).unwrap();
        inv.on_leader(leader(1, 6, &[]), 1).unwrap();
        // The other one may have stepped down since.
        let finding = inv.on_leader(leader(1, 5, &[]), 1).unwrap_err();
        assert_eq!(finding.detail, "nodes 1 and 2 both won term 5");
        assert_breaks(Err(finding), Rule::ElectionSafety, &[1, 2]);
        assert_breaks(
            inv.on_leader(leader(2, 5, &[]), 2),
            Rule::ElectionSafety,
            &[2],
        );
    }

    #[test]
    fn same_index_and_term_but_different_command() {
        let mut inv = Invariants::default();
        inv.on_log_change(1, 0, &[entry(1, 1, "a"), entry(1, 2, "b")])
            .unwrap();
        inv.on_log_change(2, 0, &[entry(1, 1, "a")]).unwrap();
        inv.on_log_change(3, 1, &[entry(2, 2, "c")]).unwrap();
        assert_breaks(
            inv.on_log_change(2, 1, &[entry(1, 2, "x")]),
            Rule::LogMatching,
            &[1, 2],
        );
    }

    #[test]
    fn same_entry_after_different_history() {
        let mut inv = Invariants::default();
        inv.on_log_change(1, 0, &[entry(1, 1, "a"), entry(3, 2, "c")])
            .unwrap();
        assert_breaks(
            inv.on_log_change(2, 0, &[entry(2, 1, "b"), entry(3, 2, "c")]),
            Rule::LogMatching,
            &[1, 2],
        );
    }

    #[test]
    fn a_new_leader_lacks_a_committed_entry() {
        let mut inv = Invariants::default();
        inv.on_apply(1, 2, &entry(1, 1, "a"), std::iter::empty())
            .unwrap();
        // A stale election: term 1 cannot know what term 2 commits.
        inv.on_leader(leader(2, 1, &[]), 1).unwrap();
        inv.on_leader(leader(2, 3, &[entry(1, 1, "a")]), 1).unwrap();
        assert_breaks(
            inv.on_leader(leader(3, 4, &[]), 1),
            Rule::LeaderCompleteness,
            &[1, 3],
        );
    }

    #[test]
    fn a_commit_the_current_leader_does_not_have() {
        let mut inv = Invariants::default();
        let other = [entry(2, 1, "b")];
        let leaders = [leader(3, 4, &other)];
        assert_breaks(
            inv.on_apply(1, 3, &entry(1, 1, "a"), leaders.into_iter()),
            Rule::LeaderCompleteness,
            &[1, 3],
        );
    }

    #[test]
    fn compacted_entries_are_not_held_against_a_leader() {
        let mut inv = Invariants::default();
        for i in 1..=3 {
            inv.on_apply(1, 1, &entry(1, i, "a"), std::iter::empty())
                .unwrap();
        }
        let log = [entry(1, 3, "a")];
        let compacted = LeaderLog {
            node: 2,
            term: 2,
            first_index: 3,
            entries: &log,
        };
        inv.on_leader(compacted, 1).unwrap();
    }

    #[test]
    fn different_commands_applied_at_one_index() {
        let mut inv = Invariants::default();
        let mut apply = |node, e: Entry| {
            inv.on_boot(node, 0);
            inv.on_apply(node, 9, &e, std::iter::empty())
        };
        apply(1, entry(1, 1, "a")).unwrap();
        apply(2, entry(1, 1, "a")).unwrap();
        assert_breaks(
            apply(3, entry(2, 1, "a")),
            Rule::StateMachineSafety,
            &[1, 3],
        );
        assert_breaks(
            apply(3, entry(1, 1, "b")),
            Rule::StateMachineSafety,
            &[1, 3],
        );
        // The same node after a restart is held to what it did before.
        assert_breaks(apply(1, entry(2, 1, "a")), Rule::StateMachineSafety, &[1]);
    }

    #[test]
    fn entries_are_applied_in_order_and_once() {
        let none = std::iter::empty;
        let applied = || {
            let mut inv = Invariants::default();
            for i in 1..=3 {
                let e = entry(1, i, "a");
                inv.on_apply(1, 1, &e, none()).unwrap();
            }
            inv
        };
        for next in [2, 3, 5] {
            let outcome = applied().on_apply(1, 1, &entry(1, next, "a"), none());
            assert_breaks(outcome, Rule::StateMachineSafety, &[1]);
        }
        let mut inv = applied();
        inv.on_adopt(1, 2); // nothing new
        inv.on_apply(1, 1, &entry(1, 4, "a"), none()).unwrap();
        inv.on_adopt(1, 6);
        inv.on_apply(1, 1, &entry(1, 7, "a"), none()).unwrap();
        inv.on_boot(1, 2);
        inv.on_apply(1, 1, &entry(1, 3, "a"), none()).unwrap();
    }

    #[test]
    fn a_leader_lacks_what_was_committed_by_its_own_term() {
        let mut inv = Invariants::default();
        inv.on_leader(leader(3, 2, &[]), 1).unwrap();
        let without = [entry(2, 1, "b")];
        let leaders = [leader(3, 2, &without)].into_iter();
        assert_breaks(
            inv.on_apply(1, 2, &entry(1, 1, "a"), leaders),
            Rule::LeaderCompleteness,
            &[1, 3],
        );
    }

    #[test]
    fn learning_that_an_entry_was_committed_earlier_binds_more_leaders() {
        let mut inv = Invariants::default();
        let e = entry(1, 1, "a");
        inv.on_apply(1, 5, &e, std::iter::empty()).unwrap();
        let without = [entry(2, 1, "b")];
        let leaders = || [leader(3, 4, &without)].into_iter();
        inv.on_boot(1, 0);
        inv.on_apply(1, 5, &e, leaders()).unwrap();
        assert_breaks(
            inv.on_apply(2, 3, &e, leaders()),
            Rule::LeaderCompleteness,
            &[1, 3],
        );
    }

    #[test]
    fn snapshots_must_agree_with_what_was_applied() {
        let mut inv = Invariants::default();
        inv.on_apply(1, 1, &entry(1, 1, "a"), std::iter::empty())
            .unwrap();
        inv.on_snapshot(1, 1, 1, 1, Some(0xaa)).unwrap();
        inv.on_snapshot(2, 1, 1, 1, Some(0xaa)).unwrap();
        assert_breaks(
            inv.on_snapshot(2, 2, 1, 2, Some(0xaa)),
            Rule::StateMachineSafety,
            &[1, 2],
        );
        assert_breaks(
            inv.on_snapshot(3, 1, 1, 1, Some(0xbb)),
            Rule::StateMachineSafety,
            &[1, 3],
        );
    }

    #[test]
    fn an_absurd_index_is_a_finding_and_not_an_allocation() {
        for index in [0, 1 << 20, 1 << 33, u64::MAX] {
            let mut inv = Invariants::default();
            assert_breaks(
                inv.on_snapshot(3, 1, index, 1, None),
                Rule::StateMachineSafety,
                &[3],
            );
            assert_breaks(
                inv.on_log_change(3, 1, &[entry(1, index, "a")]),
                Rule::LogMatching,
                &[3],
            );
            let applied = inv.on_apply(3, 1, &entry(1, index, "a"), std::iter::empty());
            assert_breaks(applied, Rule::StateMachineSafety, &[3]);
        }
    }

    #[test]
    fn a_snapshot_ahead_of_all_observations_is_learned_from() {
        let mut inv = Invariants::default();
        inv.on_snapshot(1, 1, 5, 1, Some(0)).unwrap();
        inv.on_adopt(2, 4);
        inv.on_adopt(3, 4);
        inv.on_apply(2, 1, &entry(1, 5, "e"), std::iter::empty())
            .unwrap();
        assert_breaks(
            inv.on_apply(3, 1, &entry(1, 5, "f"), std::iter::empty()),
            Rule::StateMachineSafety,
            &[1, 3],
        );
    }
}
