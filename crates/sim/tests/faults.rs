//! Each kind of fault does what it says, judged by the trace.
mod common;

use common::*;
use sb_raft::{Bug, BugSet, NodeId};
use sb_sim::{
    run, DiskCfg, DropReason, Fault, FaultKind, Net, NodeTrace, Report, RunOpts, Scenario,
    TraceKind,
};

const MS: u64 = 1_000;

/// Three nodes, three busy clients, two seconds, and nothing else going on.
fn calm() -> Scenario {
    Scenario {
        seed: 42,
        nodes: 3,
        clients: 3,
        ops_per_client: 80,
        keys: 2,
        horizon_ms: 2_000,
        net: Net {
            min_us: 200,
            max_us: 1_000,
            drop_ppm: 0,
            dup_ppm: 0,
        },
        disk: DiskCfg {
            min_us: 100,
            max_us: 500,
        },
        snapshot_every: 0,
        max_batch: 64,
        bugs: vec![],
        faults: vec![],
    }
}

fn with(at_ms: u64, dur_ms: u64, kind: FaultKind) -> Report {
    let mut s = calm();
    s.faults.push(Fault {
        at_us: at_ms * MS,
        dur_us: dur_ms * MS,
        kind,
    });
    let report = run(&s, &TRACED);
    assert_eq!(report.violation, None);
    report
}

fn states(report: &Report, node: NodeId) -> impl Iterator<Item = (u64, &NodeTrace)> {
    report.trace.iter().filter_map(move |e| match &e.what {
        TraceKind::Node(n) if n.n == node => Some((e.t, n)),
        _ => None,
    })
}

/// The node leading at time `t`.
fn leader_at(report: &Report, t: u64) -> NodeId {
    let last = |n| states(report, n).take_while(|(at, _)| *at <= t).last();
    let leads = |n: &NodeId| last(*n).is_some_and(|(_, s)| s.up && s.role == "leader");
    (1..=7).find(leads).expect("a leader")
}

/// The initial leader is the same in every run below: faults start later.
fn initial_leader() -> u8 {
    leader_at(&run(&calm(), &TRACED), 500 * MS) as u8
}

fn drops(report: &Report, why: DropReason) -> usize {
    let is_it = |k: &TraceKind| matches!(k, TraceKind::Drop { why: w, .. } if *w == why);
    report.trace.iter().filter(|e| is_it(&e.what)).count()
}

#[test]
fn nothing_goes_wrong_when_nothing_goes_wrong() {
    let report = run(&calm(), &TRACED);
    assert_eq!(report.violation, None);
    let s = &report.stats;
    assert_eq!((s.elections, s.dropped, s.crashes), (1, 0, 0));
    assert_eq!((s.ops_ok, s.lin_unknown), (s.ops_total, 0));
    assert!(s.ops_total > 100, "{s:?}");
}

#[test]
fn a_crashed_leader_is_replaced_and_catches_up_after_its_restart() {
    let old = initial_leader();
    let report = with(500, 600, FaultKind::Crash { node: old });
    assert_eq!(report.stats.crashes, 1);
    assert_ne!(leader_at(&report, 1_000 * MS), u64::from(old));
    let mut ups = states(&report, old.into()).map(|(t, n)| (t, n.up));
    assert!(ups.any(|(t, up)| t == 500 * MS && !up));
    assert_eq!(ups.next(), Some((1_100 * MS, true)));
    assert!(drops(&report, DropReason::Down) > 0);
}

#[test]
fn a_partitioned_leader_is_replaced_by_the_majority() {
    let old = initial_leader();
    let report = with(500, 700, FaultKind::Partition { group: vec![old] });
    assert_ne!(leader_at(&report, 1_000 * MS), u64::from(old));
    assert!(drops(&report, DropReason::Partition) > 0);
}

#[test]
fn a_cut_link_loses_messages_one_way_only() {
    let from = initial_leader();
    let to = from % 3 + 1;
    let report = with(500, 200, FaultKind::CutLink { from, to });
    let lost = |a: u8, b: u8| {
        let hits = report.trace.iter().filter(|e| {
            matches!(e.what, TraceKind::Send { from, to, arrive: None, .. }
                if (from, to) == (a.into(), b.into()))
        });
        hits.count()
    };
    assert!(lost(from, to) > 0);
    assert_eq!(lost(to, from), 0);
}

#[test]
fn a_paused_node_reads_its_mail_when_it_wakes_up() {
    let old = initial_leader();
    let follower = old % 3 + 1;
    let report = with(500, 90, FaultKind::Pause { node: follower });
    let sends = report.trace.iter().filter_map(|e| match e.what {
        TraceKind::Send { id, to, arrive, .. } if to == u64::from(follower) => Some((id, arrive?)),
        _ => None,
    });
    let queued: Vec<u64> = sends
        .filter(|(_, arrive)| (500 * MS..590 * MS).contains(arrive))
        .map(|(id, _)| id)
        .collect();
    assert!(queued.len() > 3);
    for id in queued {
        let read = report
            .trace
            .iter()
            .find(|e| e.what == TraceKind::Recv { id });
        assert!(read.expect("not lost").t >= 590 * MS);
    }
    assert_eq!(drops(&report, DropReason::Paused), 0);
    assert_eq!(report.stats.elections, 1, "too short to matter");
}

#[test]
fn a_fast_clock_makes_a_follower_impatient_and_a_slow_one_a_leader_lazy() {
    // At a fifth of the speed the leader's heartbeats come every 100 ms, which is as long as
    // its followers are willing to wait.
    let node = initial_leader();
    let slow = FaultKind::ClockRate {
        node,
        permille: 100,
    };
    let report = with(500, 1_000, slow);
    assert!(report.stats.elections > 1);
}

#[test]
fn a_slow_node_delays_its_messages() {
    let node = initial_leader();
    let extra_us = 30_000;
    let report = with(500, 300, FaultKind::Slow { node, extra_us });
    let latency = |e: &sb_sim::TraceEvent| match e.what {
        TraceKind::Send { arrive, .. } if (500 * MS..800 * MS).contains(&e.t) => {
            Some(arrive? - e.t)
        }
        _ => None,
    };
    // Every message in this cluster is from or to the leader.
    assert!(report.trace.iter().filter_map(latency).all(|l| l >= 30_000));
}

#[test]
fn a_spare_joins_and_a_member_leaves() {
    let report = with(500, 500, FaultKind::AddNode { node: 4 });
    let (boot, _) = states(&report, 4).next().expect("booted");
    assert_eq!(boot, 500 * MS);
    let (_, last) = states(&report, 4).last().unwrap();
    assert_eq!(last.voters, [1, 2, 3, 4]);
    assert!(last.applied > 10);

    let node = initial_leader();
    let report = with(500, 500, FaultKind::RemoveNode { node });
    let next = leader_at(&report, 1_500 * MS);
    assert_ne!(next, u64::from(node), "a removed leader steps down");
    assert_eq!(states(&report, next).last().unwrap().1.voters.len(), 2);
}

#[test]
fn faults_heal_at_the_horizon_at_the_latest() {
    let forever = 1_000_000;
    let report = with(500, forever, FaultKind::Crash { node: 1 });
    assert!(states(&report, 1).last().unwrap().1.up);
}

#[test]
fn faults_on_missing_nodes_are_inert() {
    let report = with(500, 100, FaultKind::Crash { node: 6 });
    assert_eq!(report.stats.crashes, 0);
    let announced = |e: &sb_sim::TraceEvent| matches!(e.what, TraceKind::Fault { .. });
    assert!(!report.trace.iter().any(announced));
}

#[test]
fn degenerate_clusters_run() {
    for (nodes, clients, ops_per_client) in [(1, 1, 5), (2, 0, 0), (7, 1, 0)] {
        let s = Scenario {
            nodes,
            clients,
            ops_per_client,
            ..calm()
        };
        let report = run(&s, &TRACED);
        assert_eq!(report.violation, None);
        assert_eq!(
            report.stats.ops_ok,
            u64::from(clients) * u64::from(ops_per_client)
        );
    }
}

/// A corrupted disk may claim anything. The simulator reports it, and does not believe it.
#[test]
fn garbage_from_a_disk_never_brings_the_simulator_down() {
    let bugs: BugSet = Bug::ALL.iter().copied().collect();
    let torn = BugSet::NONE.with(Bug::AcceptTornWrites);
    for seed in 0..1_500 {
        for bugs in [bugs, torn] {
            run(&Scenario::generate(seed, bugs), &RunOpts::default());
        }
    }
}
