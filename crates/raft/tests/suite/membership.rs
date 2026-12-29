use crate::support::*;
use sb_raft::*;

#[test]
fn a_config_applies_as_soon_as_it_is_appended() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.join(4);
    c.isolate(1);
    let index = c.propose_config(1, 1..=4).unwrap();
    assert_eq!(c.raft(1).membership(), &members(1..=4));
    assert_eq!(c.raft(1).membership_at(index - 1), members(1..=3));
    assert_eq!(c.raft(1).membership_at(index), members(1..=4));
    assert_eq!(c.raft(1).match_index(4), Some(0));
}

#[test]
fn a_joining_server_is_passive_until_contacted_then_catches_up() {
    let mut c = Cluster::new(3);
    c.join(4);
    for _ in 0..100 {
        c.tick(4);
    }
    assert!(c.wire.is_empty() && c.raft(4).role() == Role::Follower);
    c.elect(1);
    c.propose_config(1, 1..=4).unwrap();
    c.run(4);
    assert_eq!(c.raft(4).membership(), &members(1..=4));
    assert_eq!(c.hosts[&4].applied, 2);
    c.assert_safe();
}

#[test]
fn a_server_joining_through_a_snapshot_learns_the_membership() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose(1, "x").unwrap();
    c.settle();
    c.compact(1);
    c.join(4);
    c.propose_config(1, 1..=4).unwrap();
    c.run(4);
    assert_eq!(c.raft(4).membership(), &members(1..=4));
    assert_eq!(c.raft(4).membership_at(2), members(1..=3));
    c.restart(4);
    assert_eq!(c.raft(4).membership(), &members(1..=4));
}

#[test]
fn a_snapshot_by_a_joiner_that_never_saw_the_first_membership_is_harmless() {
    // The initial voters are configuration, not a log entry, so a joiner compacting before it
    // reaches the first config entry records an empty membership. The founders know better.
    let empty = Snapshot {
        meta: SnapshotMeta {
            last_index: 3,
            last_term: 1,
            membership: Membership::default(),
        },
        data: 0u64.to_le_bytes().to_vec(),
    };
    let cfg = config(1, members(1..=3));
    let mut raft = Raft::new(cfg.clone(), Restored::default());
    raft.step(
        2,
        Message::InstallSnapshot {
            term: 1,
            snapshot: empty.clone(),
            seq: 1,
        },
    );
    assert_eq!(raft.membership(), &members(1..=3));
    let raft = Raft::new(
        cfg,
        Restored {
            snapshot: Some(empty),
            ..Default::default()
        },
    );
    assert_eq!(raft.membership(), &members(1..=3));
}

#[test]
fn only_one_server_may_change_at_a_time() {
    let mut c = Cluster::new(3);
    c.elect(1);
    for bad in [vec![1, 2, 3, 4, 5], vec![1], vec![1, 2, 4]] {
        assert_eq!(c.propose_config(1, bad), Err(ProposeError::InvalidConfig));
    }
    c.isolate(1);
    c.propose_config(1, 1..=4).unwrap();
    assert_eq!(
        c.propose_config(1, 1..=5),
        Err(ProposeError::ConfigInFlight)
    );
    c.heal();
    c.run(4);
    assert_eq!(c.propose_config(1, 1..=5), Ok(3));

    let mut c = Cluster::new(1);
    c.elect(1);
    assert_eq!(c.propose_config(1, []), Err(ProposeError::InvalidConfig));
}

#[test]
fn a_new_leader_must_commit_before_reconfiguring() {
    let mut c = Cluster::new(3);
    c.campaign(1);
    assert_eq!(
        c.propose_config(1, 1..=2),
        Err(ProposeError::ConfigInFlight)
    );
    c.run(1);
    assert!(c.propose_config(1, 1..=2).is_ok());
}

#[test]
fn truncating_a_config_brings_the_previous_one_back() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(1);
    c.propose_config(1, 1..=4).unwrap();
    c.elect(2);
    c.crash(2);
    c.down.remove(&2);
    c.heal();
    c.run(4);
    assert_eq!(c.raft(1).membership(), &members(1..=3));
    assert_eq!(c.raft(1).role(), Role::Follower);
    c.assert_safe();
}

#[test]
fn a_removed_leader_stays_until_the_change_commits_and_is_not_counted() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.cut_between(1, 3);
    let index = c.propose_config(1, 2..=3).unwrap();
    c.settle();
    // Stored by 1 and 2, which is a majority of the old three but not of {2, 3}.
    assert_eq!(
        (c.raft(1).role(), c.raft(1).commit_index()),
        (Role::Leader, index - 1)
    );
    c.heal();
    c.run(3);
    assert_eq!(c.raft(1).role(), Role::Follower);
    // It told the others about the commit on its way out.
    assert!(c.ids().iter().all(|id| c.raft(*id).commit_index() >= index));
    c.run(200);
    assert!(matches!(c.leader(), Some(2 | 3)));
    assert_eq!(
        c.raft(1).role(),
        Role::Follower,
        "it knows it is out, so it stays quiet"
    );
    c.assert_safe();
}

#[test]
fn a_leader_removed_from_a_pair_can_finish_after_a_crash() {
    // Dissertation 4.2.2: only server 1 has the entry that removes it. Server 2 cannot win
    // without it, so server 1 has to campaign in a configuration it is not part of.
    let mut c = Cluster::new(2);
    c.elect(1);
    c.propose_config(1, [2]).unwrap();
    c.wire.clear();
    c.restart(1);
    c.run(400);
    assert_eq!(c.leader(), Some(2));
    assert_eq!(c.raft(2).membership(), &members([2]));
    c.assert_safe();
}

#[test]
fn a_removed_server_cannot_disrupt_the_rest() {
    let mut c = Cluster::new(4);
    c.elect(1);
    c.propose_config(1, 1..=3).unwrap();
    c.settle();
    let term = c.raft(1).term();
    c.run(500);
    assert_eq!((c.leader(), c.raft(1).term()), (Some(1), term));

    // Not even with a higher term, however that came about.
    let stray = Message::AppendReply {
        term: 99,
        success: false,
        match_index: 0,
        seq: 0,
    };
    c.step(Packet {
        from: 4,
        to: 1,
        msg: stray,
    });
    let stray = Message::Vote {
        term: 99,
        last_index: 99,
        last_term: 98,
        pre: false,
    };
    c.step(Packet {
        from: 4,
        to: 1,
        msg: stray.clone(),
    });
    c.step(Packet {
        from: 4,
        to: 2,
        msg: stray,
    });
    c.settle();
    assert_eq!(
        (c.leader(), c.raft(1).term(), c.raft(2).term()),
        (Some(1), term, term)
    );
}

#[test]
fn growing_from_one_and_shrinking_back() {
    let mut c = Cluster::new(1);
    c.elect(1);
    for n in 2..=5 {
        c.join(n);
        c.propose_config(1, 1..=n).unwrap();
        c.run(4);
    }
    for n in (1..5).rev() {
        c.propose_config(1, 1..=n).unwrap();
        c.run(4);
    }
    assert_eq!(
        (c.leader(), c.raft(1).membership()),
        (Some(1), &members([1]))
    );
    assert_eq!(c.raft(1).commit_index(), 9);
    c.assert_safe();
}

fn acknowledge(c: &mut Cluster, from: NodeId, match_index: Index, seq: u64) {
    let term = c.raft(1).term();
    let msg = Message::AppendReply {
        term,
        success: true,
        match_index,
        seq,
    };
    c.step(Packet { from, to: 1, msg });
}

#[test]
fn a_removed_leader_does_not_leave_over_an_earlier_commit() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.wire.clear();
    let before = c.propose(1, "x").unwrap();
    c.propose_config(1, 2..=3).unwrap();
    let seq = c.wire.iter().filter_map(|p| match &p.msg {
        Message::Append { seq, .. } => Some(*seq),
        _ => None,
    });
    let seq = seq.max().unwrap();
    // Both have the entry before the change, neither has the change.
    for id in [2, 3] {
        acknowledge(&mut c, id, before, seq);
    }
    let raft = c.raft(1);
    assert_eq!((raft.commit_index(), raft.role()), (before, Role::Leader));
}

#[test]
fn acknowledgements_from_before_a_removal_do_not_count_after_the_return() {
    // Server 3 may have been given a blank disk in between.
    let mut c = Cluster::new(3);
    c.elect(1);
    let index = c.propose(1, "x").unwrap();
    let seq = c.wire.iter().find_map(|p| match &p.msg {
        Message::Append { seq, .. } if p.to == 3 => Some(*seq),
        _ => None,
    });
    c.settle();
    assert_eq!(c.raft(1).match_index(3), Some(index));
    c.propose_config(1, 1..=2).unwrap();
    c.settle();
    c.cut_between(1, 3);
    c.propose_config(1, 1..=3).unwrap();
    c.settle();
    acknowledge(&mut c, 3, index, seq.unwrap());
    assert_eq!(c.raft(1).match_index(3), Some(0));
}
