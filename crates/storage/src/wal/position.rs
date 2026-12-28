//! What the log needs to remember about its own contents to refuse writes that make no sense.
//! Recovery applies the same rules, so it can never return a log with a hole in it.
use sb_raft::{Entry, HardState, Index, Snapshot, Term};

#[derive(Clone, Copy, Debug)]
pub(super) struct Position {
    term: Term,
    snapshot_index: Index,
    last_index: Index,
}

type Result<T> = std::result::Result<T, &'static str>;

impl Position {
    /// Of a log holding exactly this.
    pub fn of(hard: HardState, snapshot: Option<&Snapshot>, entries: &[Entry]) -> Result<Self> {
        let snapshot_index = snapshot.map_or(0, |s| s.meta.last_index);
        let bare = Position {
            term: hard.term,
            snapshot_index,
            last_index: snapshot_index,
        };
        bare.after_batch(None, entries)
    }

    pub fn after_batch(self, hard: Option<HardState>, entries: &[Entry]) -> Result<Self> {
        let term = hard.map_or(self.term, |h| h.term);
        if term < self.term {
            return Err("term goes backwards");
        }
        let mut last_index = self.last_index;
        if let Some(first) = entries.first() {
            if first.index <= self.snapshot_index {
                return Err("entries overlap the snapshot");
            }
            if first.index - 1 > self.last_index {
                return Err("entries leave a gap after the log");
            }
            last_index = first.index - 1;
            for entry in entries {
                if entry.index.checked_sub(1) != Some(last_index) {
                    return Err("entries are not contiguous");
                }
                last_index = entry.index;
            }
        }
        Ok(Position {
            term,
            last_index,
            ..self
        })
    }

    /// Checks that a new checkpoint may take over from this one.
    pub fn superseded_by(self, next: Position) -> Result<Position> {
        if next.term < self.term {
            return Err("term goes backwards");
        }
        if next.snapshot_index < self.snapshot_index {
            return Err("snapshot is older than the current one");
        }
        Ok(next)
    }
}
