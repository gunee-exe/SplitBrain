//! The one thread that owns the replica.
use crate::connection::ReplyTo;
use crate::disk::FileDisk;
use crate::link::Links;
use crate::log::Log;
use crate::protocol::{Answer, Call, Status};
use sb_raft::{Membership, Message, NodeId, Role, Term};
use sb_replica::{ClientResult, Input, Replica};
use sb_storage::Disk;
use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub const TICK: Duration = Duration::from_millis(10);

/// Inputs handled per fsync. A bound is needed so that a flood cannot hold back the clock and
/// with it the heartbeats.
const MAX_GROUP: usize = 256;

pub enum Event {
    Peer {
        from: NodeId,
        msg: Message,
    },
    /// `id` has connected to us and can be reached at `address`.
    Introduce {
        id: NodeId,
        address: String,
    },
    Call {
        call: Call,
        reply_to: ReplyTo,
    },
}

pub struct Node {
    replica: Replica<FileDisk>,
    links: Links,
    log: Log,
    /// Requests the replica has yet to answer, by the number we gave them.
    waiting: BTreeMap<u64, ReplyTo>,
    next_req: u64,
    logged: Option<View>,
}

/// What must stay in here until the disk is synced.
#[derive(Default)]
struct Outbox {
    needs_sync: bool,
    messages: Vec<(NodeId, Message)>,
    answers: Vec<(ReplyTo, Answer)>,
}

/// The part of the state whose changes are worth a line in the log.
#[derive(Clone, PartialEq)]
struct View {
    role: Role,
    term: Term,
    leader: Option<NodeId>,
    members: Membership,
}

impl Node {
    pub fn new(replica: Replica<FileDisk>, links: Links, log: Log) -> Node {
        Node {
            replica,
            links,
            log,
            waiting: BTreeMap::new(),
            next_req: 0,
            logged: None,
        }
    }

    /// Runs until the disk fails, which leaves the state on it unknown, or all senders are gone.
    pub fn run(mut self, events: &Receiver<Event>) -> io::Result<()> {
        let mut next_tick = Instant::now() + TICK;
        loop {
            let mut outbox = Outbox::default();
            let until_tick = next_tick.saturating_duration_since(Instant::now());
            match events.recv_timeout(until_tick) {
                Ok(first) => {
                    // Group commit: everything that has piled up shares one fsync.
                    self.accept(first, &mut outbox)?;
                    for event in events.try_iter().take(MAX_GROUP - 1) {
                        self.accept(event, &mut outbox)?;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if Instant::now() >= next_tick {
                self.feed(Input::Tick, &mut outbox)?;
                // Ticks missed during a slow fsync are not made up for. A burst of them would
                // look like silence from a leader whose messages are waiting in the channel.
                next_tick = Instant::now() + TICK;
            }
            self.release(outbox)?;
            self.log_changes();
        }
    }

    fn accept(&mut self, event: Event, outbox: &mut Outbox) -> io::Result<()> {
        match event {
            Event::Peer { from, msg } => self.feed(Input::Peer { from, msg }, outbox),
            Event::Introduce { id, address } => {
                // It will try again. Only a failing disk is worth dying for.
                if let Err(e) = self.links.introduce(id, address) {
                    self.log
                        .line(format_args!("cannot open a link to server {id}: {e}"));
                }
                Ok(())
            }
            Event::Call { call, reply_to } => match call {
                Call::Execute(cmd) => {
                    let req = self.wait(reply_to);
                    self.feed(Input::Client { req, cmd }, outbox)
                }
                Call::Status => {
                    let status = Answer::Status(self.status());
                    outbox.answers.push((reply_to, status));
                    Ok(())
                }
                Call::AddMember(id) => {
                    let mut voters = self.replica.raft().membership().clone();
                    voters.voters.insert(id);
                    self.reconfigure(voters, reply_to, outbox)
                }
                Call::RemoveMember(id) => {
                    let mut voters = self.replica.raft().membership().clone();
                    voters.voters.remove(&id);
                    self.reconfigure(voters, reply_to, outbox)
                }
            },
        }
    }

    fn reconfigure(
        &mut self,
        voters: Membership,
        reply_to: ReplyTo,
        outbox: &mut Outbox,
    ) -> io::Result<()> {
        if let Err(answer) = self.check_change(&voters) {
            outbox.answers.push((reply_to, answer));
            return Ok(());
        }
        let req = self.wait(reply_to);
        self.feed(Input::Reconfig { req, voters }, outbox)
    }

    /// Settles what raft either does not know about or cannot tell apart from "try again".
    fn check_change(&self, voters: &Membership) -> Result<(), Answer> {
        let raft = self.replica.raft();
        if raft.role() != Role::Leader {
            let hint = raft.leader_hint();
            return Err(Answer::NotLeader { hint });
        }
        if voters == raft.membership() {
            // Most likely the repetition of a request whose answer was lost.
            let committed = raft.membership_at(raft.commit_index()) == *voters;
            return Err(if committed {
                Answer::Done(sb_kv::Reply::Done)
            } else {
                Answer::Busy
            });
        }
        if voters.voters.is_empty() {
            let why = "the last member cannot be removed";
            return Err(Answer::Refused(why.to_owned()));
        }
        let unreachable = |id: &&NodeId| **id != raft.id() && !self.links.knows(**id);
        if let Some(id) = voters.voters.iter().find(unreachable) {
            // Counting an unreachable server towards the majority would only cost availability.
            return Err(Answer::Refused(format!(
                "server {id} has not contacted this cluster; start it with --join first"
            )));
        }
        Ok(())
    }

    fn wait(&mut self, reply_to: ReplyTo) -> u64 {
        self.next_req += 1;
        self.waiting.insert(self.next_req, reply_to);
        self.next_req
    }

    fn feed(&mut self, input: Input, outbox: &mut Outbox) -> io::Result<()> {
        let output = self.replica.handle(input)?;
        outbox.needs_sync |= output.needs_sync;
        outbox.messages.extend(output.messages);
        for (req, result) in output.replies {
            if let Some(reply_to) = self.waiting.remove(&req) {
                let answer = match result {
                    ClientResult::Ok(reply) => Answer::Done(reply),
                    ClientResult::NotLeader { hint } => Answer::NotLeader { hint },
                    ClientResult::Busy => Answer::Busy,
                };
                outbox.answers.push((reply_to, answer));
            }
        }
        Ok(())
    }

    fn release(&mut self, outbox: Outbox) -> io::Result<()> {
        if outbox.needs_sync {
            self.replica.disk_mut().sync()?;
            self.replica.synced()?;
        }
        for (to, msg) in outbox.messages {
            self.links.send(to, msg);
        }
        for (reply_to, answer) in outbox.answers {
            reply_to.send(answer);
        }
        Ok(())
    }

    fn status(&self) -> Status {
        let raft = self.replica.raft();
        Status {
            id: raft.id(),
            role: raft.role(),
            term: raft.term(),
            leader: raft.leader_hint(),
            commit: raft.commit_index(),
            applied: self.replica.applied(),
            snapshot: self.replica.snapshot_index(),
            members: raft.membership().voters.iter().copied().collect(),
        }
    }

    fn log_changes(&mut self) {
        let raft = self.replica.raft();
        let unchanged = self.logged.as_ref().is_some_and(|v| {
            (v.role, v.term, v.leader) == (raft.role(), raft.term(), raft.leader_hint())
                && v.members == *raft.membership()
        });
        if unchanged {
            return;
        }
        let view = View {
            role: raft.role(),
            term: raft.term(),
            leader: raft.leader_hint(),
            members: raft.membership().clone(),
        };
        if self.logged.as_ref().map(|v| &v.members) != Some(&view.members) {
            let members = &view.members.voters;
            self.log.line(format_args!("members are now {members:?}"));
        }
        let term = view.term;
        match (view.role, view.leader) {
            (Role::Leader, _) => self.log.line(format_args!("LEADER of term {term}")),
            (Role::Follower, Some(leader)) => self
                .log
                .line(format_args!("following server {leader} in term {term}")),
            (Role::Follower, None) => self
                .log
                .line(format_args!("follower without a leader in term {term}")),
            (Role::PreCandidate, _) => self.log.line(format_args!(
                "no leader, asking for support after term {term}"
            )),
            (Role::Candidate, _) => self.log.line(format_args!("candidate in term {term}")),
        }
        self.logged = Some(view);
    }
}
