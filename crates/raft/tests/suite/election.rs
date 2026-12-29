use crate::support::*;
use sb_raft::*;

fn vote(term: Term, last: (Index, Term), pre: bool) -> Message {
    Message::Vote {
        term,
        last_index: last.0,
        last_term: last.1,
        pre,
    }
}

fn vote_reply(ready: &Ready) -> Option<(Term, bool)> {
    ready.messages.iter().find_map(|(_, m)| match m {
        Message::VoteReply { term, granted, .. } => Some((*term, *granted)),
        _ => None,
    })
}

fn ticks_to_campaign(raft: &mut Raft) -> u32 {
    let mut ticks = 0;
    loop {
        ticks += 1;
        if !drive(raft, Raft::tick).messages.is_empty() {
            return ticks;
        }
    }
}

#[test]
fn a_lone_voter_elects_itself_and_commits() {
    let mut c = Cluster::new(1);
    c.run(2 * ELECTION_TICKS);
    assert_eq!(c.leader(), Some(1));
    assert_eq!(c.propose(1, "a"), Ok(2));
    assert_eq!(c.hosts[&1].applied, 2);
}

#[test]
fn a_cluster_elects_exactly_one_leader_which_commits_a_noop() {
    for n in [2, 3, 4, 5, 7] {
        let mut c = Cluster::new(n);
        c.run(200);
        let leader = c.leader().expect("no leader after 200 ticks");
        assert_eq!(c.raft(leader).entries_from(1)[0].payload, Payload::Noop);
        for id in c.ids() {
            assert_eq!(c.raft(id).leader_hint(), Some(leader));
            assert!(c.hosts[&id].applied >= 1);
        }
        c.assert_safe();
    }
}

#[test]
fn a_healthy_leader_is_never_challenged() {
    let mut c = Cluster::new(5);
    c.run(200);
    let (leader, term) = (c.leader(), c.raft(1).term());
    c.run(1000);
    assert_eq!((c.leader(), c.raft(1).term()), (leader, term));
}

#[test]
fn timeouts_are_deterministic_spread_and_within_bounds() {
    let mut seen = std::collections::BTreeSet::new();
    for id in 1..=40 {
        let cfg = config(id, members(1..=40));
        let mut raft = Raft::new(cfg.clone(), Restored::default());
        let first = ticks_to_campaign(&mut raft);
        let second = ticks_to_campaign(&mut raft);
        assert_eq!(
            first,
            ticks_to_campaign(&mut Raft::new(cfg, Restored::default()))
        );
        for t in [first, second] {
            assert!(
                (ELECTION_TICKS..2 * ELECTION_TICKS).contains(&t),
                "{t} out of range"
            );
            seen.insert(t);
        }
    }
    assert_eq!(
        seen.len(),
        ELECTION_TICKS as usize,
        "every timeout in [n, 2n) should occur"
    );
}

#[test]
fn a_pre_vote_changes_nothing_durable() {
    let mut raft = Raft::new(config(1, members(1..=3)), restored(4, &[1]));
    let mut last = Ready::default();
    while last.messages.is_empty() {
        last = drive(&mut raft, Raft::tick);
    }
    assert_eq!(
        (raft.role(), raft.term(), last.hard_state),
        (Role::PreCandidate, 4, None)
    );
    assert_eq!(last.messages[0].1, vote(5, (1, 1), true));

    // The voter's side too: granting a pre-vote binds it to nothing.
    let mut voter = Raft::new(config(2, members(1..=3)), restored(4, &[1]));
    for candidate in [1, 3] {
        let ready = drive(&mut voter, |r| r.step(candidate, vote(5, (1, 1), true)));
        assert_eq!(
            (vote_reply(&ready), ready.hard_state),
            (Some((5, true)), None)
        );
    }
}

#[test]
fn an_isolated_node_does_not_inflate_its_term() {
    let mut c = Cluster::new(3);
    c.elect(1);
    let term = c.raft(1).term();
    c.isolate(3);
    c.run(500);
    assert_eq!(c.raft(3).term(), term);
    c.heal();
    c.run(50);
    assert_eq!((c.leader(), c.raft(1).term()), (Some(1), term));
}

#[test]
fn votes_are_persisted_before_the_reply_leaves_and_survive_restart() {
    let cfg = config(1, members(1..=3));
    let mut raft = Raft::new(cfg.clone(), Restored::default());
    let ready = drive(&mut raft, |r| r.step(2, vote(1, (0, 0), false)));
    let hard_state = HardState {
        term: 1,
        vote: Some(2),
    };
    assert_eq!(ready.hard_state, Some(hard_state));
    assert_eq!(vote_reply(&ready), Some((1, true)));

    let mut raft = Raft::new(
        cfg,
        Restored {
            hard_state,
            ..Default::default()
        },
    );
    let ready = drive(&mut raft, |r| r.step(3, vote(1, (0, 0), false)));
    assert_eq!(vote_reply(&ready), Some((1, false)));
    // A retransmission from the candidate we did choose is granted again.
    let ready = drive(&mut raft, |r| r.step(2, vote(1, (0, 0), false)));
    assert_eq!(vote_reply(&ready), Some((1, true)));
}

#[test]
fn only_candidates_with_an_up_to_date_log_get_votes() {
    // Our log ends at index 3, term 2.
    let cases = [
        ((3, 2), true),
        ((4, 2), true),
        ((1, 3), true), // a later last term wins over length
        ((2, 2), false),
        ((9, 1), false),
    ];
    for (last, granted) in cases {
        for pre in [true, false] {
            let mut raft = Raft::new(config(1, members(1..=3)), restored(3, &[1, 1, 2]));
            let ready = drive(&mut raft, |r| r.step(2, vote(4, last, pre)));
            assert_eq!(vote_reply(&ready).unwrap().1, granted, "{last:?} pre={pre}");
        }
    }
}

#[test]
fn a_stale_candidate_learns_the_current_term() {
    let mut raft = Raft::new(config(1, members(1..=3)), restored(7, &[]));
    for pre in [true, false] {
        let ready = drive(&mut raft, |r| r.step(2, vote(5, (9, 9), pre)));
        assert_eq!(vote_reply(&ready), Some((7, false)));
    }
}

#[test]
fn followers_stick_to_a_live_leader() {
    let mut raft = Raft::new(config(1, members(1..=3)), Restored::default());
    drive(&mut raft, |r| r.step(2, append(1, (0, 0), vec![], 0)));
    for _ in 1..ELECTION_TICKS {
        drive(&mut raft, Raft::tick);
    }
    let ready = drive(&mut raft, |r| r.step(3, vote(2, (5, 1), true)));
    assert_eq!(vote_reply(&ready), Some((1, false)));
    // A real vote request is dropped altogether: not even its term is adopted.
    let ready = drive(&mut raft, |r| r.step(3, vote(9, (5, 1), false)));
    assert_eq!((ready, raft.term()), (Ready::default(), 1));

    raft.tick();
    let ready = drive(&mut raft, |r| r.step(3, vote(2, (5, 1), false)));
    assert_eq!(
        vote_reply(&ready),
        Some((2, true)),
        "the leader has been silent for too long"
    );
}

#[test]
fn late_and_duplicate_vote_replies_do_not_count() {
    let mut raft = Raft::new(config(1, members(1..=5)), Restored::default());
    let grant = |term, pre| Message::VoteReply {
        term,
        granted: true,
        pre,
    };
    ticks_to_campaign(&mut raft);
    for _ in 0..3 {
        drive(&mut raft, |r| r.step(2, grant(1, true)));
    }
    assert_eq!(
        raft.role(),
        Role::PreCandidate,
        "one peer cannot be counted three times"
    );
    drive(&mut raft, |r| r.step(3, grant(1, true)));
    assert_eq!((raft.role(), raft.term()), (Role::Candidate, 1));

    drive(&mut raft, |r| r.step(4, grant(1, true)));
    drive(&mut raft, |r| r.step(5, grant(1, true)));
    drive(&mut raft, |r| r.step(4, grant(0, false)));
    drive(&mut raft, |r| r.step(5, grant(0, false)));
    assert_eq!(
        raft.role(),
        Role::Candidate,
        "pre-votes and old votes are not votes"
    );
    drive(&mut raft, |r| r.step(2, grant(1, false)));
    drive(&mut raft, |r| r.step(3, grant(1, false)));
    assert_eq!(raft.role(), Role::Leader);
}

#[test]
fn a_candidate_yields_to_the_leader_of_its_term() {
    let mut raft = Raft::new(config(1, members(1..=3)), Restored::default());
    ticks_to_campaign(&mut raft);
    let grant = Message::VoteReply {
        term: 1,
        granted: true,
        pre: true,
    };
    drive(&mut raft, |r| r.step(2, grant));
    assert_eq!(raft.role(), Role::Candidate);
    drive(&mut raft, |r| r.step(3, append(1, (0, 0), vec![], 0)));
    assert_eq!((raft.role(), raft.leader_hint()), (Role::Follower, Some(3)));
    assert_eq!(
        raft.vote(),
        Some(1),
        "stepping down within a term keeps the vote"
    );
}

#[test]
fn a_leader_that_lost_its_quorum_steps_down() {
    let mut c = Cluster::new(3);
    c.elect(1);
    // One-way loss: followers still hear the leader and so would never replace it on their own.
    c.cut.extend([(2, 1), (3, 1)]);
    c.run(2 * ELECTION_TICKS);
    assert_eq!(c.raft(1).role(), Role::Follower);
    c.run(100);
    assert!(matches!(c.leader(), Some(2 | 3)));
    c.assert_safe();
}

#[test]
fn a_node_with_a_higher_term_can_rejoin() {
    // Node 3 once campaigned on its own. The others ignore its votes while they have a leader,
    // so the leader must learn about the higher term from the rejected append instead.
    let mut c = Cluster::new(3);
    c.hosts.get_mut(&3).unwrap().disk.hard_state.term = 9;
    c.restart(3);
    c.isolate(3);
    c.elect(1);
    c.heal();
    c.run(100);
    assert!(c.raft(1).term() >= 9);
    c.propose(c.leader().unwrap(), "x").unwrap();
    c.run(5);
    assert_eq!(c.hosts[&3].applied, c.ledger.len());
    c.assert_safe();
}

#[test]
fn granting_a_vote_restarts_the_timer_but_refusing_one_does_not() {
    // A hopeless candidate that keeps raising the term must not hold back a better one.
    let last = (3, 2);
    for (candidate, granted) in [(last, true), ((9, 1), false)] {
        let boot = |term| Raft::new(config(1, members(1..=3)), restored(term, &[1, 1, 2]));
        let mut raft = boot(3);
        for _ in 1..ELECTION_TICKS {
            assert!(drive(&mut raft, Raft::tick).messages.is_empty());
        }
        let ready = drive(&mut raft, |r| r.step(2, vote(4, candidate, false)));
        assert_eq!(vote_reply(&ready).unwrap().1, granted);
        let timeout = ticks_to_campaign(&mut boot(4));
        let elapsed = if granted { 0 } else { ELECTION_TICKS - 1 };
        assert_eq!(ticks_to_campaign(&mut raft), timeout - elapsed);
    }
}

#[test]
fn a_term_that_has_a_leader_has_no_votes_left() {
    // We never voted in term 1 ourselves, but its leader must have had a majority.
    let mut raft = Raft::new(config(1, members(1..=3)), Restored::default());
    drive(&mut raft, |r| r.step(2, append(1, (0, 0), vec![], 0)));
    for _ in 0..ELECTION_TICKS {
        drive(&mut raft, Raft::tick);
    }
    assert_eq!((raft.leader_hint(), raft.vote()), (Some(2), None));
    let ready = drive(&mut raft, |r| r.step(3, vote(1, (5, 1), false)));
    assert_eq!(vote_reply(&ready), Some((1, false)));
}

#[test]
fn a_pre_vote_for_another_term_does_not_count() {
    let mut raft = Raft::new(config(1, members(1..=3)), restored(4, &[]));
    ticks_to_campaign(&mut raft);
    for (term, role) in [(4, Role::PreCandidate), (5, Role::Candidate)] {
        let grant = Message::VoteReply {
            term,
            granted: true,
            pre: true,
        };
        drive(&mut raft, |r| r.step(2, grant));
        assert_eq!(raft.role(), role);
    }
}
