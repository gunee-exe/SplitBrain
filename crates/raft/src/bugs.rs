//! The bug zoo: each variant re-introduces one classic consensus mistake.
//! This enum is a cross-crate contract; `name()` strings appear in URLs and JSON.

macro_rules! bugs {
    ($($(#[doc = $doc:literal])* $variant:ident = $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(u8)]
        pub enum Bug { $($(#[doc = $doc])* $variant),+ }
        impl Bug {
            pub const ALL: &'static [Bug] = &[$(Bug::$variant),+];
            pub fn name(self) -> &'static str { match self { $(Bug::$variant => $name),+ } }
            pub fn describe(self) -> &'static str {
                match self { $(Bug::$variant => concat!($($doc),*).trim_ascii()),+ }
            }
            pub fn from_name(s: &str) -> Option<Bug> { Self::ALL.iter().copied().find(|b| b.name() == s) }
        }
    };
}

bugs! {
    /// Leader commits entries from earlier terms by counting replicas (Raft paper, Figure 8).
    CommitPriorTerm = "commit-prior-term",
    /// The vote is not written to disk, so a restarted node can vote twice in one term.
    ForgetVote = "forget-vote",
    /// Messages are sent before the fsync they depend on.
    SkipFsync = "skip-fsync",
    /// Votes are granted without checking that the candidate's log is up to date.
    VoteStaleLog = "vote-stale-log",
    /// A follower truncates its log on every append, even when nothing conflicts.
    TruncateAlways = "truncate-always",
    /// Half of the cluster counts as a majority when the cluster size is even, or one short of it when odd.
    QuorumOffByOne = "quorum-off-by-one",
    /// The leader trusts what it sent rather than what the follower acknowledged.
    OptimisticMatch = "optimistic-match",
    /// The leader answers reads from local state without confirming it still leads.
    StaleRead = "stale-read",
    /// The leader serves reads under a lease and trusts its own clock.
    LeaseRead = "lease-read",
    /// A new leader serves reads before committing an entry in its own term.
    ReadBeforeNoop = "read-before-noop",
    /// Retried client commands are applied twice.
    NoDedup = "no-dedup",
    /// Snapshots leave out the client session table.
    SnapshotDropsSessions = "snapshot-drops-sessions",
    /// WAL recovery accepts records whose checksum does not match.
    AcceptTornWrites = "accept-torn-writes",
    /// Membership changes may start before the leader commits in its term (the 2015 single-server change bug).
    EarlyReconfig = "early-reconfig",
}

/// A small set of enabled bugs. Empty means correct behaviour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BugSet(u32);

impl BugSet {
    pub const NONE: BugSet = BugSet(0);
    pub fn with(self, bug: Bug) -> Self {
        BugSet(self.0 | 1 << bug as u32)
    }
    pub fn has(self, bug: Bug) -> bool {
        self.0 & (1 << bug as u32) != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn iter(self) -> impl Iterator<Item = Bug> {
        Bug::ALL.iter().copied().filter(move |b| self.has(*b))
    }
}

impl FromIterator<Bug> for BugSet {
    fn from_iter<I: IntoIterator<Item = Bug>>(iter: I) -> Self {
        iter.into_iter().fold(BugSet::NONE, BugSet::with)
    }
}
