//! Sans-I/O Raft. No clocks, sockets, files, threads or ambient randomness in here:
//! the host feeds inputs in and carries out the returned [`Ready`].
pub mod bugs;
pub mod types;

pub use bugs::{Bug, BugSet};
pub use types::*;
