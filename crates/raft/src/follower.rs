//! Accepting entries and snapshots from the leader.
//!
//! The committed prefix is off limits here: by Leader Completeness a legitimate leader has the
//! same one, so whatever a message says about it is old news and gets skipped, not compared.
use crate::*;

impl Raft {
    pub(crate) fn on_append(
        &mut self,
        from: NodeId,
        (prev_index, prev_term): (Index, Term),
        entries: Vec<Entry>,
        leader_commit: Index,
        seq: u64,
    ) {
        if prev_index > self.commit && self.log.term_at(prev_index) != Some(prev_term) {
            let hint = self.log.conflict_hint(prev_index).max(self.commit);
            return self.reply_to_append(from, false, hint, seq);
        }
        let covered = prev_index + entries.len() as Index;

        if self.cfg.bugs.has(Bug::TruncateAlways) {
            // Correct: remove entries only on an actual conflict. This append may be an old one
            // overtaken by others, whose entries we have acknowledged already.
            self.log.truncate_after(prev_index.max(self.commit));
        }
        for entry in entries.into_iter().filter(|e| e.index > self.commit) {
            match self.log.term_at(entry.index) {
                Some(term) if term == entry.term => continue,
                Some(_) => self.log.truncate_after(entry.index - 1),
                None => {}
            }
            self.log.append(entry);
        }

        // Entries of ours beyond `covered` may still conflict with the leader's. So neither
        // commit them on its word nor claim to match there.
        self.commit = self.commit.max(leader_commit.min(covered));
        self.reply_to_append(from, true, covered.max(self.commit), seq);
    }

    pub(crate) fn on_snapshot(&mut self, from: NodeId, snapshot: Snapshot, seq: u64) {
        let SnapshotMeta {
            last_index,
            last_term,
            ..
        } = snapshot.meta;
        if last_index > self.commit {
            self.commit = last_index;
            // If we hold the last entry it covers, we hold all of them, and what follows may be
            // entries the leader counts on us for. Then it only tells us what is committed.
            if self.log.term_at(last_index) != Some(last_term) {
                self.log.reset_to(snapshot.clone());
                self.delivered = last_index;
                self.out.snapshot = Some(snapshot);
            }
        }
        self.reply_to_append(from, true, self.commit, seq);
    }

    fn reply_to_append(&mut self, to: NodeId, success: bool, match_index: Index, seq: u64) {
        let term = self.term();
        self.send(
            to,
            Message::AppendReply {
                term,
                success,
                match_index,
                seq,
            },
        );
    }
}
