//! Every switch that lives in the core: the same script must be safe without it and must break
//! the cluster with it. `chaos` checks that random schedules get there too.
use crate::reads::{deliver_one_round, lagging_successor};
use crate::replication::{figure_8, figure_8_overwrite};
use crate::support::*;
use sb_raft::*;

/// Runs `script` with and without the bug.
fn compare(bug: Bug, rule: &str, script: impl Fn(BugSet) -> Cluster) {
    script(BugSet::NONE).assert_safe();
    script(BugSet::NONE.with(bug)).assert_violation(rule);
}

#[test]
fn commit_prior_term() {
    compare(Bug::CommitPriorTerm, "leader-completeness", |bugs| {
        let mut c = figure_8(bugs);
        figure_8_overwrite(&mut c);
        c
    });
}

#[test]
fn forget_vote() {
    let request = Message::Vote {
        term: 1,
        last_index: 0,
        last_term: 0,
        pre: false,
    };
    let grants_after_restart = |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.step(Packet {
            from: 2,
            to: 1,
            msg: request.clone(),
        });
        assert_eq!(
            c.hosts[&1].disk.hard_state.term, 1,
            "the term is always persisted"
        );
        c.restart(1);
        c.wire.clear();
        c.step(Packet {
            from: 3,
            to: 1,
            msg: request.clone(),
        });
        matches!(
            c.wire[..],
            [Packet {
                msg: Message::VoteReply { granted: true, .. },
                ..
            }]
        )
    };
    assert!(!grants_after_restart(BugSet::NONE));
    assert!(grants_after_restart(BugSet::NONE.with(Bug::ForgetVote)));
}

#[test]
fn vote_stale_log() {
    compare(Bug::VoteStaleLog, "leader-completeness", |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.isolate(3);
        c.propose(1, "x").unwrap();
        c.settle();
        c.heal();
        c.crash(1);
        c.campaign(3);
        c
    });
}

#[test]
fn truncate_always() {
    compare(Bug::TruncateAlways, "leader-completeness", |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.cut_between(1, 3);
        c.propose(1, "a").unwrap();
        let delayed = c.wire.iter().find(|p| p.to == 2).unwrap().clone();
        c.propose(1, "b").unwrap();
        c.settle();
        assert_eq!(c.raft(1).commit_index(), 3);
        // The network delivers the first append a second time. "b" was acknowledged already.
        c.step(delayed);
        c.crash(1);
        c.campaign(3);
        if c.raft(3).role() != Role::Leader {
            c.campaign(2);
        }
        c
    });
}

#[test]
fn quorum_off_by_one() {
    for n in [3, 4] {
        compare(Bug::QuorumOffByOne, "election-safety", |bugs| {
            let mut c = Cluster::with(n, |cfg| cfg.bugs = bugs);
            // Split into {1, 2} and the rest.
            for a in 1..=2 {
                for b in 3..=n {
                    c.cut_between(a, b);
                }
            }
            c.run(100);
            c
        });
    }
}

#[test]
fn optimistic_match() {
    compare(Bug::OptimisticMatch, "leader-completeness", |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.tick(1);
        c.tick(1);
        let heartbeats = std::mem::take(&mut c.wire);
        c.propose(1, "x").unwrap();
        c.wire = heartbeats; // the entry itself is lost
        c.settle();
        c.crash(1);
        c.elect(2);
        c
    });
}

#[test]
fn stale_read() {
    compare(Bug::StaleRead, "stale-read", |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.isolate(1);
        c.elect(2);
        c.propose(2, "newer").unwrap();
        c.settle();
        assert_eq!(c.raft(1).role(), Role::Leader, "it has not noticed yet");
        c.read(1, 1).unwrap();
        c
    });
}

#[test]
fn lease_read() {
    compare(Bug::LeaseRead, "stale-read", |bugs| {
        let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.run(4);
        // Server 1 is paused (its clock stands still) while the others move on.
        c.isolate(1);
        c.elect(2);
        c.propose(2, "newer").unwrap();
        c.settle();
        c.read(1, 1).unwrap();
        c
    });
}

#[test]
fn an_expired_lease_falls_back_to_a_round() {
    let mut c = Cluster::with_bug(3, Bug::LeaseRead);
    c.elect(1);
    c.read(1, 1).unwrap();
    assert_eq!(c.hosts[&1].reads.len(), 1);
    c.isolate(1);
    for _ in 0..ELECTION_TICKS {
        c.tick(1);
    }
    c.read(1, 2).unwrap();
    assert_eq!(c.hosts[&1].reads.len(), 1);
}

#[test]
fn read_before_noop() {
    compare(Bug::ReadBeforeNoop, "stale-read", |bugs| {
        let mut c = lagging_successor(bugs);
        c.read(2, 1).unwrap();
        deliver_one_round(&mut c);
        c
    });
}

/// The counterexample Diego Ongaro posted to raft-dev in July 2015.
#[test]
fn early_reconfig() {
    let script = |bugs| {
        let mut c = Cluster::with(4, |cfg| cfg.bugs = bugs);
        c.elect(1);
        c.join(5);
        // Server 1 adds 5, but nobody else hears of it.
        c.isolate(1);
        c.propose_config(1, 1..=5).unwrap();
        c.crash(1);
        // Server 2 takes over and removes 1 straight away. Only 3 stores that.
        c.campaign(2);
        c.wire.clear();
        c.cut_between(2, 4);
        let early = c.propose_config(2, 2..=4);
        c.run(6);
        c.crash(2);
        c.crash(3);
        // Server 1 returns with 4 and 5: a majority of its five, and none of them knows.
        c.heal();
        c.restart(1);
        c.campaign(1);
        c.run(6);
        (early, c)
    };
    let (early, c) = script(BugSet::NONE);
    assert_eq!(early, Err(ProposeError::ConfigInFlight));
    c.assert_safe();
    let (early, c) = script(BugSet::NONE.with(Bug::EarlyReconfig));
    assert!(early.is_ok());
    c.assert_violation("leader-completeness");
}

#[test]
fn early_reconfig_still_allows_only_one_change_in_flight() {
    let mut c = Cluster::with_bug(3, Bug::EarlyReconfig);
    c.campaign(1);
    c.isolate(1);
    c.propose_config(1, 1..=4).unwrap();
    assert_eq!(
        c.propose_config(1, 1..=5),
        Err(ProposeError::ConfigInFlight)
    );
}
