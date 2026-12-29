use crate::support::*;
use sb_raft::*;

fn follower(term: Term, terms: &[Term]) -> Raft {
    Raft::new(config(1, members(1..=3)), restored(term, terms))
}

#[test]
fn figure_7_every_kind_of_divergent_follower_converges() {
    let mut c = Cluster::from_logs(
        7,
        &[
            &[1, 1, 1, 4, 4, 5, 5, 6, 6, 6],       // the new leader
            &[1, 1, 1, 4, 4, 5, 5, 6, 6],          // (a) missing one
            &[1, 1, 1, 4],                         // (b) missing many
            &[1, 1, 1, 4, 4, 5, 5, 6, 6, 6, 6],    // (c) one extra
            &[1, 1, 1, 4, 4, 5, 5, 6, 6, 6, 7, 7], // (d) extra term
            &[1, 1, 1, 4, 4, 4, 4],                // (e) missing and extra
            &[1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 3],    // (f) whole terms of garbage
        ],
        BugSet::NONE,
    );
    c.elect(1);
    c.run(4);
    let leader = c.raft(1).entries_from(1).to_vec();
    assert_eq!(leader.len(), 11);
    for id in 2..=7 {
        assert_eq!(c.raft(id).entries_from(1), leader, "follower {id}");
        assert_eq!(c.hosts[&id].disk.entries, leader, "disk of follower {id}");
        assert_eq!(c.hosts[&id].applied, 11);
    }
    c.assert_safe();
}

/// Figure 8 (c): S1 is back as leader of term 4 and has copied its term-2 entry to a majority,
/// but nothing from term 4 has got through. Returns the cluster right at that point.
pub fn figure_8(bugs: BugSet) -> Cluster {
    let mut c = Cluster::from_logs(3, &[&[1, 2], &[1, 2], &[1], &[1], &[1, 3]], bugs);
    c.crash(5);
    c.campaign(1);
    assert_eq!(c.raft(1).term(), 4);
    while !c.wire.is_empty() {
        let packet = c.wire.remove(0);
        let carries_term_4 = matches!(&packet.msg,
            Message::Append { entries, .. } if entries.iter().any(|e| e.term == 4));
        let probe = matches!(&packet.msg, Message::Append { prev_index: 2, .. });
        if carries_term_4 && !probe {
            continue;
        }
        // S3's first contact is a probe that does not match, so its entry is not stored.
        let stored = carries_term_4 && c.raft(packet.to).last_index() >= 2;
        if c.passes(&packet) && !stored {
            c.step(packet);
        }
    }
    assert_eq!(terms_of(c.raft(3)), [1, 2]);
    assert_eq!(terms_of(c.raft(2)), [1, 2]);
    assert_eq!(terms_of(c.raft(1)), [1, 2, 4]);
    c
}

/// Figure 8 (d): S1 crashes; S5 can win with its term-3 entry and overwrites the term-2 one.
pub fn figure_8_overwrite(c: &mut Cluster) {
    c.crash(1);
    c.down.remove(&5);
    c.elect(5);
    c.run(4);
    assert_eq!(terms_of(c.raft(3))[..2], [1, 3]);
}

#[test]
fn figure_8_an_old_entry_on_a_majority_is_not_committed() {
    let mut c = figure_8(BugSet::NONE);
    // S2 to S4 hold it and said so, yet it must not count until something from term 4 follows.
    assert_eq!(c.raft(1).commit_index(), 0);
    figure_8_overwrite(&mut c);
    c.assert_safe();
}

#[test]
fn figure_8_an_old_entry_commits_together_with_a_current_one() {
    let mut c = figure_8(BugSet::NONE);
    c.run(6);
    assert_eq!(c.raft(1).commit_index(), 3);
    c.crash(1);
    c.down.remove(&5);
    c.run(100);
    assert_ne!(c.leader(), Some(5), "S5 can no longer win");
    c.assert_safe();
}

#[test]
fn an_old_term_append_is_refused_and_does_not_touch_the_log() {
    let mut raft = follower(5, &[1, 1]);
    let ready = drive(&mut raft, |r| {
        r.step(2, append(4, (1, 1), log_of(&[1, 4])[1..].into(), 2))
    });
    assert_eq!(append_reply(&ready), (5, false, 0));
    assert_eq!((terms_of(&raft), raft.commit_index()), (vec![1, 1], 0));
}

#[test]
fn a_mismatch_hints_past_the_whole_conflicting_term() {
    let mut raft = follower(5, &[1, 2, 2, 2]);
    // Gap: go straight to our end.
    let ready = drive(&mut raft, |r| r.step(2, append(6, (9, 5), vec![], 0)));
    assert_eq!(append_reply(&ready), (6, false, 4));
    // Conflict: none of our term-2 entries can be right if the last is not.
    let ready = drive(&mut raft, |r| r.step(2, append(6, (4, 5), vec![], 0)));
    assert_eq!(append_reply(&ready), (6, false, 1));
    assert_eq!(
        terms_of(&raft),
        [1, 2, 2, 2],
        "a mismatch by itself removes nothing"
    );
}

#[test]
fn a_conflict_replaces_the_tail_on_disk_too() {
    let mut raft = follower(3, &[1, 2, 2, 2]);
    let entries = vec![command(2, 2), command(3, 3)];
    let ready = drive(&mut raft, |r| r.step(2, append(3, (1, 1), entries, 0)));
    assert_eq!(append_reply(&ready), (3, true, 3));
    assert_eq!(terms_of(&raft), [1, 2, 3]);
    assert_eq!(
        ready.entries,
        [command(3, 3)],
        "only what changed is written"
    );
}

#[test]
fn stale_reordered_and_duplicate_appends_never_shrink_the_log() {
    let mut raft = follower(1, &[]);
    let full = append(1, (0, 0), log_of(&[1, 1, 1, 1]), 0);
    drive(&mut raft, |r| r.step(2, full));
    for (prev, len) in [((0, 0), 2), ((1, 1), 1), ((2, 1), 0), ((0, 0), 4)] {
        let entries = log_of(&[1; 4])[prev.0 as usize..][..len].to_vec();
        let ready = drive(&mut raft, |r| r.step(2, append(1, prev, entries, 0)));
        // It vouches only for what this message covered, not for its whole log.
        assert_eq!(append_reply(&ready), (1, true, prev.0 + len as u64));
        assert!(ready.entries.is_empty());
        assert_eq!(raft.last_index(), 4);
    }
}

#[test]
fn commit_is_limited_to_what_the_append_verified() {
    // Entries 2 and 3 are left over from term 1 and may be wrong; the leader has committed 3
    // entries, but this heartbeat only proves that index 1 matches.
    let mut raft = follower(2, &[1, 1, 1]);
    let ready = drive(&mut raft, |r| r.step(2, append(2, (1, 1), vec![], 3)));
    assert_eq!(raft.commit_index(), 1);
    assert_eq!(ready.committed, log_of(&[1]));
    let ready = drive(&mut raft, |r| r.step(2, append(2, (3, 1), vec![], 3)));
    assert_eq!(ready.committed, log_of(&[1; 3])[1..]);
    // An older commit index arriving late is harmless.
    let ready = drive(&mut raft, |r| r.step(2, append(2, (3, 1), vec![], 1)));
    assert_eq!((raft.commit_index(), ready.committed.len()), (3, 0));
}

#[test]
fn an_append_below_the_commit_index_is_acknowledged_up_to_it() {
    let mut raft = follower(1, &[1, 1, 1, 1]);
    drive(&mut raft, |r| r.step(2, append(1, (3, 1), vec![], 3)));
    let ready = drive(&mut raft, |r| r.step(2, append(1, (0, 0), log_of(&[1]), 1)));
    assert_eq!(append_reply(&ready), (1, true, 3));
    // Straddling the commit index: the part above it still counts.
    let entries = log_of(&[1, 1, 1, 1, 1])[1..].to_vec();
    let ready = drive(&mut raft, |r| r.step(2, append(1, (1, 1), entries, 3)));
    assert_eq!(append_reply(&ready), (1, true, 5));
    assert_eq!(raft.last_index(), 5);
}

#[test]
fn proposals_made_together_travel_together_and_are_pipelined() {
    let mut c = Cluster::with(3, |cfg| cfg.max_batch = 4);
    c.elect(1);
    let raft = &mut c.hosts.get_mut(&1).unwrap().raft;
    let batches = |ready: &Ready| -> Vec<usize> {
        let to_2 = ready.messages.iter().filter(|(to, _)| *to == 2);
        to_2.map(|(_, m)| match m {
            Message::Append { entries, .. } => entries.len(),
            _ => panic!("unexpected {m:?}"),
        })
        .collect()
    };
    let ready = drive(raft, |r| {
        (0..10).for_each(|_| assert!(r.propose(vec![]).is_ok()))
    });
    assert_eq!(batches(&ready), [4, 4, 2]);
    // The next one does not wait for acknowledgements.
    let ready = drive(raft, |r| assert!(r.propose(vec![]).is_ok()));
    assert_eq!(batches(&ready), [1]);
    assert_eq!(
        (raft.match_index(2), raft.next_index(2)),
        (Some(1), Some(13))
    );
    // But an unresponsive follower is not fed without bound.
    let ready = drive(raft, |r| {
        (0..1000).for_each(|_| assert!(r.propose(vec![]).is_ok()))
    });
    assert!(batches(&ready).len() < 20);
}

#[test]
fn a_lost_batch_is_noticed_by_the_next_heartbeat() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose(1, "lost").unwrap();
    c.wire.clear();
    c.run(4);
    for id in 1..=3 {
        assert_eq!(c.hosts[&id].applied, 2);
    }
}

#[test]
fn an_old_rejection_does_not_rewind_a_healthy_stream() {
    let mut c = Cluster::new(3);
    c.elect(1);
    let old = Message::AppendReply {
        term: 1,
        success: false,
        match_index: 0,
        seq: 0,
    };
    let next = c.raft(1).next_index(2);
    c.step(Packet {
        from: 2,
        to: 1,
        msg: old,
    });
    assert_eq!(c.raft(1).next_index(2), next);
}

#[test]
fn replies_from_other_terms_are_not_acknowledgements() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(1);
    c.propose(1, "x").unwrap();
    let reply = |term| Message::AppendReply {
        term,
        success: true,
        match_index: 2,
        seq: 99,
    };
    let term = c.raft(1).term();
    c.step(Packet {
        from: 2,
        to: 1,
        msg: reply(term - 1),
    });
    assert_eq!(
        (c.raft(1).match_index(2), c.raft(1).commit_index()),
        (Some(1), 1)
    );
    c.step(Packet {
        from: 2,
        to: 1,
        msg: reply(term + 1),
    });
    assert_eq!(
        (c.raft(1).role(), c.raft(1).term()),
        (Role::Follower, term + 1)
    );
}

#[test]
fn a_follower_conflicting_inside_a_matched_term_is_not_stuck() {
    // The follower's hint can point below what already matched, because its bad entries share a
    // term with good ones. The leader must still move back to the match point.
    let mut c = Cluster::from_logs(3, &[&[2, 2, 3], &[2, 2, 2, 2], &[2, 2]], BugSet::NONE);
    c.elect(1);
    c.run(4);
    assert_eq!(terms_of(c.raft(2)), [2, 2, 3, 4]);
    c.assert_safe();
}

#[test]
fn followers_refuse_proposals_and_name_the_leader() {
    let mut c = Cluster::new(3);
    assert_eq!(
        c.propose(2, "x"),
        Err(ProposeError::NotLeader { hint: None })
    );
    c.elect(1);
    let refused = ProposeError::NotLeader { hint: Some(1) };
    assert_eq!(c.propose(2, "x"), Err(refused));
    assert_eq!(c.propose_config(2, 1..=4), Err(refused));
    assert_eq!(c.read(2, 1), Err(refused));
}

/// Numbers of the messages on the wire from the leader to `to`, oldest first. Takes them all off.
fn sent_to(c: &mut Cluster, to: NodeId) -> Vec<u64> {
    let sent = std::mem::take(&mut c.wire).into_iter();
    sent.filter(|p| p.to == to)
        .map(|p| match p.msg {
            Message::Append { seq, .. } => seq,
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

fn answer(c: &mut Cluster, from: NodeId, success: bool, match_index: Index, seq: u64) {
    let term = c.raft(1).term();
    let msg = Message::AppendReply {
        term,
        success,
        match_index,
        seq,
    };
    c.step(Packet { from, to: 1, msg });
}

#[test]
fn a_second_rejection_from_the_same_burst_does_not_rewind_again() {
    let mut c = Cluster::new(3);
    c.elect(1);
    for data in ["a", "b", "c"] {
        c.propose(1, data).unwrap();
    }
    // The first of three is lost, so the follower rejects the other two.
    let burst = sent_to(&mut c, 2);
    answer(&mut c, 2, false, 1, burst[1]);
    assert_eq!(c.raft(1).next_index(2), Some(2));
    let probe = sent_to(&mut c, 2);
    answer(&mut c, 2, true, 2, probe[0]);
    assert_eq!(c.raft(1).next_index(2), Some(5));
    answer(&mut c, 2, false, 1, burst[2]);
    assert_eq!(c.raft(1).next_index(2), Some(5));
}

#[test]
fn replies_that_overtook_each_other_do_not_undo_a_match() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose(1, "a").unwrap();
    c.propose(1, "b").unwrap();
    let sent = sent_to(&mut c, 2);
    answer(&mut c, 2, true, 3, sent[1]);
    answer(&mut c, 2, true, 2, sent[0]);
    assert_eq!(c.raft(1).match_index(2), Some(3));
    // A rejection from before that says less than we know.
    answer(&mut c, 2, false, 0, sent[1]);
    let raft = c.raft(1);
    assert_eq!(
        (raft.match_index(2), raft.next_index(2)),
        (Some(3), Some(4))
    );
}

#[test]
fn a_hint_never_points_into_the_committed_prefix() {
    let mut raft = follower(1, &[1, 1, 1, 1]);
    drive(&mut raft, |r| r.step(2, append(1, (2, 1), vec![], 2)));
    let ready = drive(&mut raft, |r| r.step(3, append(2, (4, 2), vec![], 2)));
    assert_eq!(append_reply(&ready), (2, false, 2));
}

#[test]
fn a_follower_that_lost_acknowledged_entries_is_not_asked_in_a_loop() {
    // Its disk broke a promise. Nobody can repair that, but the leader must keep its head.
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose(1, "x").unwrap();
    c.run(4);
    c.hosts.get_mut(&2).unwrap().disk.entries.clear();
    c.restart(2);
    c.run(4);
    assert_eq!((c.leader(), c.raft(1).match_index(2)), (Some(1), Some(2)));
    c.propose(1, "y").unwrap();
    c.run(4);
    assert_eq!(c.hosts[&3].applied, 3);
}

#[test]
fn a_follower_claiming_more_than_the_leader_has_is_not_believed() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.tick(1);
    c.tick(1);
    let sent = sent_to(&mut c, 2);
    answer(&mut c, 2, true, 99, sent[0]);
    let raft = c.raft(1);
    assert_eq!(
        (raft.match_index(2), raft.next_index(2)),
        (Some(1), Some(2))
    );
    assert_eq!(raft.commit_index(), 1);
}
