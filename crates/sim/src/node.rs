//! A machine in the simulated cluster: one replica, its disk, and the process around it.
use crate::disk::SimDisk;
use crate::queue::Micros;
use crate::trace::NodeTrace;
use sb_kv::Command;
use sb_raft::{Index, Message, NodeId, Role, Term};
use sb_replica::{Output, Replica};
use std::collections::VecDeque;

/// Local clock period.
pub(crate) const TICK: Micros = 10_000;

/// How many messages the kernel holds for a process that is not reading. Roughly a socket
/// buffer's worth; beyond that they are dropped.
const INBOX_LIMIT: usize = 512;

/// Something for the process to do.
#[derive(Debug)]
pub(crate) enum Work {
    Tick,
    /// `id` identifies the message in the trace.
    Peer {
        id: u64,
        from: NodeId,
        msg: Message,
    },
    Client {
        req: u64,
        cmd: Command,
    },
    /// An operator's attempt at the membership change of this fault.
    Reconfigure {
        fault: usize,
    },
}

/// Whether a machine has a running process.
pub(crate) enum Power {
    /// A spare that has not joined yet.
    Unborn,
    On(Box<Replica<SimDisk>>),
    /// Crashed; the disk waits for the restart.
    Off(SimDisk),
    /// The process died on its own. It does not come back: the run has already failed.
    Dead,
}

/// What a node has let others see of its durable state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Promise {
    term: Term,
    vote: Option<NodeId>,
    last_term: Term,
    last_index: Index,
}

impl Promise {
    pub fn of(replica: &Replica<SimDisk>) -> Self {
        let raft = replica.raft();
        Promise {
            term: raft.term(),
            vote: raft.vote(),
            last_term: raft.last_term(),
            last_index: raft.last_index(),
        }
    }

    /// Whether the log got shorter for no reason. An entry only has to go if its predecessors are
    /// replaced; the new ones are of another term, or there would be two leaders in one.
    pub fn lost_entries_since(self, before: Promise) -> bool {
        self.last_term == before.last_term && self.last_index < before.last_index
    }

    /// Whether a crash on the way from `before` to `after` can leave this. The hard state and the
    /// log may take the step in separate records, but nothing else lies in between.
    pub fn is_between(self, before: Promise, after: Promise) -> bool {
        let hard_state = |p: Promise| (p.term, p.vote);
        let log_end = |p: Promise| (p.last_term, p.last_index);
        [before, after].map(hard_state).contains(&hard_state(self))
            && [before, after].map(log_end).contains(&log_end(self))
    }
}

impl std::fmt::Display for Promise {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Promise {
            term,
            vote,
            last_term,
            last_index,
        } = self;
        let vote = vote.map_or("nobody".to_owned(), |v| format!("node {v}"));
        write!(
            f,
            "a vote for {vote} in term {term} and a log up to {last_index}@{last_term}"
        )
    }
}

pub(crate) struct Node {
    pub id: NodeId,
    pub power: Power,
    /// Incremented by every boot, so events addressed to an earlier life are recognisable.
    pub life: u32,
    /// Active crash faults; overlapping ones must all heal before the restart.
    pub crashes: u32,
    pub pauses: u32,
    /// Local clock speed, 1000 = real time.
    pub permille: u32,
    /// Output withheld until the running fsync completes. The process blocks meanwhile.
    pub syncing: Option<Output>,
    /// The fsync completed while the process was paused.
    pub sync_landed: bool,
    pub fsyncs: u64,
    /// The clock ticked while the process was not running. Several missed ticks collapse into
    /// one, as with any ordinary timer, so a stalled process does not notice how long it was
    /// away. Leases that trust the local clock fail exactly here.
    pub missed_tick: bool,
    inbox: VecDeque<Work>,
    /// Durable state as of the last step that others could see.
    pub promised: Option<Promise>,
    /// The state whose fsync the last crash interrupted.
    pub interrupted: Option<Promise>,
    /// Leadership last reported to the invariant checks.
    pub led: Option<Term>,
    /// Snapshot index last reported to them.
    pub seen_snapshot: Index,
    /// Last state written to the trace.
    pub traced: Option<NodeTrace>,
}

impl Node {
    pub fn new(id: NodeId, exists: bool) -> Self {
        Node {
            id,
            power: if exists {
                Power::Off(SimDisk::new())
            } else {
                Power::Unborn
            },
            life: 0,
            crashes: 0,
            pauses: 0,
            permille: 1000,
            syncing: None,
            sync_landed: false,
            fsyncs: 0,
            missed_tick: false,
            inbox: VecDeque::new(),
            promised: None,
            interrupted: None,
            led: None,
            seen_snapshot: 0,
            traced: None,
        }
    }

    pub fn replica(&self) -> Option<&Replica<SimDisk>> {
        match &self.power {
            Power::On(replica) => Some(replica),
            _ => None,
        }
    }

    pub fn term(&self) -> Option<Term> {
        self.replica().map(|r| r.raft().term())
    }

    pub fn is_up(&self) -> bool {
        matches!(self.power, Power::On(_))
    }

    /// Whether the process can take work right now.
    pub fn is_ready(&self) -> bool {
        self.is_up() && self.pauses == 0 && self.syncing.is_none()
    }

    /// The replica, if it leads and its state has been released, i.e. is not ahead of what
    /// the rest of the world may know.
    pub fn settled_leader(&self) -> Option<&Replica<SimDisk>> {
        self.replica().filter(|r| {
            let raft = r.raft();
            raft.role() == Role::Leader && self.led == Some(raft.term())
        })
    }

    /// Queues work for a process that is up but not ready. Hands it back if the buffer is full.
    pub fn enqueue(&mut self, work: Work) -> Result<(), Work> {
        match work {
            Work::Tick => self.missed_tick = true,
            work if self.inbox.len() >= INBOX_LIMIT => return Err(work),
            work => self.inbox.push_back(work),
        }
        Ok(())
    }

    /// The next thing to do. Timers fire before queued messages are read.
    pub fn next_work(&mut self) -> Option<Work> {
        if std::mem::take(&mut self.missed_tick) {
            return Some(Work::Tick);
        }
        self.inbox.pop_front()
    }

    /// Everything a power loss takes with it. Returns the unread messages.
    pub fn lose_memory(&mut self) -> VecDeque<Work> {
        let syncing = self.syncing.take();
        self.interrupted = syncing.and_then(|_| self.replica().map(Promise::of));
        self.sync_landed = false;
        self.missed_tick = false;
        self.led = None;
        std::mem::take(&mut self.inbox)
    }

    /// Real time between two ticks of the local clock.
    pub fn tick_interval(&self) -> Micros {
        TICK * 1000 / Micros::from(self.permille)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_ticks_collapse_and_messages_keep_their_order() {
        let mut n = Node::new(1, true);
        for fault in 0..2 {
            n.enqueue(Work::Reconfigure { fault }).unwrap();
            n.enqueue(Work::Tick).unwrap();
        }
        assert!(matches!(n.next_work(), Some(Work::Tick)));
        assert!(matches!(
            n.next_work(),
            Some(Work::Reconfigure { fault: 0 })
        ));
        assert!(matches!(
            n.next_work(),
            Some(Work::Reconfigure { fault: 1 })
        ));
        assert!(n.next_work().is_none());
    }

    #[test]
    fn the_inbox_is_bounded() {
        let mut n = Node::new(1, true);
        for fault in 0..INBOX_LIMIT {
            n.enqueue(Work::Reconfigure { fault }).unwrap();
        }
        assert!(n.enqueue(Work::Reconfigure { fault: 0 }).is_err());
        assert!(n.enqueue(Work::Tick).is_ok());
        assert_eq!(n.lose_memory().len(), INBOX_LIMIT);
    }

    #[test]
    fn an_interrupted_step_is_taken_or_not() {
        let state = |term, vote, last_term, last_index| Promise {
            term,
            vote,
            last_term,
            last_index,
        };
        // The leader of term 5 replaces both of our entries, the last one of term 4, by one of
        // term 2: that is legal, and the log may get shorter and older.
        let (before, after) = (state(5, None, 4, 2), state(5, None, 2, 1));
        assert!(before.is_between(before, after) && after.is_between(before, after));
        assert!(!state(5, None, 1, 1).is_between(before, after));
        // A lone candidate records its vote before its first entry.
        let (before, after) = (state(1, None, 0, 0), state(2, Some(1), 2, 1));
        assert!(state(2, Some(1), 0, 0).is_between(before, after));
        assert!(!state(2, None, 2, 1).is_between(before, after));
        assert!(!state(1, Some(1), 0, 0).is_between(before, after));
    }

    #[test]
    fn a_log_does_not_shrink_within_a_term() {
        let ends_at = |last_term, last_index| Promise {
            term: 9,
            vote: None,
            last_term,
            last_index,
        };
        assert!(ends_at(4, 7).lost_entries_since(ends_at(4, 8)));
        assert!(!ends_at(4, 8).lost_entries_since(ends_at(4, 8)));
        assert!(!ends_at(5, 7).lost_entries_since(ends_at(4, 8)));
        assert!(!ends_at(3, 7).lost_entries_since(ends_at(4, 8)));
    }

    #[test]
    fn a_slow_clock_ticks_less_often() {
        let mut n = Node::new(1, true);
        n.permille = 500;
        assert_eq!(n.tick_interval(), 2 * TICK);
    }
}
