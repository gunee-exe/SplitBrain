//! Replicated key-value state machine with exactly-once client sessions.
mod snapshot;
mod store;
pub mod types;
pub mod wire;

pub use store::KvStore;
pub use types::*;
pub use wire::CodecError;
