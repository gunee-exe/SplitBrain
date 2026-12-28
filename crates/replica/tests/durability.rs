//! When the disk is written, and that any crash can be recovered from.
mod common;

use common::*;
use sb_raft::{Bug, BugSet};
use sb_replica::{Input, Replica};
use sb_storage::{Disk, MemDisk};
use std::io;

#[test]
fn everything_written_asks_for_a_sync() {
    let mut c = Cluster::new(3, BugSet::NONE, 0);
    let leader = c.elect();
    let replica = c.replica(leader);
    let cmd = append(1, 1, "a");
    let out = replica.handle(Input::Client { req: 1, cmd }).unwrap();
    assert!(out.needs_sync);
    // Heartbeats change nothing durable, and must not cost an fsync.
    for _ in 0..4 {
        assert!(!replica.handle(Input::Tick).unwrap().needs_sync);
    }
}

#[test]
fn skip_fsync_bug_writes_but_does_not_say_so() {
    let mut c = Cluster::new(3, BugSet::NONE.with(Bug::SkipFsync), 0);
    let leader = c.elect();
    let replica = c.replica(leader);
    let before = replica.disk().clone();
    let cmd = append(1, 1, "a");
    let out = replica.handle(Input::Client { req: 1, cmd }).unwrap();
    assert!(!out.needs_sync);
    assert_ne!(replica.disk(), &before);
}

/// Remembers the disk contents after every operation.
#[derive(Default)]
struct Recording {
    disk: MemDisk,
    images: Vec<MemDisk>,
}

impl Recording {
    fn record(&mut self, op: impl FnOnce(&mut MemDisk) -> io::Result<()>) -> io::Result<()> {
        op(&mut self.disk)?;
        self.images.push(self.disk.clone());
        Ok(())
    }
}

impl Disk for Recording {
    fn list(&self) -> io::Result<Vec<String>> {
        self.disk.list()
    }
    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        self.disk.read(file)
    }
    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        // Half-written first: a crash can hit in the middle of a write.
        let (head, tail) = bytes.split_at(bytes.len() / 2);
        self.record(|d| d.append(file, head))?;
        self.record(|d| d.append(file, tail))
    }
    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        self.record(|d| d.truncate(file, len))
    }
    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.record(|d| d.delete(file))
    }
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Takes a lone replica through writes and snapshots, then reopens every state its disk ever
/// had. Acknowledged writes must be there, once.
#[test]
fn every_moment_is_a_good_moment_to_crash() {
    let cfg = || config(1, 1, BugSet::NONE, 3);
    let mut r = Replica::open(cfg(), Recording::default()).unwrap();
    for _ in 0..20 {
        drive(&mut r, Input::Tick);
    }
    // Number of images when each write was acknowledged.
    let mut acknowledged = Vec::new();
    for seq in 1..=12 {
        let cmd = append(1, seq, &format!("{seq}."));
        drive(&mut r, Input::Client { req: seq, cmd });
        acknowledged.push(r.disk().images.len());
    }
    let images = r.into_disk().images;
    assert!(images.len() > 30);

    for (i, image) in images.iter().enumerate() {
        let mut r = Replica::open(cfg(), image.clone()).unwrap_or_else(|e| panic!("{i}: {e}"));
        for _ in 0..25 {
            drive(&mut r, Input::Tick);
        }
        let durable = acknowledged.iter().filter(|&&n| n <= i + 1).count();
        // One more write may have made it to disk without having been acknowledged.
        let expect = |n: usize| (1..=n).map(|s| format!("{s}.")).collect::<String>();
        let value = r.kv().get("k").unwrap_or_default();
        assert!(
            value == expect(durable) || value == expect(durable + 1),
            "image {i}: {value:?} after {durable} acknowledged writes"
        );
    }
}
