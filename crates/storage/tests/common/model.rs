//! What the log should contain, computed the obvious way.
use sb_raft::{Entry, HardState, Membership, Payload, Restored, Snapshot, SnapshotMeta};
use sb_storage::{Disk, Wal};
use std::io;

#[derive(Clone, Debug)]
pub enum Step {
    Append(Option<HardState>, Vec<Entry>),
    Snapshot(Snapshot, HardState, Vec<Entry>),
}

impl Step {
    pub fn run<D: Disk>(&self, wal: &mut Wal, disk: &mut D) -> io::Result<()> {
        match self {
            Step::Append(hard, entries) => wal.append(disk, *hard, entries),
            Step::Snapshot(snap, hard, tail) => wal.install_snapshot(disk, snap, *hard, tail),
        }
    }

    pub fn apply(&self, state: &Restored) -> Restored {
        match self.clone() {
            Step::Append(hard, entries) => {
                let mut next = state.clone();
                next.hard_state = hard.unwrap_or(next.hard_state);
                if let Some(first) = entries.first() {
                    next.entries.retain(|e| e.index < first.index);
                    next.entries.extend(entries);
                }
                next
            }
            Step::Snapshot(snapshot, hard_state, entries) => Restored {
                hard_state,
                snapshot: Some(snapshot),
                entries,
            },
        }
    }
}

pub fn hard(term: u64, vote: Option<u64>) -> HardState {
    HardState { term, vote }
}

/// Entries `first..first + data.len()`, one per letter.
pub fn entries(term: u64, first: u64, data: &str) -> Vec<Entry> {
    (first..)
        .zip(data.bytes())
        .map(|(index, b)| Entry {
            term,
            index,
            payload: Payload::Command(vec![b]),
        })
        .collect()
}

pub fn snapshot(last_index: u64, last_term: u64) -> Snapshot {
    Snapshot {
        meta: SnapshotMeta {
            last_index,
            last_term,
            membership: Membership {
                voters: [1, 2].into(),
            },
        },
        data: format!("s{last_index}").into_bytes(),
    }
}
