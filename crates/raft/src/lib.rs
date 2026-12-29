//! Sans-I/O Raft. No clocks, sockets, files, threads or ambient randomness in here:
//! the host feeds inputs in and carries out the returned [`Ready`].
//!
//! | module        | covers                                                                     |
//! |---------------|----------------------------------------------------------------------------|
//! | `raft`        | the state, message dispatch and the hand-over to the host                   |
//! | `election`    | timers, pre-vote, votes, stepping down                                      |
//! | `leader`      | replication to followers and the commit rule                                |
//! | `follower`    | accepting appends and snapshots                                             |
//! | `read`        | linearizable reads without log writes (ReadIndex)                           |
//! | `reconfigure` | single-server membership changes                                            |
//! | `membership`  | quorum arithmetic                                                          |
//! | `log`         | entries, compaction, and the membership history derived from them           |
//!
//! # Durability
//!
//! The host makes a whole `Ready` durable before acting on the rest of it. So everything in
//! `messages` may assume that everything decided so far is on disk: a vote reply is sent only
//! once the vote is durable, an acknowledgement only once the entries are.
//!
//! The one party that needs no message is the leader itself, when it counts its own copy of an
//! entry towards a commit. It counts entries only from the moment they are handed over in a
//! `Ready`, which is why [`Raft::ready`] is where a single-node cluster commits. An entry can
//! then appear in `entries` and `committed` of the same `Ready`: it is durable by the time it
//! is applied. For the same reason [`Raft::commit_index`] may run ahead of the disk between
//! `ready()` and the end of the host's fsync, and must not be acted on in that window.
pub mod bugs;
pub mod types;

mod election;
mod follower;
mod leader;
mod log;
mod membership;
mod raft;
mod read;
mod reconfigure;

pub use bugs::{Bug, BugSet};
pub use raft::{Config, Raft};
pub use types::*;
