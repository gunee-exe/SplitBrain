//! Real processes, real sockets, real files, and `kill -9`.
//!
//! * `cluster`: starts, kills and restarts servers
//! * `proxy`: the network between them, which can be cut
//! * `nemesis`: does all of that at random while
//! * `workload`: clients write down what they were told, for `sb-check` to judge
//! * `live`: single behaviours that take a running server to see
//!
//! `SB_CHAOS_SECONDS` sets the length of each run (default 8), `SB_CHAOS_SEED` the choice of
//! faults. A seed fixes which faults happen, but not how they interleave with the servers: that
//! kind of replay is what the simulator is for.
//!
//! Killing a process does not test fsync. What it wrote is in the page cache and survives, so a
//! server that never syncs passes. Losing unsynced data is, again, the simulator's job.
mod cluster;
mod live;
mod nemesis;
mod proxy;
mod rng;
mod workload;

use cluster::Cluster;
use nemesis::{Change, Nemesis};
use rng::Rng;
use sb_check::{check_kv, Verdict};
use sb_kv::{Op, Reply};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use workload::{Recording, Workload};

/// Configurations the checker may visit per key.
const CHECK_BUDGET: u64 = 5_000_000;

struct Run {
    recording: Recording,
    nemesis: Nemesis,
    verdict: Verdict,
}

fn run(name: &str, servers: u64, seed: u64, bug: Option<&'static str>, changes: &[Change]) -> Run {
    let _alone = one_at_a_time();
    let began = Instant::now();
    let seconds = env_or("SB_CHAOS_SECONDS", 8);

    let mut cluster = Cluster::start(servers, bug);
    cluster.wait_for_leader();
    let first_term = cluster.highest_term();
    // They are not told about servers that join later. While one of those leads, some of their
    // commands stay unanswered, which is something the checker has to cope with, too.
    let workload = Workload::start(cluster.addresses(), 6, seed);
    let mut nemesis = Nemesis::new(Rng::new(seed));
    nemesis.rampage(&mut cluster, Duration::from_secs(seconds), changes);
    // The nemesis has put everything back in order. From here on the cluster has to deliver.
    let recording = workload.finish(&cluster.addresses());
    cluster.wait_for_convergence();
    let terms = cluster.highest_term() - first_term;
    drop(cluster);

    let checking = Instant::now();
    let verdict = check_kv(&recording.operations, CHECK_BUDGET);
    println!(
        "{name}: seed {seed}, {:.1} s of which {:.1} s checking\n  \
         faults: {nemesis}, {terms} new terms\n  \
         clients: {recording}\n  verdict: {}",
        began.elapsed().as_secs_f64(),
        checking.elapsed().as_secs_f64(),
        match &verdict {
            Verdict::Linearizable { .. } => "linearizable".to_owned(),
            Verdict::Violation { explanation, .. } => format!("VIOLATION: {explanation}"),
            Verdict::Unknown { explored } => format!("unknown after {explored} configurations"),
        }
    );
    Run {
        recording,
        nemesis,
        verdict,
    }
}

impl Run {
    /// A cluster that answers nothing is linearizable, too.
    fn assert_not_vacuous(&self) {
        let answered = |wanted: fn(&Op, &Reply) -> bool| {
            let operations = self.recording.operations.iter();
            operations
                .filter(|o| o.ret.as_ref().is_some_and(|ret| wanted(&o.op, ret)))
                .count()
        };
        assert!(self.nemesis.kills >= 4, "too few kills");
        assert!(self.nemesis.leader_kills >= 1, "no leader was killed");
        assert!(self.nemesis.cuts >= 2, "too few cut links");
        assert!(self.recording.retries > 0, "the faults were not felt");

        assert!(answered(|_, _| true) >= 1000, "too few answers");
        assert!(answered(|op, _| matches!(op, Op::Append { .. })) >= 100);
        assert!(answered(|op, _| matches!(op, Op::Put { .. })) >= 10);
        assert!(answered(|op, _| matches!(op, Op::Delete { .. })) >= 10);
        assert!(answered(|_, ret| *ret == Reply::Swapped(true)) >= 10);
        assert!(answered(|_, ret| matches!(ret, Reply::Value(Some(_)))) >= 100);
    }

    fn assert_correct(&self) {
        // Undecided counts as failed: it would mean that this test has stopped testing.
        assert!(
            matches!(self.verdict, Verdict::Linearizable { .. }),
            "{:?}",
            self.verdict
        );
    }
}

#[test]
fn three_servers_grow_and_shrink_under_fire() {
    let changes = [Change::Add(4), Change::RemoveLeader];
    let run = run("3 servers", 3, env_or("SB_CHAOS_SEED", 1), None, &changes);
    run.assert_correct();
    run.assert_not_vacuous();
    assert_eq!(run.nemesis.changes, 2);
}

#[test]
fn five_servers_replace_one_under_fire() {
    let changes = [Change::Remove(2), Change::Add(2)];
    let run = run("5 servers", 5, env_or("SB_CHAOS_SEED", 1), None, &changes);
    run.assert_correct();
    run.assert_not_vacuous();
    assert_eq!(run.nemesis.changes, 2);
}

/// Two negative controls: the same faults, the same clients, the same checker, and a broken
/// server. If these pass unnoticed, the tests above prove nothing.
#[test]
fn applying_retries_twice_is_caught() {
    assert_caught("no-dedup");
}

#[test]
fn reading_from_a_deposed_leader_is_caught() {
    assert_caught("stale-read");
}

/// Takes several attempts if need be: a stale read, for one, only shows if a client asks in the
/// fraction of a second between the election of a new leader and the old one stepping down.
fn assert_caught(bug: &'static str) {
    const ATTEMPTS: u64 = 5;
    let first_seed = env_or("SB_CHAOS_SEED", 1);
    let caught = (first_seed..first_seed + ATTEMPTS).any(|seed| {
        let run = run(&format!("3 servers with {bug}"), 3, seed, Some(bug), &[]);
        run.assert_not_vacuous();
        matches!(run.verdict, Verdict::Violation { .. })
    });
    assert!(caught, "{bug} went unnoticed {ATTEMPTS} times");
}

/// Several clusters competing for the disk would make elections a matter of luck.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn env_or(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |text| {
        text.parse()
            .unwrap_or_else(|e| panic!("{name}={text}: {e}"))
    })
}
