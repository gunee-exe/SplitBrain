//! What a client is told, and when.
mod common;

use common::*;
use sb_kv::Reply;
use sb_raft::{Bug, BugSet, Membership, Message, Role};
use sb_replica::{ClientResult, Input, Replica};
use sb_storage::MemDisk;

#[test]
fn a_write_is_answered_once_replicated_and_a_read_sees_it() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let leader = c.elect();
    let cmd = append(1, 1, "a");
    c.input(leader, Input::Client { req: 1, cmd });
    assert!(c.answers(1).is_empty(), "answered before replication");
    c.settle();
    assert_eq!(c.answers(1), done());
    assert_eq!(c.request(leader, 2, get()), value("a"));
    c.tick();
    c.tick();
    assert!(c.replicas.iter().all(|r| r.kv().get("k") == Some("a")));
}

#[test]
fn followers_name_the_leader() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let leader = c.elect();
    c.tick();
    let follower = leader % 3 + 1;
    let redirect = [ClientResult::NotLeader { hint: Some(leader) }];
    assert_eq!(c.request(follower, 1, append(1, 1, "a")), redirect);
    assert_eq!(c.request(follower, 2, get()), redirect);
}

#[test]
fn a_write_overwritten_by_another_leader_is_never_acknowledged() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let old = c.elect();
    c.isolated.insert(old);
    let index = c.replica(old).raft().last_index() + 1;
    assert!(c.request(old, 1, append(1, 1, "lost")).is_empty());

    let new = c.elect();
    // Fill the very index the lost write was proposed at, and go well past it.
    for i in 1..=5 {
        assert_eq!(c.request(new, 10 + i, append(2, i, "x")), done());
    }
    assert!(c.replica(new).applied() > index);
    c.isolated.clear();
    for _ in 0..5 {
        c.tick();
    }
    assert_eq!(c.replica(old).kv().get("k"), Some("xxxxx"));
    assert!(matches!(c.answers(1)[..], [ClientResult::NotLeader { .. }]));
}

#[test]
fn a_write_whose_fate_a_snapshot_hides_is_not_acknowledged() {
    let mut c = Cluster::new(3, BugSet::NONE, 4);
    let old = c.elect();
    c.isolated.insert(old);
    c.request(old, 1, append(1, 1, "lost"));
    let new = c.elect();
    for i in 1..=20 {
        assert_eq!(c.request(new, 10 + i, append(2, i, "x")), done());
    }
    c.isolated.clear();
    for _ in 0..30 {
        c.tick();
    }
    assert!(c.replica(old).snapshot_index() > 4);
    assert_eq!(c.replica(old).kv().get("k").map(str::len), Some(20));
    assert!(matches!(c.answers(1)[..], [ClientResult::NotLeader { .. }]));
}

#[test]
fn a_deposed_leader_does_not_serve_reads() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let old = c.elect();
    c.isolated.insert(old);
    assert!(c.request(old, 1, get()).is_empty(), "cannot confirm");
    c.elect();
    c.isolated.clear();
    for _ in 0..5 {
        c.tick();
    }
    assert!(matches!(c.answers(1)[..], [ClientResult::NotLeader { .. }]));
}

#[test]
fn stale_read_bug_answers_from_a_deposed_leader() {
    let mut c = Cluster::new(3, BugSet::NONE.with(Bug::StaleRead), 0);
    let old = c.elect();
    assert_eq!(c.request(old, 1, append(1, 1, "old")), done());
    c.isolated.insert(old);
    c.input(old, Input::Client { req: 2, cmd: get() });
    assert_eq!(c.answers(2), value("old"));
}

#[test]
fn retries_are_applied_once_even_across_restarts() {
    let cfg = || config(1, 1, BugSet::NONE, 3);
    let mut r = Replica::open(cfg(), MemDisk::default()).unwrap();
    for _ in 0..20 {
        drive(&mut r, Input::Tick);
    }
    let write = |r: &mut Replica<_>, seq| {
        let cmd = append(1, seq, &format!("{seq}."));
        let out = drive(r, Input::Client { req: seq, cmd });
        assert_eq!(out.replies, [(seq, ClientResult::Ok(Reply::Done))]);
    };
    for seq in 1..=8 {
        write(&mut r, seq);
        write(&mut r, seq);
    }
    let mut r = Replica::open(cfg(), r.into_disk()).unwrap();
    assert!(r.snapshot_index() > 0);
    for _ in 0..20 {
        drive(&mut r, Input::Tick);
    }
    write(&mut r, 8);
    assert_eq!(r.kv().get("k"), Some("1.2.3.4.5.6.7.8."));
}

#[test]
fn membership_changes_are_answered_when_committed() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let leader = c.elect();
    let voters = |ids: &[u64]| Membership {
        voters: ids.iter().copied().collect(),
    };
    let removed = leader % 3 + 1;
    let rest: Vec<u64> = (1..=3).filter(|&n| n != removed).collect();
    let mut reconfig = |req, v| {
        c.input(leader, Input::Reconfig { req, voters: v });
        c.settle();
        c.answers(req)
    };
    assert_eq!(reconfig(1, voters(&[7, 8, 9])), [ClientResult::Busy]);
    assert_eq!(reconfig(2, voters(&rest)), done());
    assert_eq!(c.replica(leader).raft().membership(), &voters(&rest));
    assert_eq!(c.replica(leader).raft().role(), Role::Leader);
}

#[test]
fn a_log_that_only_shrinks_is_reported() {
    let mut c = Cluster::new(3, BugSet::NONE.with(Bug::TruncateAlways), 0);
    let leader = c.elect();
    c.request(leader, 1, append(1, 1, "a"));
    let follower = c.replica(leader % 3 + 1);
    let last = follower.raft().last_index();
    // A delayed heartbeat from before the write.
    let msg = Message::Append {
        term: follower.raft().term(),
        prev_index: follower.raft().commit_index(),
        prev_term: follower.raft().term(),
        entries: Vec::new(),
        commit: 0,
        seq: 0,
    };
    let out = follower.handle(Input::Peer { from: leader, msg }).unwrap();
    assert!(follower.raft().last_index() < last);
    assert_eq!(out.log_changed_from, Some(follower.raft().last_index() + 1));
}
