use crate::support::*;
use sb_raft::*;

fn served(c: &Cluster, id: NodeId) -> Vec<u64> {
    c.hosts[&id].reads.iter().map(|r| r.ctx).collect()
}

#[test]
fn a_read_waits_for_a_round_that_started_after_it() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.tick(1);
    c.tick(1);
    let earlier = std::mem::take(&mut c.wire);
    assert!(!earlier.is_empty(), "a heartbeat is in flight");
    c.read(1, 7).unwrap();
    let own_round = std::mem::take(&mut c.wire);
    c.wire = earlier;
    c.settle();
    assert_eq!(
        served(&c, 1),
        [0; 0],
        "those followers may have moved on since"
    );
    c.wire = own_round;
    c.settle();
    assert_eq!(served(&c, 1), [7]);
}

#[test]
fn reads_issued_together_share_a_round() {
    let mut c = Cluster::new(3);
    c.elect(1);
    let raft = &mut c.hosts.get_mut(&1).unwrap().raft;
    let ready = drive(raft, |r| (0..50).for_each(|ctx| r.read_index(ctx).unwrap()));
    assert_eq!(ready.messages.len(), 2);
}

#[test]
fn a_lone_voter_confirms_itself() {
    let mut c = Cluster::new(1);
    c.elect(1);
    c.read(1, 1).unwrap();
    assert_eq!(c.hosts[&1].reads, [ReadReady { ctx: 1, index: 1 }]);
}

#[test]
fn a_new_leader_holds_reads_until_it_commits_in_its_term() {
    let mut c = lagging_successor(BugSet::NONE);
    c.read(2, 1).unwrap();
    // Followers confirm its leadership by rejecting its probes, which commits nothing.
    deliver_one_round(&mut c);
    assert!(c.raft(2).commit_index() < c.ledger.len());
    assert_eq!(served(&c, 2), [0; 0]);
    c.run(4);
    assert_eq!(served(&c, 2), [1]);
    assert!(c.hosts[&2].reads[0].index >= c.ledger.len() - 1);
    c.assert_safe();
}

/// Server 1 committed a write with server 2's help and died before telling anyone. Server 2
/// leads now, has the write, but does not know it is committed. Server 3 lacks it.
pub fn lagging_successor(bugs: BugSet) -> Cluster {
    let mut c = Cluster::with(3, |cfg| cfg.bugs = bugs);
    c.elect(1);
    c.run(2);
    c.cut_between(1, 3);
    c.propose(1, "x").unwrap();
    c.settle();
    assert_eq!((c.ledger.len(), c.raft(2).commit_index()), (2, 1));
    c.crash(1);
    c.campaign(2);
    c
}

/// Delivers what is in flight and the direct answers to it, nothing further.
pub fn deliver_one_round(c: &mut Cluster) {
    for _ in 0..2 {
        for packet in std::mem::take(&mut c.wire) {
            if c.passes(&packet) {
                c.step(packet);
            }
        }
    }
}

#[test]
fn reads_are_aborted_when_leadership_is_lost() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(1);
    c.read(1, 1).unwrap();
    c.read(1, 2).unwrap();
    c.elect(2);
    c.propose(2, "newer").unwrap();
    c.settle();
    c.heal();
    c.run(4);
    assert_eq!(
        (served(&c, 1), &c.hosts[&1].aborted[..]),
        (vec![], &[1, 2][..])
    );
}

#[test]
fn an_isolated_leader_gives_up_on_its_reads_by_itself() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.isolate(1);
    c.read(1, 1).unwrap();
    c.run(3 * ELECTION_TICKS);
    assert_eq!(c.hosts[&1].aborted, [1]);
}

#[test]
fn acknowledgements_from_outside_the_configuration_do_not_confirm() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.propose_config(1, 1..=2).unwrap();
    c.settle();
    c.cut_between(1, 2);
    c.read(1, 1).unwrap();
    let term = c.raft(1).term();
    let ack = Message::AppendReply {
        term,
        success: true,
        match_index: 2,
        seq: u64::MAX,
    };
    c.step(Packet {
        from: 3,
        to: 1,
        msg: ack,
    });
    c.settle();
    assert_eq!(served(&c, 1), [0; 0]);
}

#[test]
fn a_leader_on_its_way_out_does_not_vouch_for_itself() {
    let mut c = Cluster::new(3);
    c.elect(1);
    c.cut_between(1, 3);
    c.propose_config(1, 2..=3).unwrap();
    c.read(1, 1).unwrap();
    c.settle();
    assert_eq!(
        served(&c, 1),
        [0; 0],
        "2 alone is not a majority of {{2, 3}}"
    );
}

#[test]
fn an_older_acknowledgement_arriving_late_takes_nothing_back() {
    let mut c = Cluster::new(5);
    c.elect(1);
    c.tick(1);
    c.tick(1);
    let mut earlier = std::mem::take(&mut c.wire);
    earlier.retain(|p| p.to == 2);
    c.read(1, 7).unwrap();
    let mut own_round = std::mem::take(&mut c.wire);
    own_round.retain(|p| p.to <= 3);
    // Server 2 answers the round and then a heartbeat from before it, server 3 the round.
    own_round.splice(1..1, earlier);
    c.wire = own_round;
    c.settle();
    assert_eq!(served(&c, 1), [7]);
}
