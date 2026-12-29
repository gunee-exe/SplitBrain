//! Clients: sequential processes that retry until they get an answer.
//!
//! A client has one operation outstanding and never gives up on it. It keeps the same
//! `(client, seq)` across retries, which is what makes retrying writes safe.
use crate::dice::{Dice, Purpose};
use crate::queue::Micros;
use sb_kv::{Command, Op, Reply, Value};
use sb_raft::NodeId;

const MS: Micros = 1_000;
/// Patience doubles with every timeout, this many times at most.
const MAX_BACKOFF: u32 = 2;

/// The operation a client is waiting for.
#[derive(Clone, Debug)]
pub(crate) struct InFlight {
    /// Position in the recorded history.
    pub history: usize,
    pub cmd: Command,
    first_attempt: u32,
}

#[derive(Debug)]
pub(crate) struct Client {
    pub id: u64,
    /// Whom the next attempt goes to.
    pub target: NodeId,
    /// Where the client is in its walk through the address book. Following a hint is a detour
    /// that leaves this alone: nodes outside the cluster can hint at each other forever.
    walk: NodeId,
    pub in_flight: Option<InFlight>,
    dice: Dice,
    ops: u64,
    keys: u64,
    seq: u64,
    /// Counts attempts over the client's lifetime, so replies to older ones are recognisable.
    attempt: u32,
    /// Timeouts since the operation in flight began.
    timeouts: u32,
    /// What the client believes each key holds; gives its compare-and-swaps a chance.
    believed: Vec<Option<Value>>,
}

impl Client {
    pub fn new(seed: u64, id: u64, ops: u16, keys: u8, nodes: u8) -> Self {
        let dice = Dice::new(seed, Purpose::Operation).sub(id);
        let first = dice.sub(0).between(1, nodes.into());
        Client {
            id,
            target: first,
            walk: first,
            in_flight: None,
            dice,
            ops: ops.into(),
            keys: keys.into(),
            seq: 0,
            attempt: 0,
            timeouts: 0,
            believed: vec![None; keys.into()],
        }
    }

    pub fn is_finished(&self) -> bool {
        self.in_flight.is_none() && self.seq == self.ops
    }

    /// Pause before the next operation. Bursts matter as much as gaps: operations have to
    /// overlap with each other and with the moment things break.
    pub fn think_time(&self) -> Micros {
        let dice = self.dice.sub(self.seq + 1).sub(1);
        if dice.sub(0).percent(50) {
            dice.sub(1).between(0, 2 * MS)
        } else {
            dice.sub(1).between(2 * MS, 40 * MS)
        }
    }

    /// Begins the next operation, to be recorded at `history`.
    pub fn begin(&mut self, history: usize) -> &InFlight {
        debug_assert!(self.in_flight.is_none());
        self.seq += 1;
        self.timeouts = 0;
        let op = self.choose_op();
        self.in_flight.insert(InFlight {
            history,
            cmd: Command {
                client: self.id,
                seq: self.seq,
                op,
            },
            first_attempt: self.attempt + 1,
        })
    }

    fn choose_op(&self) -> Op {
        let dice = self.dice.sub(self.seq).sub(2);
        let slot = dice.sub(0).between(0, self.keys - 1);
        let key = format!("k{slot}");
        // Unique per operation, so that a read identifies the write it saw.
        let value = format!("c{}.{};", self.id, self.seq);
        match dice.sub(1).between(0, 99) {
            0..=39 => Op::Get { key },
            40..=74 => Op::Append { key, value },
            75..=84 => Op::Put { key, value },
            85..=95 => Op::Cas {
                key,
                expect: self.believed[slot as usize].clone(),
                value,
            },
            _ => Op::Delete { key },
        }
    }

    /// Registers a new attempt and returns its number and how long to wait for an answer.
    pub fn next_attempt(&mut self) -> (u32, Micros) {
        self.attempt += 1;
        let dice = self.dice.sub(self.seq).sub(3).sub(self.attempt.into());
        let patience = dice.between(50 * MS, 150 * MS) << self.timeouts.min(MAX_BACKOFF);
        (self.attempt, patience)
    }

    /// Backs off exponentially. Every retry of a write is one more entry in the log, so a
    /// cluster with slow disks would otherwise drown in retries caused by its own slowness.
    pub fn on_timeout(&mut self) {
        self.timeouts += 1;
    }

    /// Without a better idea, asks whoever comes next in the address book.
    pub fn move_on(&mut self, next_after: impl Fn(NodeId) -> NodeId) {
        self.walk = next_after(self.walk);
        self.target = self.walk;
    }

    /// Whether `attempt` is the one the client is currently waiting for.
    pub fn awaits(&self, attempt: u32) -> bool {
        self.in_flight.is_some() && attempt == self.attempt
    }

    /// Handles a success. Any attempt of the current operation will do, because they all
    /// carry the same command. Returns the operation if this answered it.
    pub fn on_ok(&mut self, attempt: u32, reply: &Reply) -> Option<InFlight> {
        let done = self
            .in_flight
            .take_if(|op| (op.first_attempt..=self.attempt).contains(&attempt))?;
        self.learn(&done.cmd.op, reply);
        self.walk = self.target;
        Some(done)
    }

    fn learn(&mut self, op: &Op, reply: &Reply) {
        let value = match (op, reply) {
            (_, Reply::Value(value)) => value.clone(),
            (Op::Put { value, .. }, _) | (Op::Cas { value, .. }, Reply::Swapped(true)) => {
                Some(value.clone())
            }
            (Op::Delete { .. }, _) => None,
            _ => return,
        };
        let slot: usize = op.key()[1..].parse().expect("keys are k<number>");
        self.believed[slot] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        Client::new(1, 1, 100, 2, 3)
    }

    #[test]
    fn the_workload_mixes_all_operations() {
        let mut c = client();
        let mut kinds = [0; 5];
        for i in 0..100 {
            let op = c.begin(i).cmd.op.clone();
            kinds[match op {
                Op::Get { .. } => 0,
                Op::Put { .. } => 1,
                Op::Append { .. } => 2,
                Op::Cas { .. } => 3,
                Op::Delete { .. } => 4,
            }] += 1;
            let (attempt, _) = c.next_attempt();
            c.on_ok(attempt, &Reply::Done).unwrap();
        }
        assert!(kinds.iter().all(|&k| k > 0), "{kinds:?}");
        assert!(c.is_finished());
    }

    #[test]
    fn late_answers_count_for_the_same_operation_only() {
        let mut c = client();
        c.begin(0);
        let (first, _) = c.next_attempt();
        let (second, _) = c.next_attempt();
        assert!(!c.awaits(first) && c.awaits(second));
        assert!(c.on_ok(first, &Reply::Done).is_some());
        c.begin(1);
        c.next_attempt();
        assert!(c.on_ok(second, &Reply::Done).is_none(), "previous op");
    }

    #[test]
    fn patience_grows_with_every_timeout_and_resets_with_the_next_operation() {
        let mut c = client();
        c.begin(0);
        for factor in [1, 2, 4, 4] {
            let (_, patience) = c.next_attempt();
            assert!((50 * MS * factor..=150 * MS * factor).contains(&patience));
            c.on_timeout();
        }
        let (attempt, _) = c.next_attempt();
        c.on_ok(attempt, &Reply::Done);
        c.begin(1);
        assert!(c.next_attempt().1 <= 150 * MS);
    }

    #[test]
    fn misleading_hints_do_not_keep_a_client_from_asking_everybody() {
        let mut c = client();
        let mut asked = std::collections::BTreeSet::new();
        for _ in 0..3 {
            c.move_on(|n| n % 3 + 1);
            asked.insert(c.target);
            c.target = 1; // a hint
        }
        assert_eq!(asked.len(), 3);
    }

    #[test]
    fn swaps_expect_what_the_client_last_saw() {
        let mut c = client();
        let get = Op::Get { key: "k1".into() };
        c.learn(&get, &Reply::Value(Some("v".into())));
        assert_eq!(c.believed[1].as_deref(), Some("v"));
        let cas = Op::Cas {
            key: "k1".into(),
            expect: None,
            value: "w".into(),
        };
        c.learn(&cas, &Reply::Swapped(false));
        assert_eq!(c.believed[1].as_deref(), Some("v"));
        c.learn(&cas, &Reply::Swapped(true));
        assert_eq!(c.believed[1].as_deref(), Some("w"));
    }
}
