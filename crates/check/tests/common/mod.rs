//! Shared by the integration tests and the throughput example: terse history builders, random
//! history generators and a deliberately naive reference checker.
#![allow(dead_code)] // each test binary uses its own subset

use sb_check::Operation;
use sb_kv::{Op, Reply};
use std::collections::BTreeMap;

pub type KvOperation = Operation<Op, Reply>;

// ---------------------------------------------------------------------------------------------
// Builders. `op(client, call, done, what)` numbers operations later, in `history`.

pub fn get(key: &str) -> Op {
    Op::Get { key: key.into() }
}
pub fn put(key: &str, value: &str) -> Op {
    Op::Put {
        key: key.into(),
        value: value.into(),
    }
}
pub fn append(key: &str, value: &str) -> Op {
    Op::Append {
        key: key.into(),
        value: value.into(),
    }
}
pub fn delete(key: &str) -> Op {
    Op::Delete { key: key.into() }
}
pub fn cas(key: &str, expect: Option<&str>, value: &str) -> Op {
    Op::Cas {
        key: key.into(),
        expect: expect.map(Into::into),
        value: value.into(),
    }
}
pub fn value(v: &str) -> Reply {
    Reply::Value(Some(v.into()))
}
pub const ABSENT: Reply = Reply::Value(None);

/// An operation that returned.
pub fn ok(client: u64, call: u64, done: u64, op: Op, ret: Reply) -> KvOperation {
    Operation {
        id: 0,
        client,
        op,
        ret: Some(ret),
        call,
        done: Some(done),
    }
}
/// An operation that never returned.
pub fn lost(client: u64, call: u64, op: Op) -> KvOperation {
    Operation {
        id: 0,
        client,
        op,
        ret: None,
        call,
        done: None,
    }
}
/// Numbers the operations 1, 2, 3, ... in the order given.
pub fn history(ops: impl IntoIterator<Item = KvOperation>) -> Vec<KvOperation> {
    ops.into_iter()
        .zip(1..)
        .map(|(op, id)| Operation { id, ..op })
        .collect()
}

pub fn select(history: &[KvOperation], ids: &[u64]) -> Vec<KvOperation> {
    history
        .iter()
        .filter(|o| ids.contains(&o.id))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Reference semantics, written independently of the crate under test.

type Store = BTreeMap<String, String>;

pub fn execute(store: &mut Store, op: &Op) -> Reply {
    match op {
        Op::Get { key } => Reply::Value(store.get(key).cloned()),
        Op::Put { key, value } => {
            store.insert(key.clone(), value.clone());
            Reply::Done
        }
        Op::Append { key, value } => {
            store.entry(key.clone()).or_default().push_str(value);
            Reply::Done
        }
        Op::Delete { key } => {
            store.remove(key);
            Reply::Done
        }
        Op::Cas { key, expect, value } => {
            let hit = store.get(key) == expect.as_ref();
            if hit {
                store.insert(key.clone(), value.clone());
            }
            Reply::Swapped(hit)
        }
    }
}

/// Tries every permutation of every subset that contains all returned operations, giving up on a
/// permutation at its first illegal prefix. No memoisation, no partitioning, no cleverness.
pub fn brute_force(history: &[KvOperation]) -> bool {
    fn extend(history: &[KvOperation], placed: &mut Vec<usize>, store: &Store) -> bool {
        let rest: Vec<usize> = (0..history.len()).filter(|i| !placed.contains(i)).collect();
        if rest.iter().all(|&i| history[i].done.is_none()) {
            return true;
        }
        rest.iter().any(|&i| {
            let op = &history[i];
            let too_early = rest
                .iter()
                .any(|&j| history[j].done.is_some_and(|done| done < op.call));
            let mut store = store.clone();
            let ret = execute(&mut store, &op.op);
            if too_early || op.ret.as_ref().is_some_and(|expected| *expected != ret) {
                return false;
            }
            placed.push(i);
            let found = extend(history, placed, &store);
            placed.pop();
            found
        })
    }
    extend(history, &mut Vec::new(), &Store::new())
}

/// Replays a claimed linearization: every returned operation exactly once, real-time order
/// respected, every reply reproduced.
pub fn assert_valid_order(history: &[KvOperation], order: &[u64]) {
    let position: BTreeMap<u64, usize> = order.iter().copied().zip(0..).collect();
    assert_eq!(
        position.len(),
        order.len(),
        "an operation was linearized twice: {order:?}"
    );
    let mut store = Store::new();
    let mut latest_call = 0;
    for id in order {
        let op = history
            .iter()
            .find(|o| o.id == *id)
            .expect("unknown id in order");
        latest_call = latest_call.max(op.call);
        assert!(
            op.done.is_none_or(|done| latest_call <= done),
            "op {id} is linearized after a later op: {order:?}"
        );
        let ret = execute(&mut store, &op.op);
        assert!(
            op.ret.as_ref().is_none_or(|expected| *expected == ret),
            "op {id} cannot return that in {order:?}"
        );
    }
    for op in history {
        assert!(
            op.done.is_none() || position.contains_key(&op.id),
            "op {} is missing from {order:?}",
            op.id
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Randomness and generators.

/// SplitMix64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Uniform in `0..n`.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn percent(&mut self, p: u64) -> bool {
        self.below(100) < p
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

/// Small random histories with colliding values and colliding timestamps, replies made up. Values
/// include the empty string and strings that are concatenations of one another.
pub fn arbitrary(rng: &mut Rng, max_ops: u64, keys: u64) -> Vec<KvOperation> {
    const VALUES: [&str; 5] = ["", "a", "b", "ab", "aa"];
    let span = 2 + rng.below(12);
    let ops = 1 + rng.below(max_ops);
    history((0..ops).map(|_| {
        let key = format!("k{}", rng.below(keys));
        let v = *rng.pick(&VALUES);
        let maybe = if rng.percent(40) {
            None
        } else {
            Some(*rng.pick(&VALUES))
        };
        let (op, ret) = match rng.below(10) {
            0..=3 => (get(&key), maybe.map_or(ABSENT, value)),
            4 | 5 => (put(&key, v), Reply::Done),
            6 | 7 => (append(&key, v), Reply::Done),
            8 => (cas(&key, maybe, v), Reply::Swapped(rng.percent(50))),
            _ => (delete(&key), Reply::Done),
        };
        let client = 1 + rng.below(3);
        let call = rng.below(span);
        match rng.below(20) {
            0..=3 => lost(client, call, op),
            // Returned, but the reply was not recorded.
            4 => Operation {
                ret: None,
                ..ok(client, call, call + rng.below(span), op, ret)
            },
            _ => ok(client, call, call + rng.below(span), op, ret),
        }
    }))
}

/// Shape of a simulated workload.
#[derive(Clone, Copy)]
pub struct Workload {
    pub clients: u64,
    pub ops_per_client: u64,
    pub keys: u64,
    /// Chance that an operation never returns. It then takes effect late, or never.
    pub lost_percent: u64,
}

/// A history that is linearizable by construction: every operation gets an instant between its
/// call and its return, and the replies come from executing them in that order. Appended and
/// written values are unique, as in the simulator.
pub fn linearizable(rng: &mut Rng, w: Workload) -> Vec<KvOperation> {
    let mut timed = Vec::new(); // (instant of effect, operation)
    for client in 1..=w.clients {
        let mut now = rng.below(1_000);
        for seq in 1..=w.ops_per_client {
            let key = format!("k{}", rng.below(w.keys));
            let fragment = format!("c{client}.{seq};");
            let op = match rng.below(20) {
                0..=8 => get(&key),
                9..=15 => append(&key, &fragment),
                16 | 17 => put(&key, &fragment),
                // The expected value is filled in below, once the state is known.
                18 => cas(&key, None, &fragment),
                _ => delete(&key),
            };
            let call = now;
            let effect = call + rng.below(2_000);
            let done = effect + rng.below(2_000);
            now = done + 1 + rng.below(500);
            if rng.percent(w.lost_percent) {
                let late = effect + rng.below(20_000);
                let instant = if rng.percent(50) { Some(late) } else { None };
                timed.push((instant, lost(client, call, op)));
            } else {
                timed.push((Some(effect), ok(client, call, done, op, Reply::Done)));
            }
        }
    }
    timed.sort_by_key(|(instant, op)| (*instant, op.client, op.call));
    let mut store = Store::new();
    for (instant, operation) in &mut timed {
        if instant.is_none() {
            continue; // never took effect
        }
        if let Op::Cas { key, expect, .. } = &mut operation.op {
            if rng.percent(60) {
                *expect = store.get(key).cloned();
            }
        }
        let ret = execute(&mut store, &operation.op);
        if operation.done.is_some() {
            operation.ret = Some(ret);
        }
    }
    let mut ops: Vec<KvOperation> = timed.into_iter().map(|(_, op)| op).collect();
    ops.sort_by_key(|o| (o.call, o.client));
    history(ops)
}
