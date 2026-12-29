//! The durability side of the contract between the core and its host.
use crate::support::*;
use sb_raft::*;

fn lone_leader() -> Raft {
    let mut raft = Raft::new(config(1, members([1])), Restored::default());
    while raft.role() != Role::Leader {
        raft.tick();
    }
    raft
}

#[test]
fn a_lone_leader_commits_only_what_it_hands_over_for_persistence() {
    let mut raft = lone_leader();
    drive(&mut raft, |_| {});
    raft.propose(b"a".to_vec()).unwrap();
    assert_eq!(
        raft.commit_index(),
        1,
        "not durable yet, so not committed yet"
    );
    let ready = raft.ready();
    assert_eq!(raft.commit_index(), 2);
    assert_eq!(ready.entries, ready.committed);
    assert_eq!(ready.entries.len(), 1);
}

#[test]
fn election_vote_and_noop_fit_in_one_ready() {
    let ready = lone_leader().ready();
    assert_eq!(
        ready.hard_state,
        Some(HardState {
            term: 1,
            vote: Some(1)
        })
    );
    assert_eq!(ready.entries, ready.committed);
    assert_eq!(ready.entries[0].payload, Payload::Noop);
}

#[test]
fn a_leader_does_not_count_its_own_undurable_entries() {
    // Two voters, so a commit needs the leader's own copy. The acknowledgement is forged to
    // arrive before the leader's Ready has been taken.
    let mut c = Cluster::new(2);
    c.elect(1);
    let raft = &mut c.hosts.get_mut(&1).unwrap().raft;
    let index = raft.propose(b"a".to_vec()).unwrap();
    let ack = Message::AppendReply {
        term: raft.term(),
        success: true,
        match_index: index,
        seq: 99,
    };
    raft.step(2, ack);
    assert_eq!(raft.commit_index(), index - 1);
    assert_eq!(raft.ready().committed.len(), 1);
}

#[test]
fn an_idle_node_has_nothing_to_do() {
    let mut raft = Raft::new(config(1, members(1..=3)), restored(3, &[1, 2]));
    assert!(!raft.has_ready());
    assert_eq!(raft.ready(), Ready::default());
    raft.tick();
    assert!(!raft.has_ready());
}

#[test]
fn commit_starts_at_the_snapshot_and_entries_are_redelivered_after_a_restart() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose(1, "a").unwrap();
    c.settle();
    c.compact(1);
    c.propose(1, "b").unwrap();
    c.settle();
    assert_eq!(c.hosts[&1].applied, 3);
    c.restart(1);
    assert_eq!((c.raft(1).commit_index(), c.hosts[&1].applied), (2, 2));
    assert_eq!((c.raft(1).first_index(), c.raft(1).last_index()), (3, 3));
    c.run(100);
    assert!(c.hosts[&1].applied >= 3);
    c.assert_safe();
}

#[test]
#[should_panic(expected = "gap")]
fn a_log_with_a_hole_is_refused_at_boot() {
    let entries = vec![command(1, 1), command(1, 3)];
    Raft::new(
        config(1, members([1])),
        Restored {
            entries,
            ..Default::default()
        },
    );
}
