use crate::support::*;
use sb_raft::*;

fn snapshot(last_index: Index, last_term: Term, voters: Membership) -> Snapshot {
    let meta = SnapshotMeta {
        last_index,
        last_term,
        membership: voters,
    };
    Snapshot {
        meta,
        data: 0u64.to_le_bytes().to_vec(),
    }
}

fn install(term: Term, snapshot: Snapshot) -> Message {
    Message::InstallSnapshot {
        term,
        snapshot,
        seq: 1,
    }
}

fn follower(term: Term, terms: &[Term]) -> Raft {
    Raft::new(config(1, members(1..=3)), restored(term, terms))
}

#[test]
fn a_follower_behind_the_compaction_point_gets_a_snapshot() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(3);
    for _ in 0..20 {
        c.propose(1, "x").unwrap();
    }
    c.settle();
    c.compact(1);
    assert_eq!((c.raft(1).first_index(), c.raft(1).term_at(5)), (22, None));
    c.propose(1, "after").unwrap();
    c.heal();
    c.run(4);
    assert_eq!(c.hosts[&3].applied, 22);
    assert_eq!(c.hosts[&3].digest, c.hosts[&1].digest);
    assert_eq!(c.raft(3).first_index(), 22);
    c.assert_safe();
}

#[test]
fn a_lost_snapshot_is_sent_again_but_not_with_every_heartbeat() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(3);
    c.propose(1, "x").unwrap();
    c.settle();
    c.compact(1);
    c.heal();
    let mut sent = 0;
    for _ in 0..3 * ELECTION_TICKS {
        c.tick(1);
        while let Some(packet) = c.wire.pop() {
            if matches!(packet.msg, Message::InstallSnapshot { .. }) {
                sent += 1;
            } else {
                c.step(packet);
            }
        }
    }
    assert!((1..=4).contains(&sent), "sent {sent} times");
    c.run(2 * ELECTION_TICKS);
    assert_eq!(c.hosts[&3].applied, 2);
}

#[test]
fn a_snapshot_gets_through_when_the_round_trip_exceeds_the_resend_interval() {
    const DELAY: usize = 8;
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(3);
    c.propose(1, "x").unwrap();
    c.settle();
    c.compact(1);
    c.crash(2);
    c.heal();
    let mut pipe: std::collections::VecDeque<Vec<Packet>> = vec![vec![]; DELAY].into();
    for _ in 0..10 * ELECTION_TICKS {
        c.tick(1);
        pipe.push_back(std::mem::take(&mut c.wire));
        for packet in pipe.pop_front().unwrap() {
            if c.passes(&packet) {
                c.step(packet);
            }
        }
    }
    assert_eq!(c.hosts[&3].applied, 2);
    assert_eq!(
        c.raft(1).match_index(3),
        Some(2),
        "the leader must notice, too"
    );
}

#[test]
fn a_snapshot_replaces_a_conflicting_tail() {
    let mut raft = follower(2, &[1, 1, 1, 1, 1]);
    let snap = snapshot(3, 2, members(1..=3));
    let ready = drive(&mut raft, |r| r.step(2, install(2, snap.clone())));
    assert_eq!(ready.snapshot, Some(snap));
    assert_eq!(append_reply(&ready), (2, true, 3));
    assert!(ready.committed.is_empty() && ready.entries.is_empty());
    assert_eq!(
        (raft.first_index(), raft.last_index(), raft.last_term()),
        (4, 3, 2)
    );
    // Normal service resumes right after it.
    let ready = drive(&mut raft, |r| {
        r.step(2, append(2, (3, 2), vec![command(2, 4)], 4))
    });
    assert_eq!(
        (ready.entries, ready.committed),
        (vec![command(2, 4)], vec![command(2, 4)])
    );
}

#[test]
fn a_snapshot_of_a_prefix_we_hold_keeps_the_log() {
    // Discarding entries 4 and 5 here could un-replicate something the leader counted on.
    let mut raft = follower(2, &[1, 1, 1, 1, 1]);
    let ready = drive(&mut raft, |r| {
        r.step(2, install(2, snapshot(3, 1, members(1..=3))))
    });
    assert_eq!(append_reply(&ready), (2, true, 3));
    assert_eq!((ready.snapshot, ready.committed), (None, log_of(&[1; 3])));
    assert_eq!(raft.last_index(), 5);
}

#[test]
fn a_snapshot_from_the_past_is_ignored() {
    let mut raft = follower(1, &[1, 1, 1, 1]);
    drive(&mut raft, |r| r.step(2, append(1, (4, 1), vec![], 4)));
    let ready = drive(&mut raft, |r| {
        r.step(2, install(1, snapshot(2, 1, members([9]))))
    });
    assert_eq!(append_reply(&ready), (1, true, 4));
    assert_eq!((ready.snapshot, raft.commit_index()), (None, 4));
    assert_eq!(raft.membership(), &members(1..=3));

    let ready = drive(&mut raft, |r| {
        r.step(3, install(0, snapshot(9, 0, members([9]))))
    });
    assert_eq!(
        append_reply(&ready),
        (1, false, 0),
        "a deposed leader's snapshot"
    );
}

#[test]
fn a_snapshot_supersedes_undelivered_commits() {
    let mut raft = follower(1, &[1, 1]);
    raft.step(2, append(1, (2, 1), vec![], 2));
    raft.step(2, install(1, snapshot(8, 1, members(1..=3))));
    let ready = raft.ready();
    assert_eq!(
        (ready.snapshot.unwrap().meta.last_index, ready.committed),
        (8, vec![])
    );
    assert_eq!(raft.commit_index(), 8);
}

#[test]
fn an_append_that_starts_below_the_snapshot_is_understood() {
    let mut c = Cluster::new(3);
    c.elect(1);
    for _ in 0..4 {
        c.propose(1, "x").unwrap();
    }
    c.run(4);
    c.compact(2);
    let term = c.raft(1).term();
    let entries = c.raft(1).entries_from(2).to_vec();
    let raft = &mut c.hosts.get_mut(&2).unwrap().raft;
    let ready = drive(raft, |r| r.step(1, append(term, (1, term), entries, 5)));
    assert_eq!(append_reply(&ready), (term, true, 5));
    assert_eq!((raft.first_index(), raft.last_index()), (6, 5));
}

#[test]
fn compaction_ignores_old_and_premature_snapshots() {
    let mut raft = follower(1, &[1, 1, 1, 1]);
    drive(&mut raft, |r| r.step(2, append(1, (3, 1), vec![], 3)));
    raft.compact(snapshot(4, 1, members(1..=3)));
    assert_eq!(raft.first_index(), 1, "index 4 is not committed");
    raft.compact(snapshot(3, 1, members(1..=3)));
    raft.compact(snapshot(2, 1, members(1..=3)));
    assert_eq!(
        (raft.first_index(), raft.term_at(3), raft.last_index()),
        (4, Some(1), 4)
    );
}

#[test]
fn compaction_does_not_swallow_commits_the_host_has_not_seen() {
    let mut raft = follower(1, &[1, 1, 1]);
    raft.step(2, append(1, (3, 1), vec![], 3));
    raft.compact(snapshot(2, 1, members(1..=3)));
    assert_eq!(raft.ready().committed, log_of(&[1; 3]));
}
