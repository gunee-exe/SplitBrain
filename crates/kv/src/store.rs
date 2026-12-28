//! The state machine: data plus the session table that makes retries harmless.
use crate::snapshot;
use crate::types::{Command, Key, Op, Reply, Value};
use crate::wire;
use std::collections::BTreeMap;

/// What a client was last told. Replicated state, exactly like the data itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    pub seq: u64,
    pub reply: Reply,
}

/// Everything that is replicated, and nothing else.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    pub data: BTreeMap<Key, Value>,
    pub sessions: BTreeMap<u64, Session>,
}

#[derive(Clone, Debug)]
pub struct KvStore {
    state: State,
    dedup: bool,
    snapshot_sessions: bool,
}

impl Default for KvStore {
    /// The correct store: `KvStore::new(true, true)`.
    fn default() -> Self {
        Self::new(true, true)
    }
}

impl KvStore {
    /// Both flags are `true` in a correct store. Clearing one re-introduces a classic mistake:
    /// `dedup` applies retried commands again, `snapshot_sessions` forgets the session table
    /// when a snapshot is taken.
    pub fn new(dedup: bool, snapshot_sessions: bool) -> Self {
        KvStore {
            state: State::default(),
            dedup,
            snapshot_sessions,
        }
    }

    /// Applies a committed command, at most once per `(client, seq)`.
    ///
    /// A repeated `seq` returns the reply of its first application. So does an older one, whose
    /// own reply is no longer known: a client has one command outstanding, so by sending a
    /// higher `seq` it has already stopped listening for the older answer.
    pub fn apply(&mut self, cmd: &Command) -> Reply {
        // Correct behaviour is to always consult the session table.
        if self.dedup {
            if let Some(last) = self.state.sessions.get(&cmd.client) {
                if cmd.seq <= last.seq {
                    return last.reply.clone();
                }
            }
        }
        let reply = self.execute(&cmd.op);
        let session = Session {
            seq: cmd.seq,
            reply: reply.clone(),
        };
        self.state.sessions.insert(cmd.client, session);
        reply
    }

    fn execute(&mut self, op: &Op) -> Reply {
        let data = &mut self.state.data;
        match op {
            Op::Get { .. } => self.read(op),
            Op::Put { key, value } => {
                data.insert(key.clone(), value.clone());
                Reply::Done
            }
            Op::Append { key, value } => {
                data.entry(key.clone()).or_default().push_str(value);
                Reply::Done
            }
            Op::Cas { key, expect, value } => {
                let swap = data.get(key) == expect.as_ref();
                if swap {
                    data.insert(key.clone(), value.clone());
                }
                Reply::Swapped(swap)
            }
            Op::Delete { key } => {
                data.remove(key);
                Reply::Done
            }
        }
    }

    /// Answers a `Get` outside the log. The caller has established that this state is recent
    /// enough (ReadIndex) and that `op` is a read.
    pub fn read(&self, op: &Op) -> Reply {
        debug_assert!(op.is_read(), "{op:?} must go through the log");
        Reply::Value(self.get(op.key()).map(str::to_owned))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.state.data.get(key).map(String::as_str)
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.state.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state.data.is_empty()
    }

    /// A deterministic encoding: equal states give equal bytes on every platform.
    pub fn snapshot(&self) -> Vec<u8> {
        // Correct behaviour is to include the sessions. Without them a node that boots from
        // this snapshot no longer recognises retries of commands the snapshot already contains.
        if self.snapshot_sessions {
            snapshot::encode(&self.state.data, &self.state.sessions)
        } else {
            snapshot::encode(&self.state.data, &BTreeMap::new())
        }
    }

    /// Replaces the whole state. On error the store is left as it was.
    pub fn restore(&mut self, bytes: &[u8]) -> wire::Result<()> {
        self.state = snapshot::decode(bytes)?;
        Ok(())
    }

    /// A stable fingerprint (FNV-1a) of all replicated state, sessions included. Replicas that
    /// applied the same log prefix agree on it.
    pub fn digest(&self) -> u64 {
        snapshot::encode(&self.state.data, &self.state.sessions)
            .iter()
            .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
            })
    }
}
