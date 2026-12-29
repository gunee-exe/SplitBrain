//! What a leader does: replicate its log, decide what is committed, notice when it is cut off.
use crate::read::PendingRead;
use crate::*;
use std::collections::{BTreeMap, VecDeque};

/// How far a follower may fall behind what was already sent to it, in batches.
const PIPELINE_BATCHES: u64 = 8;

#[derive(Default)]
pub(crate) struct Leadership {
    /// One for every voter except this node.
    pub peers: BTreeMap<NodeId, Peer>,
    /// Index of the no-op this term started with.
    pub term_start: Index,
    /// Number of the last message sent to any follower.
    pub seq: u64,
    pub reads: VecDeque<PendingRead>,
    /// Contact every follower at the next opportunity, even with nothing new to send.
    pub beat: bool,
    heartbeat_elapsed: u32,
}

/// What the leader knows about one follower.
pub(crate) struct Peer {
    /// Everything up to here is known to be stored there.
    pub match_index: Index,
    pub next_index: Index,
    flow: Flow,
    /// Replies to messages numbered lower than this answer questions we no longer ask.
    epoch: u64,
    /// The highest-numbered message it has answered in this term, and when we last heard one.
    pub acked_seq: u64,
    pub acked_at: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Looking for the point where the logs agree. One message at a time carrying one entry:
    /// progress if the guess is right, cheap if it is wrong.
    Probe { waiting: bool },
    /// The logs agree. Send without waiting for replies.
    Stream,
    /// It needs entries we no longer have.
    Snapshot { sent_at: u64 },
}

impl Peer {
    fn new(next_index: Index, epoch: u64, now: u64) -> Peer {
        let flow = Flow::Probe { waiting: false };
        // Starting out as "just heard from" gives it time to answer before it counts as lost.
        Peer {
            match_index: 0,
            next_index,
            flow,
            epoch,
            acked_seq: 0,
            acked_at: now,
        }
    }

    fn has_room(&self, max_batch: u64) -> bool {
        self.next_index - self.match_index <= PIPELINE_BATCHES * max_batch
    }

    fn on_success(&mut self, match_index: Index) {
        self.match_index = self.match_index.max(match_index);
        let resume = self.match_index + 1;
        self.next_index = match self.flow {
            Flow::Stream => self.next_index.max(resume),
            Flow::Probe { .. } | Flow::Snapshot { .. } => resume,
        };
        self.flow = Flow::Stream;
    }

    fn on_mismatch(&mut self, hint: Index, next_epoch: u64) {
        // While a snapshot is on its way, a mismatch is what heartbeats are expected to yield.
        if let Flow::Snapshot { .. } = self.flow {
            return;
        }
        // The hint may lie below the match point, either because messages overtook each other or
        // because the follower's conflicting entries share a term with matching ones.
        let next = self.next_index.min(hint.max(self.match_index) + 1);
        if matches!(self.flow, Flow::Probe { .. }) && next == self.next_index {
            // Nowhere to go, so it lost entries it had acknowledged. Asking again right away
            // would only have the two of us spin; the next heartbeat repeats the question.
            return;
        }
        self.next_index = next;
        self.flow = Flow::Probe { waiting: false };
        self.epoch = next_epoch;
    }
}

impl Raft {
    pub(crate) fn become_leader(&mut self) {
        self.role = Role::Leader;
        self.leader = Some(self.cfg.id);
        self.votes.clear();
        self.lead.term_start = self.log.last_index() + 1;
        self.track_peers();
        // Entries of earlier terms cannot be committed by themselves (see `advance_commit`).
        self.append_own(Payload::Noop);
    }

    /// Makes the set of followers match the current configuration.
    pub(crate) fn track_peers(&mut self) {
        let voters = &self.log.membership().voters;
        self.lead.peers.retain(|id, _| voters.contains(id));
        let (next_index, epoch) = (self.log.last_index() + 1, self.lead.seq + 1);
        for &id in voters.iter().filter(|id| **id != self.cfg.id) {
            let peer = || Peer::new(next_index, epoch, self.clock);
            self.lead.peers.entry(id).or_insert_with(peer);
        }
    }

    pub(crate) fn append_own(&mut self, payload: Payload) -> Index {
        let index = self.log.last_index() + 1;
        self.log.append(Entry {
            term: self.term(),
            index,
            payload,
        });
        index
    }

    pub(crate) fn tick_leader(&mut self) {
        // By now every follower's election timeout would have expired had they not heard from
        // us either, so there is no point in holding on.
        if self.ticks_since_quorum() >= 2 * u64::from(self.cfg.election_ticks) {
            return self.become_follower(self.term());
        }
        self.lead.heartbeat_elapsed += 1;
        if self.lead.heartbeat_elapsed >= self.cfg.heartbeat_ticks {
            self.lead.heartbeat_elapsed = 0;
            self.lead.beat = true;
        }
    }

    /// The highest value that a quorum has reached, with `own` standing for this node. A leader
    /// that is being removed is not a voter, and then does not count.
    pub(crate) fn quorum_reached(&self, own: u64, of_peer: impl Fn(&Peer) -> u64) -> u64 {
        let membership = self.log.membership();
        let value = |id| {
            if id == self.cfg.id {
                own
            } else {
                of_peer(&self.lead.peers[&id])
            }
        };
        let mut values: Vec<u64> = membership.voters.iter().copied().map(value).collect();
        values.sort_unstable_by(|a, b| b.cmp(a));
        values[membership.quorum(self.cfg.bugs) - 1]
    }

    /// Time since a quorum last confirmed our leadership, by our own clock.
    pub(crate) fn ticks_since_quorum(&self) -> u64 {
        self.clock - self.quorum_reached(self.clock, |peer| peer.acked_at)
    }

    pub(crate) fn advance_commit(&mut self) {
        let stored = self.quorum_reached(self.log.persisted(), |peer| peer.match_index);
        if stored <= self.commit {
            return;
        }
        // Correct: count replicas only for entries of our own term. An older entry can be on a
        // majority and still be overwritten (Raft paper, figure 8); it commits implicitly with
        // the first one of ours.
        if self.log.term_at(stored) != Some(self.term()) && !self.cfg.bugs.has(Bug::CommitPriorTerm)
        {
            return;
        }
        self.commit = stored;

        let removed = !self.log.membership().contains(self.cfg.id);
        if removed && self.log.config_index() <= self.commit {
            // Our job is done. Pass on the news first, since we will not send another heartbeat.
            self.lead.beat = true;
            self.replicate();
            self.become_follower(self.term());
        }
    }

    pub(crate) fn on_append_reply(
        &mut self,
        from: NodeId,
        term: Term,
        success: bool,
        match_index: Index,
        seq: u64,
    ) {
        // Only followers we replicate to have a say, not even about the term: a server that was
        // removed must not depose us.
        let Some(peer) = self.lead.peers.get_mut(&from) else {
            return;
        };
        if term > self.hard_state.term {
            return self.become_follower(term);
        }
        if term < self.hard_state.term {
            return;
        }
        // Whatever it says about the log, by answering it recognised us as the leader.
        peer.acked_at = self.clock;
        peer.acked_seq = peer.acked_seq.max(seq);

        if seq >= peer.epoch {
            if !success {
                peer.on_mismatch(match_index, self.lead.seq + 1);
            } else if self.cfg.bugs.has(Bug::OptimisticMatch) && peer.flow == Flow::Stream {
                // Correct: only what this reply covers. More may have been sent since, and lost.
                peer.on_success(peer.next_index - 1);
            } else {
                // A follower can be ahead of us only if a bug let it commit something we lack.
                peer.on_success(match_index.min(self.log.last_index()));
            }
            self.advance_commit();
        }
        self.release_reads();
    }

    pub(crate) fn wants_to_send(&self) -> bool {
        self.lead.beat || self.lead.peers.values().any(|peer| self.is_due(peer))
    }

    fn is_due(&self, peer: &Peer) -> bool {
        match peer.flow {
            Flow::Probe { waiting } => !waiting,
            Flow::Stream => {
                peer.next_index <= self.log.last_index() && peer.has_room(self.max_batch())
            }
            Flow::Snapshot { sent_at } => {
                self.clock - sent_at >= u64::from(self.cfg.election_ticks)
            }
        }
    }

    fn max_batch(&self) -> u64 {
        self.cfg.max_batch as u64
    }

    /// Sends every follower what it is due, and at least something if a heartbeat is.
    pub(crate) fn replicate(&mut self) {
        let beat = std::mem::take(&mut self.lead.beat);
        let mut peers = std::mem::take(&mut self.lead.peers);
        for (&id, peer) in &mut peers {
            let mut contacted = false;
            while self.is_due(peer) {
                self.advance_peer(id, peer);
                contacted = true;
            }
            if beat && !contacted {
                self.send_heartbeat(id, peer);
            }
        }
        self.lead.peers = peers;
    }

    fn advance_peer(&mut self, id: NodeId, peer: &mut Peer) {
        if peer.next_index <= self.log.base() || matches!(peer.flow, Flow::Snapshot { .. }) {
            return self.send_snapshot(id, peer);
        }
        if peer.flow == Flow::Stream {
            peer.next_index = self.send_entries(id, peer.next_index, self.max_batch());
        } else {
            self.send_entries(id, peer.next_index, 1);
            peer.flow = Flow::Probe { waiting: true };
        }
    }

    fn send_heartbeat(&mut self, id: NodeId, peer: &mut Peer) {
        match peer.flow {
            // The previous probe may have been lost, so repeat it.
            Flow::Probe { .. } => self.advance_peer(id, peer),
            // Refers to the last entry sent, so that a gap shows. Should compaction have
            // overtaken this follower it still gets a sign of life and will ask for more.
            Flow::Stream => {
                let next = peer.next_index.max(self.log.base() + 1);
                self.send_entries(id, next, 0);
            }
            // Succeeds as soon as the snapshot has arrived.
            Flow::Snapshot { .. } => {
                self.send_entries(id, self.log.base() + 1, 0);
            }
        }
    }

    /// Sends up to `limit` entries from `next` on and returns the index after the last one.
    fn send_entries(&mut self, to: NodeId, next: Index, limit: u64) -> Index {
        let prev_index = next - 1;
        let prev_term = self
            .log
            .term_at(prev_index)
            .expect("compacted entries go by snapshot");
        let entries = self.log.between(prev_index, prev_index + limit).to_vec();
        let end = next + entries.len() as Index;
        let (term, commit, seq) = (self.term(), self.commit, self.next_seq());
        self.send(
            to,
            Message::Append {
                term,
                prev_index,
                prev_term,
                entries,
                commit,
                seq,
            },
        );
        end
    }

    fn send_snapshot(&mut self, to: NodeId, peer: &mut Peer) {
        let (term, seq) = (self.term(), self.next_seq());
        let snapshot = self.log.snapshot().clone();
        // Not when repeating it: on a slow link the answer to the first copy is as good, and
        // may arrive only after we have sent the next.
        if !matches!(peer.flow, Flow::Snapshot { .. }) {
            peer.epoch = seq;
        }
        peer.flow = Flow::Snapshot {
            sent_at: self.clock,
        };
        self.send(
            to,
            Message::InstallSnapshot {
                term,
                snapshot,
                seq,
            },
        );
    }

    fn next_seq(&mut self) -> u64 {
        self.lead.seq += 1;
        self.lead.seq
    }
}
