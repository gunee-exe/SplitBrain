//! Timers, pre-vote, votes, and changing roles.
//!
//! Two additions to the basic protocol keep a healthy leader in place (dissertation, sections
//! 4.2.3 and 9.6). A node first asks whether it *could* win before it touches its term
//! (pre-vote), and nodes that hear from a leader do not help to replace it (stickiness). They
//! need a counterpart: a leader that cannot reach a majority has to step down by itself, as its
//! followers may go on hearing it and would never challenge it.
use crate::*;

impl Raft {
    pub(crate) fn tick_election(&mut self) {
        self.election_elapsed = self.election_elapsed.saturating_add(1);
        if self.election_elapsed >= self.election_timeout() && self.may_campaign() {
            self.start_pre_vote();
        }
    }

    /// A pure function of the node, its term and the attempt: replays are exact and there is no
    /// random stream that an unrelated event could shift.
    fn election_timeout(&self) -> u32 {
        let n = self.cfg.election_ticks;
        let words = [self.cfg.id, self.term(), u64::from(self.attempt)];
        let hash = words
            .into_iter()
            .fold(self.cfg.seed, |hash, word| mix(hash ^ mix(word)));
        n + (hash % u64::from(n)) as u32
    }

    fn may_campaign(&self) -> bool {
        let (id, config_index) = (self.cfg.id, self.log.config_index());
        if self.log.membership().contains(id) {
            return true;
        }
        // A server whose removal is not known to be committed may be the only one able to finish
        // it: remove the leader from a pair, and the other server lacks the entry that would
        // let it win (dissertation, section 4.2.2).
        config_index > self.commit && self.log.membership_at(config_index - 1).contains(id)
    }

    fn start_pre_vote(&mut self) {
        self.role = Role::PreCandidate;
        self.attempt += 1;
        self.solicit_votes(self.term() + 1);
    }

    fn start_election(&mut self) {
        self.set_term(self.term() + 1);
        self.hard_state.vote = Some(self.cfg.id);
        self.role = Role::Candidate;
        self.solicit_votes(self.term());
    }

    fn solicit_votes(&mut self, term: Term) {
        self.leader = None;
        self.election_elapsed = 0;
        self.votes = [self.cfg.id].into();
        let pre = self.role == Role::PreCandidate;
        let (last_index, last_term) = (self.log.last_index(), self.log.last_term());
        for peer in self.log.membership().voters.clone() {
            if peer != self.cfg.id {
                self.send(
                    peer,
                    Message::Vote {
                        term,
                        last_index,
                        last_term,
                        pre,
                    },
                );
            }
        }
        self.count_votes();
    }

    fn count_votes(&mut self) {
        // Our own vote is among them, but like any other it counts only if we are a voter.
        let voters = &self.log.membership().voters;
        if self.votes.intersection(voters).count() < self.log.membership().quorum(self.cfg.bugs) {
            return;
        }
        match self.role {
            Role::PreCandidate => self.start_election(),
            _ => self.become_leader(),
        }
    }

    pub(crate) fn on_vote(&mut self, from: NodeId, term: Term, last: (Index, Term), pre: bool) {
        if term < self.term() {
            return self.reply_to_vote(from, self.term(), false, pre);
        }
        if self.has_live_leader() {
            // A real request is dropped without adopting its term, or any server that was
            // removed or cut off could depose the leader. If the sender does belong here, the
            // leader finds out about its term from the reply to the next append.
            if pre {
                self.reply_to_vote(from, self.term(), false, pre);
            }
            return;
        }
        if term > self.term() && !pre {
            self.become_follower(term);
        }
        let vote_is_free = match self.vote() {
            _ if term > self.term() => true,
            Some(chosen) => chosen == from,
            None => self.leader.is_none(),
        };
        // Correct: never skip the log check, or a server lacking committed entries can win.
        let log_is_good =
            self.cfg.bugs.has(Bug::VoteStaleLog) || self.log.is_covered_by(last.0, last.1);
        let granted = vote_is_free && log_is_good;
        if granted && !pre {
            self.hard_state.vote = Some(from);
            self.election_elapsed = 0;
        }
        self.reply_to_vote(from, if granted { term } else { self.term() }, granted, pre);
    }

    /// A granted reply names the term that was asked for, a refusal the voter's own.
    fn reply_to_vote(&mut self, to: NodeId, term: Term, granted: bool, pre: bool) {
        self.send(to, Message::VoteReply { term, granted, pre });
    }

    fn has_live_leader(&self) -> bool {
        self.role == Role::Leader
            || (self.leader.is_some() && self.election_elapsed < self.cfg.election_ticks)
    }

    pub(crate) fn on_vote_reply(&mut self, from: NodeId, term: Term, granted: bool, pre: bool) {
        if !granted {
            if term > self.term() {
                self.become_follower(term);
            }
            return;
        }
        let awaited = match self.role {
            Role::PreCandidate => pre && term == self.term() + 1,
            Role::Candidate => !pre && term == self.term(),
            Role::Follower | Role::Leader => false,
        };
        if awaited {
            self.votes.insert(from);
            self.count_votes();
        }
    }

    /// Common to everything only a leader sends. False if the message must go no further.
    pub(crate) fn accept_leader(&mut self, from: NodeId, term: Term, seq: u64) -> bool {
        if term < self.term() {
            // Tells a deposed leader. This is also how a live one learns that a follower came
            // back with a higher term, since `on_vote` hides it.
            let term = self.term();
            self.send(
                from,
                Message::AppendReply {
                    term,
                    success: false,
                    match_index: 0,
                    seq,
                },
            );
            return false;
        }
        if term == self.term() && self.role == Role::Leader {
            // Two leaders in one term: only with one of the election bugs switched on.
            return false;
        }
        if term > self.term() || self.role != Role::Follower {
            self.become_follower(term);
        }
        self.leader = Some(from);
        self.election_elapsed = 0;
        true
    }

    /// Also used to step down within the current term, which keeps the vote.
    pub(crate) fn become_follower(&mut self, term: Term) {
        if self.role == Role::Leader {
            let abandoned = std::mem::take(&mut self.lead).reads;
            self.out
                .reads_aborted
                .extend(abandoned.iter().map(|read| read.ctx));
            self.election_elapsed = 0;
        }
        if term > self.term() {
            self.set_term(term);
        }
        // The election timer keeps running otherwise: learning of a new term alone is no
        // reason to wait, and a hopeless candidate must not be able to hold others back.
        self.role = Role::Follower;
        self.leader = None;
        self.votes.clear();
    }

    fn set_term(&mut self, term: Term) {
        self.hard_state = HardState { term, vote: None };
        self.attempt = 0;
    }
}

/// The finalizer of SplitMix64: a cheap bijection with full avalanche.
fn mix(word: u64) -> u64 {
    let mut z = word.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}
