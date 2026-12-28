//! Linearizability checking.
//!
//! A history is linearizable if every operation can be given one instant between its call and its
//! return such that executing the operations one by one in that order yields exactly the replies
//! that were observed. [`check_kv`] decides this for histories of the replicated key-value store,
//! and when the answer is no, reports a small contradictory part of the history and says in a
//! sentence what is wrong with it.
//!
//! - [`mod@search`]: the decision procedure, for any [`Model`]. Wing and Gong's backtracking search with
//!   Lowe's memoisation, plus three reductions that keep unanswered operations affordable.
//! - `compact`: a model equivalent to [`KvModel`] with far fewer distinct states.
//! - [`witness`]: which operations may be removed from a history without inventing a
//!   contradiction, and minimisation built on that.
//! - `explain`: from a minimal witness to a sentence.

mod compact;
mod explain;
mod kv;
mod model;
pub mod search;
pub mod witness;

pub use kv::check_kv;
pub use model::{KvModel, Model};
pub use search::{check, Outcome, Search};

/// One client operation as seen from outside: two instants on a common clock, and a reply.
///
/// Operations with touching intervals (`a.done == b.call`) count as concurrent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation<O, R> {
    /// Identifies the operation in a [`Verdict`]; must be unique within a history.
    pub id: u64,
    pub client: u64,
    pub op: O,
    /// `None` if the reply is unknown, which allows any.
    pub ret: Option<R>,
    pub call: u64,
    /// `None` if the operation never returned: it may take effect at any time after `call`, or never.
    pub done: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `order` lists operation ids in a legal order. Operations that never returned and need not
    /// have taken effect are left out.
    Linearizable { order: Vec<u64> },
    Violation {
        /// Ids of a small sub-history that is non-linearizable on its own, in call order. See
        /// [`witness`] for why it proves the same about the whole history.
        culprits: Vec<u64>,
        explanation: String,
    },
    /// The budget ran out after this many configurations.
    Unknown { explored: u64 },
}
