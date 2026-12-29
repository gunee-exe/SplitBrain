//! The in-memory log: a snapshot, the entries after it, and what follows from the two.
use crate::{Entry, Index, Membership, Payload, Snapshot, Term};

pub(crate) struct Log {
    /// Everything up to `snapshot.meta.last_index` is compacted away. Index 0 if there is none.
    snapshot: Snapshot,
    entries: Vec<Entry>,
    /// Entries up to here have been handed to the host for persistence.
    persisted: Index,
    /// Every configuration still in the log and the index it took effect at, preceded by the
    /// one in force at the snapshot. A configuration applies from the moment it is appended,
    /// so this must follow truncation exactly.
    configs: Vec<(Index, Membership)>,
    /// The configuration this node was booted with, in force at index 0.
    initial: Membership,
}

impl Log {
    pub fn new(initial: Membership, snapshot: Snapshot, entries: Vec<Entry>) -> Log {
        let mut log = Log {
            snapshot: Snapshot::default(),
            entries: Vec::new(),
            persisted: 0,
            configs: Vec::new(),
            initial,
        };
        log.reset_to(snapshot);
        for entry in entries {
            assert_eq!(entry.index, log.last_index() + 1, "gap in the restored log");
            log.append(entry);
        }
        log.persisted = log.last_index();
        log
    }

    /// Index of the last compacted entry.
    pub fn base(&self) -> Index {
        self.snapshot.meta.last_index
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn last_index(&self) -> Index {
        self.base() + self.entries.len() as Index
    }

    pub fn last_term(&self) -> Term {
        self.entries
            .last()
            .map_or(self.snapshot.meta.last_term, |e| e.term)
    }

    /// `None` beyond the end and inside the compacted prefix. The snapshot's own last index
    /// still has a known term, which is what lets replication continue right after it.
    pub fn term_at(&self, index: Index) -> Option<Term> {
        if index == self.base() {
            return Some(self.snapshot.meta.last_term);
        }
        let position = index.checked_sub(self.base() + 1)?;
        self.entries.get(offset(position)).map(|e| e.term)
    }

    /// The entries from `index` on, or as many of those as are not compacted.
    pub fn from(&self, index: Index) -> &[Entry] {
        let skip = offset(index.saturating_sub(self.base() + 1));
        self.entries.get(skip..).unwrap_or(&[])
    }

    /// Entries in `(after, up_to]`.
    pub fn between(&self, after: Index, up_to: Index) -> &[Entry] {
        let after = after.max(self.base());
        let entries = self.from(after + 1);
        &entries[..entries.len().min(offset(up_to.saturating_sub(after)))]
    }

    pub fn append(&mut self, entry: Entry) {
        debug_assert_eq!(entry.index, self.last_index() + 1);
        if let Payload::Config(membership) = &entry.payload {
            self.configs.push((entry.index, membership.clone()));
        }
        self.entries.push(entry);
    }

    /// Drops everything after `index`, including configurations that never got committed.
    pub fn truncate_after(&mut self, index: Index) {
        self.entries
            .truncate(offset(index.saturating_sub(self.base())));
        self.persisted = self.persisted.min(index);
        self.configs.retain(|(at, _)| *at <= index);
    }

    /// Replaces the prefix that `snapshot` covers.
    pub fn compact(&mut self, snapshot: Snapshot) {
        let index = snapshot.meta.last_index;
        // Our own history is authoritative; the snapshot was built from it.
        let membership = self.membership_at(index);
        self.entries.drain(..offset(index - self.base()));
        self.configs.retain(|(at, _)| *at > index);
        self.configs.insert(0, (index, membership));
        self.snapshot = snapshot;
    }

    /// Discards the whole log in favour of `snapshot`.
    pub fn reset_to(&mut self, snapshot: Snapshot) {
        // The first configuration is not in the log. A node that joined later and compacted
        // before the first configuration entry can only record "unknown" (empty), which then
        // means exactly the initial one.
        let membership = Some(&snapshot.meta.membership).filter(|m| !m.voters.is_empty());
        let membership = membership.unwrap_or(&self.initial).clone();
        self.configs = vec![(snapshot.meta.last_index, membership)];
        self.entries.clear();
        self.persisted = snapshot.meta.last_index;
        self.snapshot = snapshot;
    }

    /// Entries handed over for persistence so far; the only ones that may count as stored here.
    pub fn persisted(&self) -> Index {
        self.persisted
    }

    pub fn has_unpersisted(&self) -> bool {
        self.persisted < self.last_index()
    }

    pub fn take_unpersisted(&mut self) -> Vec<Entry> {
        let entries = self.from(self.persisted + 1).to_vec();
        self.persisted = self.last_index();
        entries
    }

    fn latest_config(&self) -> &(Index, Membership) {
        self.configs
            .last()
            .expect("the base configuration is never removed")
    }

    /// The latest configuration, committed or not.
    pub fn membership(&self) -> &Membership {
        &self.latest_config().1
    }

    /// Where the latest configuration was appended.
    pub fn config_index(&self) -> Index {
        self.latest_config().0
    }

    /// The configuration in force once `index` is applied; for a compacted index, the oldest
    /// one still known.
    pub fn membership_at(&self, index: Index) -> Membership {
        let in_force = self.configs.iter().rev().find(|(at, _)| *at <= index);
        in_force.unwrap_or(&self.configs[0]).1.clone()
    }

    /// Whether a log ending in `(last_index, last_term)` holds everything this one could have
    /// helped to commit (Raft paper, section 5.4.1).
    pub fn is_covered_by(&self, last_index: Index, last_term: Term) -> bool {
        (last_term, last_index) >= (self.last_term(), self.last_index())
    }

    /// Our log does not match at `index`: the last position worth trying before it. Skips the
    /// whole conflicting term, so divergence costs one round trip per term, not per entry.
    pub fn conflict_hint(&self, index: Index) -> Index {
        let Some(term) = self.term_at(index) else {
            return self.last_index();
        };
        let run = self
            .between(self.base(), index)
            .iter()
            .rev()
            .take_while(|e| e.term == term)
            .count();
        index - run as Index
    }
}

/// A distance between indexes as a position in memory. Where that has 32 bits, as in the
/// browser, a plain cast would make a nonsensical index from a corrupted disk look valid.
fn offset(distance: u64) -> usize {
    usize::try_from(distance).unwrap_or(usize::MAX)
}
