//! An in-memory cluster whose host side follows the `Ready` contract to the letter, and which
//! checks Raft's safety properties after every step.
use sb_raft::*;
use std::collections::{BTreeMap, BTreeSet};

pub const ELECTION_TICKS: u32 = 10;

pub fn members(ids: impl IntoIterator<Item = NodeId>) -> Membership {
    ids.into_iter().collect()
}

pub fn config(id: NodeId, voters: Membership) -> Config {
    Config {
        id,
        initial_voters: voters,
        election_ticks: ELECTION_TICKS,
        heartbeat_ticks: 2,
        max_batch: 64,
        seed: 7,
        bugs: BugSet::NONE,
    }
}

pub fn command(term: Term, index: Index) -> Entry {
    let payload = Payload::Command(format!("{term}.{index}").into_bytes());
    Entry {
        term,
        index,
        payload,
    }
}

/// A log given as the term of each entry, which is how the paper draws them.
pub fn log_of(terms: &[Term]) -> Vec<Entry> {
    (1..)
        .zip(terms)
        .map(|(index, &term)| command(term, index))
        .collect()
}

pub fn terms_of(raft: &Raft) -> Vec<Term> {
    raft.entries_from(raft.first_index())
        .iter()
        .map(|e| e.term)
        .collect()
}

pub fn restored(term: Term, terms: &[Term]) -> Restored {
    Restored {
        hard_state: HardState { term, vote: None },
        snapshot: None,
        entries: log_of(terms),
    }
}

/// Order-sensitive digest of an applied prefix; stands in for a state machine.
fn digest(previous: u64, entry: &Entry) -> u64 {
    let words = match &entry.payload {
        Payload::Noop => vec![1],
        Payload::Command(data) => data.iter().map(|b| 256 + u64::from(*b)).collect(),
        Payload::Config(m) => m.voters.iter().map(|v| 1024 + v).collect(),
    };
    [entry.term, entry.index]
        .into_iter()
        .chain(words)
        .fold(previous, |h, w| {
            (h ^ w).wrapping_mul(0x0100_0000_01b3).rotate_left(23)
        })
}

pub struct Host {
    pub raft: Raft,
    pub cfg: Config,
    pub disk: Restored,
    pub applied: Index,
    pub digest: u64,
    pub reads: Vec<ReadReady>,
    pub aborted: Vec<u64>,
}

impl Host {
    fn boot(cfg: Config, disk: Restored) -> Host {
        let (applied, digest) = disk.snapshot.as_ref().map_or((0, 0), |s| {
            (
                s.meta.last_index,
                u64::from_le_bytes(s.data[..].try_into().unwrap()),
            )
        });
        Host {
            raft: Raft::new(cfg.clone(), disk.clone()),
            cfg,
            disk,
            applied,
            digest,
            reads: Vec::new(),
            aborted: Vec::new(),
        }
    }

    fn persist(&mut self, ready: &Ready) {
        if let Some(snapshot) = &ready.snapshot {
            self.disk.snapshot = Some(snapshot.clone());
            self.disk.entries.clear();
        }
        if let Some(hard_state) = ready.hard_state {
            assert!(
                hard_state.term >= self.disk.hard_state.term,
                "term went backwards"
            );
            self.disk.hard_state = hard_state;
        }
        if let Some(first) = ready.entries.first() {
            let base = self.disk.snapshot.as_ref().map_or(0, |s| s.meta.last_index);
            assert!(first.index > base, "persisting below the snapshot");
            let keep = (first.index - base - 1) as usize;
            assert!(keep <= self.disk.entries.len(), "gap in the durable log");
            self.disk.entries.truncate(keep);
            self.disk.entries.extend_from_slice(&ready.entries);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub from: NodeId,
    pub to: NodeId,
    pub msg: Message,
}

struct Committed {
    entry: Entry,
    /// Term of the node that first reported it committed.
    by_term: Term,
    digest: u64,
}

/// What the cluster as a whole has done. The four safety properties of the paper's Figure 3
/// plus read freshness are judged against this.
#[derive(Default)]
pub struct Ledger {
    committed: Vec<Committed>,
    leaders: BTreeMap<Term, NodeId>,
    /// `(index, term)` to the term of the preceding entry and the payload. Log Matching holds
    /// exactly when this is a function.
    seen: BTreeMap<(Index, Term), (Term, Payload)>,
    /// Read context to the number of entries committed when the read was issued.
    read_floor: BTreeMap<u64, Index>,
    pub violation: Option<String>,
}

impl Ledger {
    pub fn len(&self) -> Index {
        self.committed.len() as Index
    }

    fn report(&mut self, what: String) {
        self.violation.get_or_insert(what);
    }

    fn on_append(&mut self, raft: &Raft, entry: &Entry) {
        let Some(previous) = raft.term_at(entry.index - 1) else {
            return;
        };
        let value = (previous, entry.payload.clone());
        let known = self
            .seen
            .entry((entry.index, entry.term))
            .or_insert_with(|| value.clone());
        if *known != value {
            self.report(format!("log-matching: two histories for {entry:?}"));
        }
    }

    fn on_commit(&mut self, node: NodeId, by_term: Term, entry: &Entry, digest: u64) {
        match self.committed.get(entry.index as usize - 1) {
            None => self.committed.push(Committed {
                entry: entry.clone(),
                by_term,
                digest,
            }),
            Some(c) if c.entry == *entry && c.digest == digest => {}
            Some(c) => {
                let text = format!(
                    "state-machine-safety: {node} has {entry:?}, not {:?}",
                    c.entry
                );
                self.report(text);
            }
        }
    }

    fn on_leader(&mut self, raft: &Raft) {
        let (id, term) = (raft.id(), raft.term());
        match self.leaders.insert(term, id) {
            Some(other) if other != id => {
                self.report(format!(
                    "election-safety: {other} and {id} both lead term {term}"
                ));
            }
            Some(_) => {}
            None => {
                let missing = self.committed.iter().find(|c| {
                    c.by_term < term
                        && c.entry.index >= raft.first_index()
                        && raft.term_at(c.entry.index) != Some(c.entry.term)
                });
                if let Some(c) = missing {
                    let text = format!("leader-completeness: {id} lacks {:?}", c.entry);
                    self.report(text);
                }
            }
        }
    }
}

pub struct Cluster {
    pub hosts: BTreeMap<NodeId, Host>,
    pub down: BTreeSet<NodeId>,
    /// Directed links that lose everything.
    pub cut: BTreeSet<(NodeId, NodeId)>,
    pub wire: Vec<Packet>,
    pub ledger: Ledger,
    /// Percentage of inputs after which the host does not call `ready()` yet, so that the node
    /// takes several in a row. Pseudo-random, from its own stream.
    pub batching: u64,
    pub batching_seed: u64,
}

impl Cluster {
    /// Voters `1..=n`, all with empty logs.
    pub fn new(n: NodeId) -> Cluster {
        Self::with(n, |_| {})
    }

    pub fn with_bug(n: NodeId, bug: Bug) -> Cluster {
        Self::with(n, |cfg| cfg.bugs = BugSet::NONE.with(bug))
    }

    pub fn with(n: NodeId, tweak: impl Fn(&mut Config)) -> Cluster {
        let nodes = (1..=n).map(|id| {
            let mut cfg = config(id, members(1..=n));
            tweak(&mut cfg);
            (cfg, Restored::default())
        });
        Self::from_disks(nodes)
    }

    /// Voters `1..=logs.len()`, with logs given as terms.
    pub fn from_logs(term: Term, logs: &[&[Term]], bugs: BugSet) -> Cluster {
        let n = logs.len() as NodeId;
        Self::from_disks((1..).zip(logs).map(|(id, log)| {
            (
                Config {
                    bugs,
                    ..config(id, members(1..=n))
                },
                restored(term, log),
            )
        }))
    }

    pub fn from_disks(nodes: impl IntoIterator<Item = (Config, Restored)>) -> Cluster {
        Cluster {
            hosts: nodes
                .into_iter()
                .map(|(cfg, disk)| (cfg.id, Host::boot(cfg, disk)))
                .collect(),
            down: BTreeSet::new(),
            cut: BTreeSet::new(),
            wire: Vec::new(),
            ledger: Ledger::default(),
            batching: 0,
            batching_seed: 0,
        }
    }

    /// Adds a blank server that waits to be contacted by a leader.
    pub fn join(&mut self, id: NodeId) {
        let bugs = self.hosts[&1].cfg.bugs;
        let cfg = Config {
            bugs,
            ..config(id, Membership::default())
        };
        self.hosts.insert(id, Host::boot(cfg, Restored::default()));
    }

    pub fn raft(&self, id: NodeId) -> &Raft {
        &self.hosts[&id].raft
    }

    pub fn ids(&self) -> Vec<NodeId> {
        self.hosts.keys().copied().collect()
    }

    // --- one input, then the host's side of the contract -------------------------------------

    pub fn tick(&mut self, id: NodeId) {
        self.input(id, Raft::tick);
    }

    pub fn step(&mut self, p: Packet) {
        self.input(p.to, |raft| raft.step(p.from, p.msg));
    }

    pub fn propose(&mut self, id: NodeId, data: &str) -> Result<Index, ProposeError> {
        self.input(id, |raft| raft.propose(data.into()))
    }

    pub fn propose_config(
        &mut self,
        id: NodeId,
        voters: impl IntoIterator<Item = NodeId>,
    ) -> Result<Index, ProposeError> {
        let membership = members(voters);
        self.input(id, |raft| raft.propose_config(membership))
    }

    pub fn read(&mut self, id: NodeId, ctx: u64) -> Result<(), ProposeError> {
        self.ledger.read_floor.insert(ctx, self.ledger.len());
        self.input(id, |raft| raft.read_index(ctx))
    }

    pub fn input<T>(&mut self, id: NodeId, f: impl FnOnce(&mut Raft) -> T) -> T {
        let result = f(&mut self.hosts.get_mut(&id).unwrap().raft);
        let lcg = self.batching_seed.wrapping_mul(0x5851_f42d_4c95_7f2d);
        self.batching_seed = lcg.wrapping_add(0x1405_7b7e_f767_814f);
        if (self.batching_seed >> 40) % 100 >= self.batching {
            self.process_ready(id, true);
        }
        result
    }

    /// Carries out `Ready` in the prescribed order. With `send == false` the node "crashes"
    /// between its fsync and its first message.
    pub fn process_ready(&mut self, id: NodeId, send: bool) {
        let host = self.hosts.get_mut(&id).unwrap();
        while host.raft.has_ready() {
            let ready = host.raft.ready();
            host.persist(&ready);
            for entry in &ready.entries {
                self.ledger.on_append(&host.raft, entry);
            }
            if send {
                let packets = ready.messages.into_iter();
                self.wire
                    .extend(packets.map(|(to, msg)| Packet { from: id, to, msg }));
            }
            if let Some(snapshot) = &ready.snapshot {
                assert!(
                    snapshot.meta.last_index > host.applied,
                    "snapshot from the past"
                );
                host.applied = snapshot.meta.last_index;
                host.digest = u64::from_le_bytes(snapshot.data[..].try_into().unwrap());
            }
            for entry in &ready.committed {
                assert_eq!(entry.index, host.applied + 1, "committed out of order");
                host.applied = entry.index;
                host.digest = digest(host.digest, entry);
                self.ledger
                    .on_commit(id, host.raft.term(), entry, host.digest);
            }
            for read in &ready.reads {
                assert!(read.index <= host.applied, "read released too early");
                if host.applied < self.ledger.read_floor[&read.ctx] {
                    let text = format!("stale-read: {id} served {} at {}", read.ctx, host.applied);
                    self.ledger.report(text);
                }
            }
            host.reads.extend(ready.reads);
            host.aborted.extend(ready.reads_aborted);
        }
        if host.raft.role() == Role::Leader {
            self.ledger.on_leader(&host.raft);
        }
    }

    // --- faults ------------------------------------------------------------------------------

    pub fn crash(&mut self, id: NodeId) {
        self.down.insert(id);
    }

    /// Boots from what is on disk, whether or not the node was marked as down.
    pub fn restart(&mut self, id: NodeId) {
        self.down.remove(&id);
        let host = self.hosts.remove(&id).unwrap();
        self.hosts.insert(id, Host::boot(host.cfg, host.disk));
    }

    pub fn isolate(&mut self, id: NodeId) {
        for other in self.ids() {
            self.cut_between(id, other);
        }
    }

    pub fn cut_between(&mut self, a: NodeId, b: NodeId) {
        self.cut.extend([(a, b), (b, a)]);
    }

    pub fn heal(&mut self) {
        self.cut.clear();
    }

    pub fn compact(&mut self, id: NodeId) {
        self.process_ready(id, true);
        let host = self.hosts.get_mut(&id).unwrap();
        let last_index = host.applied;
        let meta = SnapshotMeta {
            last_index,
            last_term: host.raft.term_at(last_index).unwrap(),
            membership: host.raft.membership_at(last_index),
        };
        let snapshot = Snapshot {
            meta,
            data: host.digest.to_le_bytes().to_vec(),
        };
        host.raft.compact(snapshot.clone());
        host.disk.entries = host.raft.entries_from(last_index + 1).to_vec();
        host.disk.snapshot = Some(snapshot);
        self.process_ready(id, true);
    }

    // --- driving -----------------------------------------------------------------------------

    pub fn passes(&self, p: &Packet) -> bool {
        self.hosts.contains_key(&p.to)
            && !self.down.contains(&p.to)
            && !self.cut.contains(&(p.from, p.to))
    }

    /// Delivers in FIFO order until nothing is in flight.
    pub fn settle(&mut self) {
        for _ in 0..100_000 {
            if self.wire.is_empty() {
                return;
            }
            let packet = self.wire.remove(0);
            if self.passes(&packet) {
                self.step(packet);
            }
        }
        panic!("the cluster never goes quiet");
    }

    /// Everybody's clock advances in lockstep, with an instant network.
    pub fn run(&mut self, ticks: u32) {
        for _ in 0..ticks {
            for id in self.ids() {
                if !self.down.contains(&id) {
                    self.tick(id);
                }
            }
            self.settle();
        }
    }

    /// Makes the others forget their leader, then lets `id` campaign until it wins.
    pub fn elect(&mut self, id: NodeId) {
        self.campaign(id);
        assert_eq!(self.raft(id).role(), Role::Leader, "{id} cannot win");
        self.settle();
    }

    /// Like `elect`, but leaves the new leader's messages on the wire and may fail.
    pub fn campaign(&mut self, id: NodeId) {
        for other in self.ids() {
            if other != id && self.raft(other).role() != Role::Leader {
                for _ in 0..ELECTION_TICKS {
                    self.tick(other);
                }
            }
        }
        self.wire.clear();
        for _ in 0..8 * ELECTION_TICKS {
            self.tick(id);
            while self.raft(id).role() != Role::Leader && !self.wire.is_empty() {
                let packet = self.wire.remove(0);
                if self.passes(&packet) {
                    self.step(packet);
                }
            }
            if self.raft(id).role() == Role::Leader {
                return;
            }
        }
    }

    pub fn leader(&self) -> Option<NodeId> {
        let up = self
            .hosts
            .values()
            .filter(|h| !self.down.contains(&h.raft.id()));
        let leaders = up.filter(|h| h.raft.role() == Role::Leader);
        leaders.max_by_key(|h| h.raft.term()).map(|h| h.raft.id())
    }

    pub fn assert_safe(&self) {
        assert_eq!(self.ledger.violation, None);
    }

    pub fn assert_violation(&self, rule: &str) {
        let found = self.ledger.violation.as_deref();
        assert!(
            found.is_some_and(|v| v.starts_with(rule)),
            "wanted {rule}, got {found:?}"
        );
    }
}

/// Runs one input against a lone node and returns everything it wants done.
pub fn drive(raft: &mut Raft, f: impl FnOnce(&mut Raft)) -> Ready {
    f(raft);
    let ready = raft.ready();
    assert!(!raft.has_ready(), "one ready() must drain everything");
    ready
}

pub fn append(term: Term, prev: (Index, Term), entries: Vec<Entry>, commit: Index) -> Message {
    let (prev_index, prev_term) = prev;
    Message::Append {
        term,
        prev_index,
        prev_term,
        entries,
        commit,
        seq: 1,
    }
}

/// The single `AppendReply` in a `Ready`, as `(term, success, match_index)`.
pub fn append_reply(ready: &Ready) -> (Term, bool, Index) {
    match ready.messages[..] {
        [(
            _,
            Message::AppendReply {
                term,
                success,
                match_index,
                ..
            },
        )] => (term, success, match_index),
        ref other => panic!("expected one append reply, got {other:?}"),
    }
}
