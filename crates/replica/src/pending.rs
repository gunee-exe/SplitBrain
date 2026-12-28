//! Requests waiting for the cluster, keyed by what will resolve them.
use sb_kv::Op;
use sb_raft::{Index, ReadReady, Term};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingWrite {
    pub term: Term,
    pub req: u64,
}

/// Proposals waiting for their log entry to be applied.
#[derive(Debug, Default)]
pub(crate) struct PendingWrites(BTreeMap<Index, PendingWrite>);

impl PendingWrites {
    /// Returns the request previously waiting at `index`, whose entry must have been replaced.
    #[must_use]
    pub fn insert(&mut self, index: Index, term: Term, req: u64) -> Option<u64> {
        let old = self.0.insert(index, PendingWrite { term, req });
        old.map(|p| p.req)
    }

    pub fn take(&mut self, index: Index) -> Option<PendingWrite> {
        self.0.remove(&index)
    }

    pub fn take_up_to(&mut self, index: Index) -> Vec<u64> {
        let after = self.0.split_off(&(index + 1));
        let covered = std::mem::replace(&mut self.0, after);
        covered.into_values().map(|p| p.req).collect()
    }
}

/// Reads waiting for leadership to be confirmed, then for the state machine to catch up.
#[derive(Debug, Default)]
pub(crate) struct PendingReads {
    next_ctx: u64,
    unconfirmed: BTreeMap<u64, (u64, Op)>,
    confirmed: BTreeMap<(Index, u64), (u64, Op)>,
}

impl PendingReads {
    /// Returns the context to hand to raft. Contexts are ours rather than the host's request
    /// ids so that a host reusing an id cannot confuse two reads.
    pub fn register(&mut self, req: u64, op: Op) -> u64 {
        let ctx = self.next_ctx;
        self.next_ctx += 1;
        self.unconfirmed.insert(ctx, (req, op));
        ctx
    }

    pub fn abort(&mut self, ctx: u64) -> Option<u64> {
        self.unconfirmed.remove(&ctx).map(|(req, _)| req)
    }

    pub fn confirm(&mut self, read: ReadReady) {
        if let Some(waiting) = self.unconfirmed.remove(&read.ctx) {
            self.confirmed.insert((read.index, read.ctx), waiting);
        }
    }

    /// Reads whose read index has been reached.
    pub fn take_servable(&mut self, applied: Index) -> Vec<(u64, Op)> {
        if self.confirmed.is_empty() {
            return Vec::new();
        }
        let waiting = self.confirmed.split_off(&(applied + 1, 0));
        let servable = std::mem::replace(&mut self.confirmed, waiting);
        servable.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(key: &str) -> Op {
        Op::Get { key: key.into() }
    }

    #[test]
    fn a_replaced_proposal_is_handed_back() {
        let mut w = PendingWrites::default();
        assert_eq!(w.insert(5, 1, 100), None);
        assert_eq!(w.insert(5, 3, 101), Some(100));
        assert_eq!(w.take(5), Some(PendingWrite { term: 3, req: 101 }));
        assert_eq!(w.take(5), None);
    }

    #[test]
    fn a_snapshot_resolves_everything_it_covers() {
        let mut w = PendingWrites::default();
        for index in 1..=5 {
            assert_eq!(w.insert(index, 1, index * 10), None);
        }
        assert_eq!(w.take_up_to(3), [10, 20, 30]);
        assert!(w.take(3).is_none() && w.take(4).is_some());
    }

    #[test]
    fn a_read_waits_for_confirmation_and_for_its_index() {
        let mut r = PendingReads::default();
        let ctx = r.register(7, get("a"));
        assert!(r.take_servable(100).is_empty(), "leadership not confirmed");
        r.confirm(ReadReady { ctx, index: 4 });
        assert!(r.take_servable(3).is_empty(), "state too old");
        assert_eq!(r.take_servable(4), [(7, get("a"))]);
        assert!(r.take_servable(4).is_empty(), "served once");
    }

    #[test]
    fn an_aborted_read_is_never_served() {
        let mut r = PendingReads::default();
        let ctx = r.register(7, get("a"));
        assert_eq!(r.abort(ctx), Some(7));
        r.confirm(ReadReady { ctx, index: 0 });
        assert!(r.take_servable(9).is_empty());
    }
}
