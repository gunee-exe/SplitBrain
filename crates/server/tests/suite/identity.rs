use crate::scratch::Scratch;
use sb_raft::Membership;
use sb_server::disk::FileDisk;
use sb_server::identity::Identity;
use sb_storage::Disk;
use std::fs;

fn identity(id: u64, founding: &[u64]) -> Identity {
    Identity {
        id,
        founding: Membership {
            voters: founding.iter().copied().collect(),
        },
    }
}

#[test]
fn the_first_boot_decides_the_founding_voters() {
    let scratch = Scratch::new();
    let disk = FileDisk::open(scratch.path()).unwrap();
    let first = identity(1, &[1, 2, 3]);
    assert_eq!(first.clone().claim(&disk).unwrap(), first);
    // Later command lines list more servers, or say --join: that must not rewrite history.
    assert_eq!(identity(1, &[1, 2, 3, 4]).claim(&disk).unwrap(), first);
    assert_eq!(identity(1, &[]).claim(&disk).unwrap(), first);
}

#[test]
fn a_joining_server_stays_one() {
    let scratch = Scratch::new();
    let disk = FileDisk::open(scratch.path()).unwrap();
    let joined = identity(4, &[]);
    assert_eq!(joined.clone().claim(&disk).unwrap(), joined);
    assert_eq!(identity(4, &[1, 2, 3, 4]).claim(&disk).unwrap(), joined);
}

#[test]
fn another_servers_directory_is_refused() {
    let scratch = Scratch::new();
    let disk = FileDisk::open(scratch.path()).unwrap();
    identity(1, &[1, 2, 3]).claim(&disk).unwrap();
    let error = identity(2, &[1, 2, 3]).claim(&disk).unwrap_err();
    assert!(error.to_string().contains("server 1"), "{error}");
}

#[test]
fn a_log_without_an_owner_is_refused() {
    let scratch = Scratch::new();
    let mut disk = FileDisk::open(scratch.path()).unwrap();
    disk.append("wal-0000000000000001", b"").unwrap();
    identity(1, &[1]).claim(&disk).unwrap_err();
}

/// Whoever deletes a log that fails to open also deletes the votes in it. An empty log is only
/// right for a server that has never had one.
#[test]
fn a_log_that_has_vanished_is_not_replaced_by_an_empty_one() {
    let scratch = Scratch::new();
    let mut disk = FileDisk::open(scratch.path()).unwrap();
    let us = identity(1, &[1, 2, 3]);
    us.clone().claim(&disk).unwrap();
    // Killed before there was a log.
    us.clone().claim(&disk).unwrap();

    disk.append("wal-0000000000000001", b"").unwrap();
    us.log_exists(&disk).unwrap();
    assert_eq!(us.clone().claim(&disk).unwrap(), us);
    disk.delete("wal-0000000000000001").unwrap();
    let error = us.claim(&disk).unwrap_err();
    assert!(error.to_string().contains("new number"), "{error}");
}

#[test]
fn a_damaged_file_is_refused() {
    for text in [
        "",
        "splitbrain 1\n",
        "splitbrain 1\nid one\nfounding 1\n",
        "splitbrain 1\nid 1\nfounding 1 x\n",
        "splitbrain 9\nid 1\nfounding 1\n",
        "splitbrain 1\nid 1\nfounding 1\nmore\n",
    ] {
        let scratch = Scratch::new();
        let disk = FileDisk::open(scratch.path()).unwrap();
        fs::write(scratch.path().join("identity"), text).unwrap();
        identity(1, &[1]).claim(&disk).expect_err(text);
    }
}
