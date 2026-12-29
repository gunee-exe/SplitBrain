//! Contracts between consensus, disk and clients that a lone message is enough to break.
mod common;

use common::*;
use sb_kv::KvStore;
use sb_raft::{
    BugSet, Entry, Index, Membership, Message, Payload, Role, Snapshot, SnapshotMeta, Term,
};
use sb_replica::{ClientResult, Input, Replica};
use sb_storage::MemDisk;

fn voters(ids: std::ops::RangeInclusive<u64>) -> Membership {
    ids.collect()
}

fn node(snapshot_every: u64) -> Replica<MemDisk> {
    Replica::open(
        config(1, 3, BugSet::NONE, snapshot_every),
        MemDisk::default(),
    )
    .unwrap()
}

fn entry(term: Term, index: Index, payload: Payload) -> Entry {
    Entry {
        term,
        index,
        payload,
    }
}

fn from_leader(term: Term, prev: (Index, Term), entries: Vec<Entry>, commit: Index) -> Input {
    let msg = Message::Append {
        term,
        prev_index: prev.0,
        prev_term: prev.1,
        entries,
        commit,
        seq: 1,
    };
    Input::Peer { from: 2, msg }
}

/// Lets node 1 win with the help of node 3.
fn win(r: &mut Replica<MemDisk>) {
    for _ in 0..20 {
        drive(r, Input::Tick);
    }
    for pre in [true, false] {
        let term = r.raft().term() + u64::from(pre);
        let msg = Message::VoteReply {
            term,
            granted: true,
            pre,
        };
        drive(r, Input::Peer { from: 3, msg });
    }
    assert_eq!(r.raft().role(), Role::Leader);
}

#[test]
fn a_received_snapshot_must_be_durable_before_it_is_acknowledged() {
    let mut r = node(0);
    // The term is known already, so the snapshot itself is all there is to sync.
    drive(&mut r, from_leader(1, (0, 0), vec![], 0));
    let snapshot = Snapshot {
        meta: SnapshotMeta {
            last_index: 5,
            last_term: 1,
            membership: voters(1..=3),
        },
        data: KvStore::new(true, true).snapshot(),
    };
    let msg = Message::InstallSnapshot {
        term: 1,
        snapshot,
        seq: 2,
    };
    let out = r.handle(Input::Peer { from: 2, msg }).unwrap();
    assert!(out.needs_sync && !out.messages.is_empty());
}

#[test]
fn a_snapshot_does_not_contain_a_membership_that_is_not_committed_yet() {
    let mut r = node(4);
    let mut entries: Vec<_> = (1..=4).map(|i| entry(1, i, Payload::Noop)).collect();
    entries.push(entry(1, 5, Payload::Config(voters(1..=4))));
    drive(&mut r, from_leader(1, (0, 0), entries, 4));
    assert_eq!(r.snapshot_index(), 4);
    // Another leader never saw the change and overwrites it.
    drive(
        &mut r,
        from_leader(2, (4, 1), vec![entry(2, 5, Payload::Noop)], 4),
    );
    let r = Replica::open(config(1, 3, BugSet::NONE, 4), r.into_disk()).unwrap();
    assert_eq!(r.raft().membership(), &voters(1..=3));
}

#[test]
fn a_write_whose_index_is_proposed_at_again_is_given_up() {
    let mut r = node(0);
    win(&mut r); // the no-op is at 1
    for i in 0..3 {
        let cmd = append(1, i + 1, "lost"); // at 2, 3, 4
        drive(&mut r, Input::Client { req: i + 1, cmd });
    }
    let noop = entry(5, 1, Payload::Noop);
    drive(&mut r, from_leader(5, (0, 0), vec![noop], 0));
    win(&mut r); // the no-op is at 2
    let cmd = append(2, 1, "new"); // at 3
    let out = drive(&mut r, Input::Client { req: 9, cmd });
    assert!(matches!(
        out.replies[..],
        [(2, ClientResult::NotLeader { .. })]
    ));
}
