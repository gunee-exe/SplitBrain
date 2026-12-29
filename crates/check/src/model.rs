use sb_kv::{Op, Reply};
use std::hash::Hash;

/// A sequential, deterministic specification.
pub trait Model {
    type State: Clone + Eq + Hash;
    type Op: PartialEq;
    type Ret: PartialEq;

    fn init(&self) -> Self::State;

    /// Executes `op`. Returns the next state, or `None` if `op` cannot return `ret` in `state`.
    /// An unknown reply (`ret == None`) is always possible.
    fn step(
        &self,
        state: &Self::State,
        op: &Self::Op,
        ret: Option<&Self::Ret>,
    ) -> Option<Self::State>;

    /// Whether `op`, given that it returned `ret`, leaves *every* state it is legal in unchanged.
    /// `false` is always a correct answer; `true` spares the search a lot of work.
    fn is_pure(&self, _op: &Self::Op, _ret: Option<&Self::Ret>) -> bool {
        false
    }
}

/// One key of the key-value store, spelled out: the state is the value. The keys inside the
/// operations are ignored, so a history must be split by key first.
///
/// This is the specification; [`check_kv`](crate::check_kv) uses an equivalent, faster model.
#[derive(Clone, Copy, Debug, Default)]
pub struct KvModel;

impl Model for KvModel {
    type State = Option<String>;
    type Op = Op;
    type Ret = Reply;

    fn init(&self) -> Self::State {
        None
    }

    fn step(&self, state: &Self::State, op: &Op, ret: Option<&Reply>) -> Option<Self::State> {
        let (next, reply) = match op {
            Op::Get { .. } => (state.clone(), Reply::Value(state.clone())),
            Op::Put { value, .. } => (Some(value.clone()), Reply::Done),
            Op::Append { value, .. } => (
                Some(state.as_deref().unwrap_or_default().to_owned() + value),
                Reply::Done,
            ),
            Op::Delete { .. } => (None, Reply::Done),
            Op::Cas { expect, value, .. } if state == expect => {
                (Some(value.clone()), Reply::Swapped(true))
            }
            Op::Cas { .. } => (state.clone(), Reply::Swapped(false)),
        };
        ret.is_none_or(|ret| *ret == reply).then_some(next)
    }

    fn is_pure(&self, op: &Op, ret: Option<&Reply>) -> bool {
        op.is_read() || matches!((op, ret), (Op::Cas { .. }, Some(Reply::Swapped(false))))
    }
}
