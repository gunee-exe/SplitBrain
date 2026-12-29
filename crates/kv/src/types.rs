//! Client-visible operations. This file is a cross-crate contract.

pub type Key = String;
pub type Value = String;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Get {
        key: Key,
    },
    Put {
        key: Key,
        value: Value,
    },
    /// Appends to the current value (missing = empty). Double application is visible.
    Append {
        key: Key,
        value: Value,
    },
    /// `expect = None` means "only if absent".
    Cas {
        key: Key,
        expect: Option<Value>,
        value: Value,
    },
    Delete {
        key: Key,
    },
}

impl Op {
    pub fn key(&self) -> &str {
        match self {
            Op::Get { key }
            | Op::Put { key, .. }
            | Op::Append { key, .. }
            | Op::Cas { key, .. }
            | Op::Delete { key } => key,
        }
    }
    pub fn is_read(&self) -> bool {
        matches!(self, Op::Get { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reply {
    Value(Option<Value>),
    /// Put / Append / Delete succeeded.
    Done,
    /// Whether the compare-and-swap took effect.
    Swapped(bool),
}

/// A client command as replicated through the log. `(client, seq)` identifies it across
/// retries; each client has at most one outstanding command and `seq` only grows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Command {
    pub client: u64,
    pub seq: u64,
    pub op: Op,
}
