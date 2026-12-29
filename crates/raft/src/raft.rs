//! The node: its state, the inputs it accepts and the work it hands back.
use crate::leader::Leadership;
use crate::log::Log;
use crate::*;
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct Config {
    pub id: NodeId,
    /// The cluster this node was founded with; empty for one that joins later. Must be the same
    /// at every boot, since it is not recorded in the log.
    pub initial_voters: Membership,
    /// Election timeouts are spread over `[election_ticks, 2 * election_ticks)`.
    pub election_ticks: u32,
    pub heartbeat_ticks: u32,
    /// Entries per message.
    pub max_batch: usize,
    pub seed: u64,
    pub bugs: BugSet,
}

pub struct Raft {
    pub(crate) cfg: Config,
    pub(crate) log: Log,
    pub(crate) hard_state: HardState,
    /// What the host was last told to persist.
    saved_hard_state: HardState,
    pub(crate) role: Role,
    pub(crate) leader: Option<NodeId>,
    pub(crate) commit: Index,
    /// Handed to the host for applying.
    pub(crate) delivered: Index,

    /// Ticks since boot. Local time; says nothing about anybody else's.
    pub(crate) clock: u64,
    /// Ticks since this node last had a reason not to campaign.
    pub(crate) election_elapsed: u32,
    /// Campaigns started since the term last changed.
    pub(crate) attempt: u32,
    /// Who granted the (pre-)vote being collected.
    pub(crate) votes: BTreeSet<NodeId>,

    /// Meaningful only while `role` is `Leader`, blank otherwise.
    pub(crate) lead: Leadership,
    /// Output gathered since the last `ready()`.
    pub(crate) out: Ready,
}

impl Raft {
    /// Panics if the restored log has a gap: there is no safe way to go on from that.
    pub fn new(mut cfg: Config, restored: Restored) -> Raft {
        cfg.election_ticks = cfg.election_ticks.max(1);
        cfg.max_batch = cfg.max_batch.max(1);
        let Restored {
            hard_state,
            snapshot,
            entries,
        } = restored;
        let log = Log::new(
            cfg.initial_voters.clone(),
            snapshot.unwrap_or_default(),
            entries,
        );
        Raft {
            commit: log.base(),
            delivered: log.base(),
            log,
            hard_state,
            saved_hard_state: hard_state,
            role: Role::Follower,
            leader: None,
            clock: 0,
            election_elapsed: 0,
            attempt: 0,
            votes: BTreeSet::new(),
            lead: Leadership::default(),
            out: Ready::default(),
            cfg,
        }
    }

    pub fn tick(&mut self) {
        self.clock += 1;
        match self.role {
            Role::Leader => self.tick_leader(),
            _ => self.tick_election(),
        }
    }

    pub fn step(&mut self, from: NodeId, msg: Message) {
        match msg {
            Message::Vote {
                term,
                last_index,
                last_term,
                pre,
            } => {
                self.on_vote(from, term, (last_index, last_term), pre);
            }
            Message::VoteReply { term, granted, pre } => {
                self.on_vote_reply(from, term, granted, pre);
            }
            Message::Append {
                term,
                prev_index,
                prev_term,
                entries,
                commit,
                seq,
            } => {
                if self.accept_leader(from, term, seq) {
                    self.on_append(from, (prev_index, prev_term), entries, commit, seq);
                }
            }
            Message::InstallSnapshot {
                term,
                snapshot,
                seq,
            } => {
                if self.accept_leader(from, term, seq) {
                    self.on_snapshot(from, snapshot, seq);
                }
            }
            Message::AppendReply {
                term,
                success,
                match_index,
                seq,
            } => {
                self.on_append_reply(from, term, success, match_index, seq);
            }
        }
    }

    pub fn propose(&mut self, data: Vec<u8>) -> Result<Index, ProposeError> {
        self.require_leader()?;
        Ok(self.append_own(Payload::Command(data)))
    }

    /// Drops the log prefix covered by a snapshot the host took of its applied state. Snapshots
    /// that are older than the current one or ahead of what was delivered are ignored.
    pub fn compact(&mut self, snapshot: Snapshot) {
        let index = snapshot.meta.last_index;
        if index > self.log.base() && index <= self.delivered {
            self.log.compact(snapshot);
        }
    }

    pub fn has_ready(&self) -> bool {
        self.out != Ready::default()
            || self.log.has_unpersisted()
            || self.commit > self.delivered
            || self.hard_state_to_save() != self.saved_hard_state
            || (self.role == Role::Leader && self.wants_to_send())
    }

    /// Takes all pending work. The host must make it durable before it does anything else that
    /// is visible from outside, see [`Ready`] for the order.
    pub fn ready(&mut self) -> Ready {
        let entries = self.log.take_unpersisted();
        if self.role == Role::Leader {
            // Our own entries count only now that the host has them, see the crate docs.
            self.advance_commit();
        }
        if self.role == Role::Leader {
            // Replicating here rather than in `propose` lets proposals share a message.
            self.replicate();
            self.release_reads();
        }

        let mut ready = std::mem::take(&mut self.out);
        ready.entries = entries;
        ready.committed = self.log.between(self.delivered, self.commit).to_vec();
        self.delivered = self.commit;
        let hard_state = self.hard_state_to_save();
        if hard_state != self.saved_hard_state {
            self.saved_hard_state = hard_state;
            ready.hard_state = Some(hard_state);
        }
        ready
    }

    fn hard_state_to_save(&self) -> HardState {
        if self.cfg.bugs.has(Bug::ForgetVote) {
            // Correct: the vote is as durable as the term, or a restart hands out a second one.
            return HardState {
                vote: None,
                ..self.hard_state
            };
        }
        self.hard_state
    }

    pub(crate) fn require_leader(&self) -> Result<(), ProposeError> {
        match self.role {
            Role::Leader => Ok(()),
            _ => Err(ProposeError::NotLeader { hint: self.leader }),
        }
    }

    pub(crate) fn send(&mut self, to: NodeId, msg: Message) {
        self.out.messages.push((to, msg));
    }

    pub fn id(&self) -> NodeId {
        self.cfg.id
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn term(&self) -> Term {
        self.hard_state.term
    }

    pub fn vote(&self) -> Option<NodeId> {
        self.hard_state.vote
    }

    /// Starts at the snapshot after a boot and catches up once a leader is heard from.
    pub fn commit_index(&self) -> Index {
        self.commit
    }

    pub fn first_index(&self) -> Index {
        self.log.base() + 1
    }

    pub fn last_index(&self) -> Index {
        self.log.last_index()
    }

    pub fn last_term(&self) -> Term {
        self.log.last_term()
    }

    /// The leader of the current term, if known. A leader names itself.
    pub fn leader_hint(&self) -> Option<NodeId> {
        self.leader
    }

    /// The latest configuration in the log, committed or not: the one this node acts on.
    pub fn membership(&self) -> &Membership {
        self.log.membership()
    }

    /// The configuration in force at `index`, for building a snapshot there.
    pub fn membership_at(&self, index: Index) -> Membership {
        self.log.membership_at(index)
    }

    pub fn term_at(&self, index: Index) -> Option<Term> {
        self.log.term_at(index)
    }

    /// All entries from `index` on, starting at `first_index()` if that is later.
    pub fn entries_from(&self, index: Index) -> &[Entry] {
        self.log.from(index)
    }

    /// The next entry this leader will send to `peer`. `None` unless it replicates to `peer`.
    pub fn next_index(&self, peer: NodeId) -> Option<Index> {
        self.lead.peers.get(&peer).map(|p| p.next_index)
    }

    /// What `peer` is known to store. `None` unless this node leads and replicates to `peer`.
    pub fn match_index(&self, peer: NodeId) -> Option<Index> {
        self.lead.peers.get(&peer).map(|p| p.match_index)
    }
}
