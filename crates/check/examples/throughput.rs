//! Measures checking speed on simulator-shaped histories:
//! `cargo run --release -p sb-check --example throughput`.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use sb_check::{check_kv, Verdict};
use sb_kv::Reply;
use std::time::{Duration, Instant};

const HISTORIES: usize = 5_000;
const BUDGET: u64 = 200_000;

fn main() {
    println!("{HISTORIES} histories per row, 8 clients x 25 ops, 4 keys, one thread\n");
    println!("unanswered  kind        histories/s   slowest  linearizable  violation  unknown");
    for lost_percent in [0, 5, 15, 30] {
        let mut rng = Rng(lost_percent);
        let workload = Workload {
            clients: 8,
            ops_per_client: 25,
            keys: 4,
            lost_percent,
        };
        let correct: Vec<_> = (0..HISTORIES)
            .map(|_| linearizable(&mut rng, workload))
            .collect();
        let stale = correct.iter().map(|h| with_stale_read(h)).collect();
        measure(lost_percent, "correct", &correct);
        measure(lost_percent, "stale read", &stale);
    }
}

/// Gives the last get that saw a value the reply of an earlier get on the same key.
fn with_stale_read(history: &[KvOperation]) -> Vec<KvOperation> {
    let mut history = history.to_vec();
    let is_hit = |o: &KvOperation| matches!(o.ret, Some(Reply::Value(Some(_))));
    if let Some(last) = history.iter().rposition(is_hit) {
        let same_key = |o: &&KvOperation| is_hit(o) && o.op.key() == history[last].op.key();
        let old = history.iter().find(same_key).and_then(|o| o.ret.clone());
        history[last].ret = old;
    }
    history
}

fn measure(lost_percent: u64, kind: &str, histories: &Vec<Vec<KvOperation>>) {
    let (mut linearizable, mut violations, mut unknown) = (0, 0, 0);
    let mut slowest = Duration::ZERO;
    let start = Instant::now();
    for history in histories {
        let before = Instant::now();
        match check_kv(history, BUDGET) {
            Verdict::Linearizable { .. } => linearizable += 1,
            Verdict::Violation { .. } => violations += 1,
            Verdict::Unknown { .. } => unknown += 1,
        }
        slowest = slowest.max(before.elapsed());
    }
    let rate = histories.len() as f64 / start.elapsed().as_secs_f64();
    println!(
        "{lost_percent:>9}%  {kind:<10}  {rate:>11.0}  {:>5.1} ms  {linearizable:>12}  {violations:>9}  {unknown:>7}",
        slowest.as_secs_f64() * 1e3,
    );
}
