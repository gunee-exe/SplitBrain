//! Clients that keep a record.
use crate::rng::Rng;
use sb_check::Operation;
use sb_kv::{Op, Reply};
use sb_server::args::Addresses;
use sb_server::client::{Client, Error, Timeouts};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Keys in use at a time: few, so that clients get in each other's way.
const KEYS: u64 = 3;
/// After this long all move on to fresh keys, which bounds the size of what the checker has to
/// untangle and of the values that appends pile up.
const KEY_LIFETIME: Duration = Duration::from_millis(500);

const TIMEOUTS: Timeouts = Timeouts {
    // Shorter than an election: writers must reach the next leader while the last one still
    // believes in itself, or nobody could tell that its answers are out of date.
    attempt: Duration::from_millis(150),
    // Short enough for some commands to be given up, with their outcome unknown.
    total: Duration::from_millis(1500),
};

#[derive(Default)]
pub struct Recording {
    pub operations: Vec<Operation<Op, Reply>>,
    /// How often a client had to repeat itself.
    pub retries: u64,
}

pub struct Workload {
    began: Instant,
    stop: Arc<AtomicBool>,
    clients: Vec<JoinHandle<Recording>>,
}

impl Workload {
    pub fn start(servers: Addresses, clients: u64, seed: u64) -> Workload {
        let began = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let clients = (1..=clients)
            .map(|id| {
                let recorder = Recorder::new(id, began, &servers, TIMEOUTS);
                let stop = Arc::clone(&stop);
                let rng = Rng::new(seed ^ id << 32);
                thread::spawn(move || recorder.work(rng, &stop))
            })
            .collect();
        Workload {
            began,
            stop,
            clients,
        }
    }

    /// Stops the clients, then reads every key once more: a command applied twice after the last
    /// regular read of a key would otherwise go unseen. These reads must succeed.
    pub fn finish(self, servers: &Addresses) -> Recording {
        self.stop.store(true, Ordering::Relaxed);
        let mut total = Recording::default();
        let reader_id = self.clients.len() as u64 + 1;
        for client in self.clients {
            let part = client.join().expect("client panicked");
            total.operations.extend(part.operations);
            total.retries += part.retries;
        }

        let operations = total.operations.iter();
        let keys: BTreeSet<String> = operations.map(|o| o.op.key().to_owned()).collect();
        let mut reader = Recorder::new(reader_id, self.began, servers, Timeouts::default());
        for key in keys {
            let reply = reader.execute(Op::Get { key });
            assert!(reply.is_some(), "a healthy cluster did not answer");
        }
        total.operations.extend(reader.operations);
        total
    }
}

struct Recorder {
    id: u64,
    /// The common zero of all recorded times. `Instant` is monotonic and the same in all threads.
    began: Instant,
    client: Client,
    operations: Vec<Operation<Op, Reply>>,
}

impl Recorder {
    fn new(id: u64, began: Instant, servers: &Addresses, timeouts: Timeouts) -> Recorder {
        Recorder {
            id,
            began,
            client: Client::new(servers.clone(), timeouts),
            operations: Vec::new(),
        }
    }

    fn work(mut self, mut rng: Rng, stop: &AtomicBool) -> Recording {
        // Some clients only read. The others soon notice when they are talking to a deposed leader,
        // as their writes hang. These stay with it for as long as it answers, right or wrong.
        let kinds = if self.id.is_multiple_of(3) { 40 } else { 100 };
        // What this client last saw under each key, to have swaps that succeed.
        let mut seen: BTreeMap<String, Option<String>> = BTreeMap::new();
        while !stop.load(Ordering::Relaxed) {
            let generation = self.began.elapsed().as_millis() / KEY_LIFETIME.as_millis();
            let key = format!("k{generation}.{}", rng.below(KEYS));
            // Unique, so that a value tells which commands made it, and how often.
            let value = format!("{}.{};", self.id, self.operations.len());
            let op = match rng.below(kinds) {
                0..40 => Op::Get { key },
                40..75 => Op::Append { key, value },
                75..88 => Op::Cas {
                    expect: seen.get(&key).cloned().flatten(),
                    key,
                    value,
                },
                88..95 => Op::Put { key, value },
                _ => Op::Delete { key },
            };
            let key = op.key().to_owned();
            if let Some(Reply::Value(value)) = self.execute(op) {
                seen.insert(key, value);
            }
            thread::sleep(Duration::from_millis(rng.below(3)));
        }
        Recording {
            retries: self.client.retries(),
            operations: self.operations,
        }
    }

    /// `None` if the outcome is unknown, which is then on record as such.
    fn execute(&mut self, op: Op) -> Option<Reply> {
        // The recorded interval must contain the real one, or the checker would see orders that
        // were none: hence the clock is read before anything else and after everything else.
        let call = self.now();
        let result = self.client.execute(op.clone());
        let returned = self.now();
        let (ret, done) = match result {
            Ok(reply) => (Some(reply), Some(returned)),
            Err(Error::Unanswered(_)) => (None, None),
            Err(Error::Refused(why)) => panic!("{op:?} was refused: {why}"),
        };
        self.operations.push(Operation {
            id: self.id * 1_000_000 + self.operations.len() as u64,
            client: self.id,
            op,
            ret: ret.clone(),
            call,
            done,
        });
        ret
    }

    fn now(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_micros()).expect("fits for 584,000 years")
    }
}

impl fmt::Display for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = self.operations.len();
        let answered = self.operations.iter().filter(|o| o.ret.is_some()).count();
        write!(
            f,
            "{all} operations, {answered} answered, {} unknown, {} retries",
            all - answered,
            self.retries
        )
    }
}
