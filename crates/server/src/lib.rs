//! The replica on real sockets and real disks, with nothing but `std`.
//!
//! The simulator is where the protocol is tested. This crate shows that what it tests is a
//! database: the same [`sb_replica::Replica`], driven by a clock, TCP and fsync.
//!
//! ```text
//!  peers ──► connection threads ─┐ bounded  ┌──────────────┐ ──► link threads ──► peers
//!                                ├────────► │ node thread  │
//! clients ─► connection threads ─┘ channel  │ replica+disk │ ──► writer threads ─► clients
//!                                           └──────────────┘
//! ```
//!
//! One thread owns all state, so there are no locks around it and one fsync covers everything
//! that arrived during the previous one. That thread never waits for a socket: what a slow
//! peer or client cannot take is dropped. Raft repairs lost messages, clients retry.
//!
//! # Crashing
//!
//! There is no shutdown procedure. A server is stopped by killing it, and it kills itself when
//! the disk fails, because after a failed write or fsync nobody knows what the disk holds.
//!
//! # Trust
//!
//! There is **no authentication and no encryption**. Anyone who can reach the port can read and
//! write all data, and by posing as a peer also break consensus. Servers listen on localhost
//! unless told otherwise; between machines, use a private network or a tunnel. Malformed input
//! costs the sender its connection and nothing else.
//!
//! # What the chaos test does not show
//!
//! It kills processes, not machines: the page cache survives `kill -9`, so a missing fsync would
//! go unnoticed there. Lost and torn writes are the simulator's job.
//!
//! # Known limits
//!
//! - A snapshot travels as one frame. A store larger than [`frame::MAX_PEER_FRAME`] cannot bring
//!   a lagging server back.
//! - Sessions are never expired: every client id ever used costs memory in every replica.
//! - A connection whose other end vanished without a word (power loss, not a crash) is only
//!   noticed once TCP gives up or the other end returns.
pub mod args;
pub mod bench;
pub mod client;
mod connection;
mod dial;
pub mod disk;
pub mod frame;
pub mod identity;
mod link;
mod log;
mod node;
pub mod protocol;
pub mod server;
