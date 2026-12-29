//! Linearizable reads without writing to the log (dissertation, section 6.4).
//!
//! A read may be served from any state that includes everything committed when it was issued.
//! The leader knows such an index provided that it still is the leader, and that it has
//! committed something in its term: until then its commit index may lag behind its predecessor's.
use crate::*;

pub(crate) struct PendingRead {
    pub ctx: u64,
    /// Enough to have committed and applied.
    index: Index,
    /// Leadership is confirmed by a quorum answering messages from this number on.
    seq: u64,
}

impl Raft {
    /// Asks for permission to read. `ctx` comes back in `Ready::reads` or `reads_aborted`.
    pub fn read_index(&mut self, ctx: u64) -> Result<(), ProposeError> {
        self.require_leader()?;
        let bugs = self.cfg.bugs;
        // Correct: also cover the no-op of this term, before which everything any earlier
        // leader committed has its place.
        let index = if bugs.has(Bug::ReadBeforeNoop) || bugs.has(Bug::StaleRead) {
            self.commit
        } else {
            self.commit.max(self.lead.term_start)
        };

        // Correct: neither shortcut. Another leader may have been elected without our noticing,
        // and may have committed writes that this read would miss.
        let assume_leadership = bugs.has(Bug::StaleRead)
            || (bugs.has(Bug::LeaseRead)
                // Followers do promise not to replace us for this long after hearing from us,
                // but they measure it with their clocks and from when our message arrived.
                && self.ticks_since_quorum() < u64::from(self.cfg.election_ticks));
        if assume_leadership && index <= self.commit {
            self.out.reads.push(ReadReady { ctx, index });
            return Ok(());
        }

        // All reads issued before the next `ready()` share the round it starts.
        self.lead.reads.push_back(PendingRead {
            ctx,
            index,
            seq: self.lead.seq + 1,
        });
        self.lead.beat = true;
        Ok(())
    }

    pub(crate) fn release_reads(&mut self) {
        // Nothing to confirm is the common case, and also covers having just stepped down.
        if self.lead.reads.is_empty() {
            return;
        }
        let confirmed = self.quorum_reached(u64::MAX, |peer| peer.acked_seq);
        while let Some(read) = self.lead.reads.front() {
            if read.seq > confirmed || read.index > self.commit {
                return;
            }
            self.out.reads.push(ReadReady {
                ctx: read.ctx,
                index: read.index,
            });
            self.lead.reads.pop_front();
        }
    }
}
