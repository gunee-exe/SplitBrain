//! A closed-loop load generator: each client sends its next command when it has the answer to
//! the last. So latencies are honest for this number of clients, but say nothing about what
//! happens when requests arrive faster than they are served.
use crate::args::Addresses;
use crate::client::{Client, Error, Timeouts};
use sb_kv::Op;
use std::fmt;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Load {
    pub clients: usize,
    pub duration: Duration,
    pub value_size: usize,
    pub read_percent: u64,
    pub keys: u64,
}

#[derive(Debug, Default)]
pub struct Report {
    elapsed: Duration,
    /// Latencies, ascending.
    reads: Vec<Duration>,
    writes: Vec<Duration>,
    retries: u64,
    unanswered: u64,
}

/// Fails only if the cluster does not answer to begin with, or turns a command down.
pub fn run(servers: &Addresses, load: &Load) -> Result<Report, Error> {
    let start = Barrier::new(load.clients);
    let parts: Vec<Result<Report, Error>> = thread::scope(|scope| {
        let clients: Vec<_> = (0..load.clients as u64)
            .map(|n| {
                scope.spawn({
                    let start = &start;
                    move || run_client(servers, load, n, start)
                })
            })
            .collect();
        clients
            .into_iter()
            .map(|client| client.join().expect("bench client panicked"))
            .collect()
    });

    let mut total = Report::default();
    for part in parts {
        let part = part?;
        total.elapsed = total.elapsed.max(part.elapsed);
        total.reads.extend(part.reads);
        total.writes.extend(part.writes);
        total.retries += part.retries;
        total.unanswered += part.unanswered;
    }
    total.reads.sort_unstable();
    total.writes.sort_unstable();
    Ok(total)
}

fn run_client(servers: &Addresses, load: &Load, n: u64, start: &Barrier) -> Result<Report, Error> {
    let mut client = Client::new(servers.clone(), Timeouts::default());
    let value = "x".repeat(load.value_size);
    // Finding the leader is not what we want to measure.
    let ready = client.execute(Op::Put {
        key: "bench/0".to_owned(),
        value: value.clone(),
    });
    start.wait();
    ready?;

    let retries_before = client.retries();
    let mut report = Report::default();
    let began = Instant::now();
    let mut choice = n;
    while began.elapsed() < load.duration {
        // Knuth's 64-bit linear congruential generator; the high bits are the good ones.
        choice = choice
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let key = format!("bench/{}", (choice >> 32) % load.keys);
        let read = (choice >> 24) % 100 < load.read_percent;
        let op = if read {
            Op::Get { key }
        } else {
            let value = value.clone();
            Op::Put { key, value }
        };
        let sent = Instant::now();
        match client.execute(op) {
            Ok(_) if read => report.reads.push(sent.elapsed()),
            Ok(_) => report.writes.push(sent.elapsed()),
            Err(Error::Unanswered(_)) => report.unanswered += 1,
            Err(refused) => return Err(refused),
        }
    }
    report.elapsed = began.elapsed();
    report.retries = client.retries() - retries_before;
    Ok(report)
}

/// The smallest value that at least `permille` of 1000 values do not exceed (nearest rank).
/// `sorted` must be ascending. `None` if it is empty.
pub fn percentile<T: Copy>(sorted: &[T], permille: usize) -> Option<T> {
    let rank = (sorted.len() * permille).div_ceil(1000).max(1);
    sorted.get(rank - 1).copied()
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (what, latencies) in [("writes", &self.writes), ("reads", &self.reads)] {
            if latencies.is_empty() {
                continue;
            }
            let rate = latencies.len() as f64 / self.elapsed.as_secs_f64();
            write!(
                f,
                "{what:<6} {:>8} ({rate:.0}/s)  latency ms",
                latencies.len()
            )?;
            let columns = [
                ("p50", 500),
                ("p90", 900),
                ("p99", 990),
                ("p99.9", 999),
                ("max", 1000),
            ];
            for (name, permille) in columns {
                let value = percentile(latencies, permille).expect("not empty");
                write!(f, "  {name} {:.2}", value.as_secs_f64() * 1000.0)?;
            }
            writeln!(f)?;
        }
        write!(
            f,
            "in {:.1} s with {} retries and {} commands unanswered",
            self.elapsed.as_secs_f64(),
            self.retries,
            self.unanswered
        )
    }
}
