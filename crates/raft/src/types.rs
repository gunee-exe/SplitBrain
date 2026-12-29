//! Shared vocabulary of the consensus core. This file is a cross-crate contract.
use std::collections::BTreeSet;

pub type NodeId = u64;
pub type Term = u64;
pub type Index = u64;

/// The voting members of the cluster.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Membership {
    pub voters: BTreeSet<NodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Payload {
    /// Appended by every new leader so it can commit in its own term.
    Noop,
    Command(Vec<u8>),
    /// Takes effect as soon as it is appended (single-server changes).
    Config(Membership),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub term: Term,
    pub index: Index,
    pub payload: Payload,
}

/// State that must be durable before any message that depends on it is sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HardState {
    pub term: Term,
    pub vote: Option<NodeId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SnapshotMeta {
    pub last_index: Index,
    pub last_term: Term,
    pub membership: Membership,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Snapshot {
    pub meta: SnapshotMeta,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Message {
    /// `pre = true` is a pre-vote: `term` is the term the sender *would* campaign in.
    Vote {
        term: Term,
        last_index: Index,
        last_term: Term,
        pre: bool,
    },
    VoteReply {
        term: Term,
        granted: bool,
        pre: bool,
    },
    /// `seq` is a leader-local monotonically increasing round number, echoed in the reply;
    /// it is what ReadIndex uses to confirm leadership.
    Append {
        term: Term,
        prev_index: Index,
        prev_term: Term,
        entries: Vec<Entry>,
        commit: Index,
        seq: u64,
    },
    /// On success `match_index` is the last index known to match; on failure it is a
    /// back-tracking hint (the leader should retry from at most `match_index + 1`).
    AppendReply {
        term: Term,
        success: bool,
        match_index: Index,
        seq: u64,
    },
    /// Answered with an `AppendReply`.
    InstallSnapshot {
        term: Term,
        snapshot: Snapshot,
        seq: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Follower,
    PreCandidate,
    Candidate,
    Leader,
}

/// What a node reads back from disk at boot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub hard_state: HardState,
    pub snapshot: Option<Snapshot>,
    /// Contiguous, starting right after the snapshot (or at 1).
    pub entries: Vec<Entry>,
}

/// Work for the host. ORDER MATTERS:
/// 1. persist `snapshot`, `hard_state`, `entries`, and fsync;
/// 2. only then send `messages`;
/// 3. install `snapshot` into the state machine, then apply `committed`, then serve `reads`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ready {
    /// A snapshot received from the leader, to persist and install.
    pub snapshot: Option<Snapshot>,
    pub hard_state: Option<HardState>,
    /// Entries to persist. `entries[0].index` may overlap the durable log: everything
    /// from that index on is replaced.
    pub entries: Vec<Entry>,
    pub messages: Vec<(NodeId, Message)>,
    /// Newly committed entries in index order, each delivered exactly once per boot.
    pub committed: Vec<Entry>,
    /// Reads whose leadership check passed: serve once applied >= `index`.
    pub reads: Vec<ReadReady>,
    /// Read contexts abandoned because leadership was lost; the client must retry.
    pub reads_aborted: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadReady {
    pub ctx: u64,
    pub index: Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposeError {
    NotLeader {
        hint: Option<NodeId>,
    },
    /// A membership change is in flight, or the leader has not committed in its term yet.
    ConfigInFlight,
    /// The change touches more than one server or would empty the cluster.
    InvalidConfig,
}
