//! Watching the cluster: feeding the invariant checks and the trace.
use super::World;
use crate::dice::Fingerprint;
use crate::disk::SimDisk;
use crate::invariants::Finding;
use crate::node::{Power, Promise};
use crate::recorder::leader_log;
use crate::report::Rule;
use crate::trace::{role_name, LogDelta, NodeTrace, TraceKind};
use sb_raft::{Bug, Index, NodeId, Role};
use sb_replica::{Output, Replica};

impl World<'_> {
    /// A node came up with whatever its disk held.
    pub(super) fn observe_boot(&mut self, id: NodeId) {
        self.check_recovery(id);
        let Some(replica) = self.nodes[id as usize - 1].replica() else {
            return;
        };
        let first = Some(replica.raft().first_index());
        self.rec.invariants.on_boot(id, replica.applied());
        self.node(id).seen_snapshot = 0;
        self.observe_state(id, first);
        self.trace_node(id, first);
    }

    /// Nothing a node ever let anybody see may be missing after a restart. Losing it is a time
    /// bomb rather than a violation, so with a bug enabled we wait for it to do harm; a correct
    /// node must not do it.
    fn check_recovery(&mut self, id: NodeId) {
        let now = self.queue.now();
        let node = &self.nodes[id as usize - 1];
        let (Some(replica), Some(promised), true) =
            (node.replica(), node.promised, self.bugs.is_empty())
        else {
            return;
        };
        let found = Promise::of(replica);
        // A step cut short by the crash may or may not have made it to the disk.
        if found == promised
            || node
                .interrupted
                .is_some_and(|after| found.is_between(promised, after))
        {
            return;
        }
        let finding = Finding {
            rule: Rule::NodePanic,
            detail: format!("node {id} promised {promised}, but recovered {found}"),
            nodes: vec![id],
        };
        self.rec.check(now, Err(finding));
    }

    /// A node finished a step and its results became public.
    pub(super) fn observe(&mut self, id: NodeId, out: &Output) {
        self.observe_state(id, out.log_changed_from);

        let now = self.queue.now();
        let Some(replica) = self.nodes[id as usize - 1].replica() else {
            return;
        };
        let snapshot = replica.snapshot_index();
        if out.applied.first().is_none_or(|e| e.index > snapshot) {
            self.rec.invariants.on_adopt(id, snapshot);
        }
        if !out.applied.is_empty() {
            let outcome = self.compare_state(id);
            self.rec.check(now, outcome);
        }
        for entry in &out.applied {
            let leaders = self.nodes.iter().filter_map(|n| n.settled_leader());
            let logs = leaders.map(|r| leader_log(r.raft()));
            let Some(term) = self.nodes[id as usize - 1].term() else {
                return;
            };
            let outcome = self.rec.invariants.on_apply(id, term, entry, logs);
            self.rec.check(now, outcome);
        }
    }

    fn observe_state(&mut self, id: NodeId, log_changed_from: Option<Index>) {
        let now = self.queue.now();
        let node = &mut self.nodes[id as usize - 1];
        let Power::On(replica) = &node.power else {
            return;
        };
        let raft = replica.raft();
        let rec = &mut self.rec;
        rec.mix([
            now,
            id,
            raft.role() as u64,
            raft.term(),
            raft.last_index(),
            raft.commit_index(),
        ]);

        if let Some(from) = log_changed_from {
            let from = from.max(raft.first_index());
            let prev_term = raft.term_at(from - 1).unwrap_or(0);
            let outcome = rec
                .invariants
                .on_log_change(id, prev_term, raft.entries_from(from));
            rec.check(now, outcome);
        }

        let leads = (raft.role() == Role::Leader).then(|| raft.term());
        if leads.is_some() && node.led != leads {
            rec.stats.elections += 1;
            let outcome = rec.invariants.on_leader(leader_log(raft), node.life);
            rec.check(now, outcome);
        }
        node.led = leads;
        let promise = Promise::of(replica);
        let before = node.promised.replace(promise);
        if self.bugs.is_empty() && before.is_some_and(|b| promise.lost_entries_since(b)) {
            let finding = Finding {
                rule: Rule::LogMatching,
                detail: format!("node {id} dropped entries that nothing contradicts"),
                nodes: vec![id],
            };
            rec.check(now, Err(finding));
        }

        let snapshot = replica.snapshot_index();
        if snapshot != node.seen_snapshot {
            node.seen_snapshot = snapshot;
            let term = raft.term_at(snapshot).unwrap_or(0);
            // The state is that of the snapshot only if nothing was applied on top since.
            let state =
                (replica.applied() == snapshot).then(|| state_fingerprint(replica, &self.keys));
            let outcome = rec
                .invariants
                .on_snapshot(id, raft.term(), snapshot, term, state);
            rec.check(now, outcome);
        }
    }

    /// Nodes that applied equally much must hold the same state.
    fn compare_state(&mut self, id: NodeId) -> Result<(), Finding> {
        let Some(replica) = self.nodes[id as usize - 1].replica() else {
            return Ok(());
        };
        let (applied, invariants) = (replica.applied(), &mut self.rec.invariants);
        invariants.on_state(id, applied, state_fingerprint(replica, &self.keys))?;
        // With this bug the session tables differ after every snapshot. That is a time bomb
        // rather than a violation, and we wait for a client to be harmed.
        if self.bugs.has(Bug::SnapshotDropsSessions) {
            return Ok(());
        }
        invariants.on_sessions(id, applied, replica.kv().digest())
    }

    /// At the end every node is compared, also those that applied nothing since their boot.
    pub(super) fn compare_final_states(&mut self) {
        let now = self.queue.now();
        for id in 1..=self.nodes.len() as NodeId {
            let node = self.node(id);
            if node.syncing.is_none() && node.replica().is_some_and(|r| r.applied() > 0) {
                let outcome = self.compare_state(id);
                self.rec.check(now, outcome);
            }
        }
    }

    /// Emits a `node` event if anything in it changed.
    pub(super) fn trace_node(&mut self, id: NodeId, log_changed_from: Option<Index>) {
        if !self.rec.is_tracing() {
            return;
        }
        let node = &mut self.nodes[id as usize - 1];
        let state = match (&node.power, &node.traced) {
            (Power::On(replica), _) => node_trace(id, replica),
            (_, None) => return,
            // Down: show what a restart will still know.
            (_, Some(last)) => NodeTrace {
                up: false,
                role: role_name(Role::Follower),
                commit: last.snap,
                applied: last.snap,
                ..last.clone()
            },
        };
        let log = log_changed_from.and_then(|from| Some(log_delta(node.replica()?, from)));
        if log.is_none() && node.traced.as_ref() == Some(&state) {
            return;
        }
        node.traced = Some(state.clone());
        self.rec.trace(self.queue.now(), || {
            TraceKind::Node(NodeTrace { log, ..state })
        });
    }
}

fn node_trace(id: NodeId, replica: &Replica<SimDisk>) -> NodeTrace {
    let raft = replica.raft();
    NodeTrace {
        n: id,
        up: true,
        role: role_name(raft.role()),
        term: raft.term(),
        vote: raft.vote(),
        commit: raft.commit_index(),
        applied: replica.applied(),
        snap: replica.snapshot_index(),
        voters: raft.membership().voters.iter().copied().collect(),
        log: None,
    }
}

fn log_delta(replica: &Replica<SimDisk>, from: Index) -> LogDelta {
    let raft = replica.raft();
    let from = from.max(raft.first_index());
    LogDelta {
        from,
        entries: raft.entries_from(from).iter().map(Into::into).collect(),
    }
}

/// Fingerprint of what clients can see: the data, but not the session table.
fn state_fingerprint(replica: &Replica<SimDisk>, keys: &[String]) -> u64 {
    let kv = replica.kv();
    let mut f = Fingerprint::default();
    f.mix(kv.len() as u64);
    for key in keys {
        match kv.get(key) {
            Some(value) => f.mix_bytes(value.as_bytes()),
            None => f.mix(u64::MAX),
        }
    }
    f.value()
}
