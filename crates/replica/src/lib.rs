//! One replica: consensus, write-ahead log and state machine behind a single `handle` call.
//!
//! Host-agnostic: the simulator and the TCP server drive exactly this code. The host owns
//! time, the network and the moment of fsync:
//!
//! ```text
//! let out = replica.handle(input)?;
//! if out.needs_sync { replica.disk_mut().sync()?; replica.synced()?; }
//! send(out.messages); answer(out.replies);      // never before the sync
//! ```
//!
//! After an `Err` the replica's memory and disk may disagree. The only safe reaction is to
//! drop it and [`open`](Replica::open) the disk again.
mod pending;

use pending::{PendingReads, PendingWrites};
use sb_kv::{Command, KvStore, Reply};
use sb_raft::{
    Bug, BugSet, Entry, HardState, Index, Membership, Message, NodeId, Payload, ProposeError, Raft,
    Ready, Role, Snapshot, SnapshotMeta,
};
use sb_storage::{codec, Disk, Wal};
use std::io;

#[derive(Clone, Debug)]
pub enum Input {
    Tick,
    Peer {
        from: NodeId,
        msg: Message,
    },
    /// `req` is chosen by the host and comes back in [`Output::replies`]. It must not be
    /// reused while a request is in flight.
    Client {
        req: u64,
        cmd: Command,
    },
    Reconfig {
        req: u64,
        voters: Membership,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientResult {
    /// Took effect and is durable.
    Ok(Reply),
    /// This node cannot vouch for the request. It may still take effect, so a client must
    /// retry with the same `(client, seq)`.
    NotLeader { hint: Option<NodeId> },
    /// A membership change was refused: another one is in flight, the leader has not committed
    /// in its term yet, or the change touches more than one server.
    Busy,
}

#[derive(Clone, Debug, Default)]
pub struct Output {
    /// The host must sync the disk before releasing `messages` and `replies`.
    pub needs_sync: bool,
    pub messages: Vec<(NodeId, Message)>,
    pub replies: Vec<(u64, ClientResult)>,
    /// For observers such as the simulator's invariant checks: entries applied by this call.
    pub applied: Vec<Entry>,
    /// For observers: the lowest log index this call wrote, truncated or replaced.
    pub log_changed_from: Option<Index>,
}

#[derive(Clone, Debug)]
pub struct ReplicaConfig {
    pub raft: sb_raft::Config,
    /// Applied entries between snapshots; 0 = never.
    pub snapshot_every: u64,
}

pub struct Replica<D: Disk> {
    disk: D,
    wal: Wal,
    raft: Raft,
    kv: KvStore,
    bugs: BugSet,
    snapshot_every: u64,
    /// The hard state on disk, to be carried over into a snapshot segment.
    hard_state: HardState,
    snapshot_index: Index,
    applied: Index,
    writes: PendingWrites,
    reads: PendingReads,
}

impl<D: Disk> Replica<D> {
    /// Boots from whatever `disk` holds; an empty disk is a brand-new node.
    pub fn open(cfg: ReplicaConfig, mut disk: D) -> io::Result<Self> {
        let bugs = cfg.raft.bugs;
        let (wal, restored) = Wal::open(&mut disk, bugs)?;
        let mut kv = KvStore::new(
            !bugs.has(Bug::NoDedup),
            !bugs.has(Bug::SnapshotDropsSessions),
        );
        let mut snapshot_index = 0;
        if let Some(snapshot) = &restored.snapshot {
            restore(&mut kv, snapshot)?;
            snapshot_index = snapshot.meta.last_index;
        }
        Ok(Replica {
            disk,
            wal,
            kv,
            bugs,
            snapshot_every: cfg.snapshot_every,
            hard_state: restored.hard_state,
            snapshot_index,
            applied: snapshot_index,
            writes: PendingWrites::default(),
            reads: PendingReads::default(),
            raft: Raft::new(cfg.raft, restored),
        })
    }

    /// Processes one input to completion. Disk writes are issued but not synced.
    pub fn handle(&mut self, input: Input) -> io::Result<Output> {
        let mut out = Output::default();
        let last_index = self.raft.last_index();
        match input {
            Input::Tick => self.raft.tick(),
            Input::Peer { from, msg } => self.raft.step(from, msg),
            Input::Client { req, cmd } => self.on_client(req, cmd, &mut out),
            Input::Reconfig { req, voters } => {
                let proposed = self.raft.propose_config(voters);
                self.on_proposed(req, proposed, &mut out);
            }
        }
        while self.raft.has_ready() {
            let ready = self.raft.ready();
            self.carry_out(ready, &mut out)?;
        }
        if self.raft.last_index() < last_index {
            // Raft hands over entries, not truncations. It never needs to cut its log without
            // appending something else, but one of the bugs does.
            note_log_change(&mut out, self.raft.last_index() + 1);
        }
        self.maybe_snapshot(&mut out)?;
        if self.bugs.has(Bug::SkipFsync) {
            // Correct behaviour is to hold messages and replies back until the write is durable.
            // The host then never syncs, nor calls `synced`, so a crash silently loses data.
            out.needs_sync = false;
        }
        Ok(out)
    }

    /// The host calls this right after a successful `disk.sync()`, and at no other time: the
    /// log records that the sync happened, and would later take its loss for disk damage.
    pub fn synced(&mut self) -> io::Result<()> {
        self.wal.on_synced(&mut self.disk)
    }

    fn on_client(&mut self, req: u64, cmd: Command, out: &mut Output) {
        if cmd.op.is_read() {
            let ctx = self.reads.register(req, cmd.op);
            if let Err(e) = self.raft.read_index(ctx) {
                self.reads.abort(ctx);
                out.replies.push((req, refusal(e)));
            }
        } else {
            let proposed = self.raft.propose(codec::encode_command(&cmd));
            self.on_proposed(req, proposed, out);
        }
    }

    fn on_proposed(&mut self, req: u64, proposed: Result<Index, ProposeError>, out: &mut Output) {
        match proposed {
            Ok(index) => {
                // A previous request at this index was truncated away with its entry.
                if let Some(lost) = self.writes.insert(index, self.raft.term(), req) {
                    out.replies.push((lost, self.not_leader()));
                }
            }
            Err(e) => out.replies.push((req, refusal(e))),
        }
    }

    /// Executes one batch of work in the order raft requires: persist, then install, apply
    /// and serve. (Sending is up to the host, after the sync.)
    fn carry_out(&mut self, ready: Ready, out: &mut Output) -> io::Result<()> {
        if let Some(hard_state) = ready.hard_state {
            self.hard_state = hard_state;
        }
        if let Some(snapshot) = &ready.snapshot {
            self.install(snapshot, out)?;
        } else if ready.hard_state.is_some() || !ready.entries.is_empty() {
            self.wal
                .append(&mut self.disk, ready.hard_state, &ready.entries)?;
            out.needs_sync = true;
            if let Some(first) = ready.entries.first() {
                note_log_change(out, first.index);
            }
        }
        out.messages.extend(ready.messages);

        for entry in ready.committed {
            self.apply(&entry, out)?;
            out.applied.push(entry);
        }
        for ctx in ready.reads_aborted {
            if let Some(req) = self.reads.abort(ctx) {
                out.replies.push((req, self.not_leader()));
            }
        }
        for read in ready.reads {
            self.reads.confirm(read);
        }
        for (req, op) in self.reads.take_servable(self.applied) {
            out.replies.push((req, ClientResult::Ok(self.kv.read(&op))));
        }
        Ok(())
    }

    fn apply(&mut self, entry: &Entry, out: &mut Output) -> io::Result<()> {
        debug_assert_eq!(entry.index, self.applied + 1, "gap in committed entries");
        let reply = match &entry.payload {
            Payload::Noop | Payload::Config(_) => Reply::Done,
            Payload::Command(bytes) => {
                let cmd = codec::decode_command(bytes).map_err(corrupt)?;
                self.kv.apply(&cmd)
            }
        };
        self.applied = entry.index;
        if let Some(pending) = self.writes.take(entry.index) {
            // The index alone proves nothing: if another leader's entry ended up here, the
            // request we proposed at this index was lost.
            let result = if pending.term == entry.term {
                ClientResult::Ok(reply)
            } else {
                self.not_leader()
            };
            out.replies.push((pending.req, result));
        }
        Ok(())
    }

    /// Adopts a snapshot sent by the leader.
    fn install(&mut self, snapshot: &Snapshot, out: &mut Output) -> io::Result<()> {
        self.persist_snapshot(snapshot, out)?;
        restore(&mut self.kv, snapshot)?;
        self.applied = snapshot.meta.last_index;
        note_log_change(out, self.applied + 1);
        // Their entries may be inside the snapshot or may be gone; we cannot tell.
        for req in self.writes.take_up_to(self.applied) {
            out.replies.push((req, self.not_leader()));
        }
        Ok(())
    }

    fn maybe_snapshot(&mut self, out: &mut Output) -> io::Result<()> {
        if self.snapshot_every == 0 || self.applied - self.snapshot_index < self.snapshot_every {
            return Ok(());
        }
        let snapshot = Snapshot {
            meta: SnapshotMeta {
                last_index: self.applied,
                last_term: self
                    .raft
                    .term_at(self.applied)
                    .expect("an applied entry stays in the log until compacted"),
                membership: self.raft.membership_at(self.applied),
            },
            data: self.kv.snapshot(),
        };
        self.persist_snapshot(&snapshot, out)?;
        self.raft.compact(snapshot);
        Ok(())
    }

    /// Starts a new WAL segment with the snapshot and every log entry after it.
    fn persist_snapshot(&mut self, snapshot: &Snapshot, out: &mut Output) -> io::Result<()> {
        let last_index = snapshot.meta.last_index;
        let tail = self.raft.entries_from(last_index + 1);
        self.wal
            .install_snapshot(&mut self.disk, snapshot, self.hard_state, tail)?;
        self.snapshot_index = last_index;
        out.needs_sync = true;
        Ok(())
    }

    fn not_leader(&self) -> ClientResult {
        ClientResult::NotLeader {
            hint: self.raft.leader_hint(),
        }
    }

    pub fn raft(&self) -> &Raft {
        &self.raft
    }

    pub fn is_leader(&self) -> bool {
        self.raft.role() == Role::Leader
    }

    pub fn kv(&self) -> &KvStore {
        &self.kv
    }

    /// Index of the last entry reflected in [`Replica::kv`].
    pub fn applied(&self) -> Index {
        self.applied
    }

    /// Index covered by the newest snapshot, taken or received; 0 if there is none.
    pub fn snapshot_index(&self) -> Index {
        self.snapshot_index
    }

    pub fn disk(&self) -> &D {
        &self.disk
    }

    pub fn disk_mut(&mut self) -> &mut D {
        &mut self.disk
    }

    pub fn into_disk(self) -> D {
        self.disk
    }
}

fn restore(kv: &mut KvStore, snapshot: &Snapshot) -> io::Result<()> {
    kv.restore(&snapshot.data).map_err(corrupt)
}

fn note_log_change(out: &mut Output, index: Index) {
    out.log_changed_from = Some(out.log_changed_from.map_or(index, |i| i.min(index)));
}

fn refusal(error: ProposeError) -> ClientResult {
    match error {
        ProposeError::NotLeader { hint } => ClientResult::NotLeader { hint },
        ProposeError::ConfigInFlight | ProposeError::InvalidConfig => ClientResult::Busy,
    }
}

fn corrupt(error: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"))
}
