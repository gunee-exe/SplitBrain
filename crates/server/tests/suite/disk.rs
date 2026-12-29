use crate::scratch::Scratch;
use sb_raft::{BugSet, Entry, HardState, Payload};
use sb_server::disk::FileDisk;
use sb_storage::{Disk, MemDisk, Wal};
use std::fs;
use std::io::ErrorKind;

/// Every file with its contents, sorted by name.
fn contents(disk: &impl Disk) -> Vec<(String, Vec<u8>)> {
    let mut names = disk.list().unwrap();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let bytes = disk.read(&name).unwrap();
            (name, bytes)
        })
        .collect()
}

#[test]
fn behaves_like_the_disk_in_memory() {
    fn exercise(disk: &mut impl Disk) -> Vec<(String, Vec<u8>)> {
        disk.append("a", b"hello").unwrap();
        disk.append("b", b"gone").unwrap();
        disk.sync().unwrap();
        disk.append("a", b" world").unwrap();
        disk.truncate("a", 7).unwrap();
        // Appending goes to the new end, not to where the file used to end.
        disk.append("a", b"!").unwrap();
        disk.delete("b").unwrap();
        disk.append("c", b"").unwrap();
        disk.sync().unwrap();
        contents(disk)
    }
    let scratch = Scratch::new();
    let on_file = exercise(&mut FileDisk::open(scratch.path()).unwrap());
    let in_memory = exercise(&mut MemDisk::default());
    assert_eq!(on_file, in_memory);
    assert_eq!(on_file[0], ("a".to_owned(), b"hello w!".to_vec()));
}

#[test]
fn misuse_fails_the_way_it_does_in_memory() {
    fn errors(disk: &mut impl Disk) -> Vec<ErrorKind> {
        disk.append("a", b"abc").unwrap();
        vec![
            disk.read("nope").unwrap_err().kind(),
            disk.truncate("nope", 0).unwrap_err().kind(),
            disk.delete("nope").unwrap_err().kind(),
            // Growing a file this way would fill it with zeros.
            disk.truncate("a", 4).unwrap_err().kind(),
        ]
    }
    let scratch = Scratch::new();
    let on_file = errors(&mut FileDisk::open(scratch.path()).unwrap());
    assert_eq!(on_file, errors(&mut MemDisk::default()));
}

#[test]
fn contents_survive_reopening() {
    let scratch = Scratch::new();
    let mut disk = FileDisk::open(scratch.path()).unwrap();
    disk.append("a", b"one").unwrap();
    disk.sync().unwrap();
    drop(disk);

    let mut disk = FileDisk::open(scratch.path()).unwrap();
    disk.append("a", b"two").unwrap();
    disk.sync().unwrap();
    assert_eq!(disk.read("a").unwrap(), b"onetwo");
}

#[test]
fn creates_missing_directories() {
    let scratch = Scratch::new();
    let dir = scratch.path().join("x/y/z");
    let mut disk = FileDisk::open(&dir).unwrap();
    disk.append("a", b"1").unwrap();
    disk.sync().unwrap();
    assert_eq!(fs::read(dir.join("a")).unwrap(), b"1");
}

/// Three servers started by one shell loop all find that `--data /tmp/sb/N` has no parent yet.
#[test]
fn servers_starting_together_may_share_a_missing_parent() {
    let scratch = Scratch::new();
    for round in 0..200 {
        let parent = scratch.path().join(round.to_string());
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for id in 1..=3 {
                let (parent, start) = (&parent, &start);
                scope.spawn(move || {
                    start.wait();
                    FileDisk::open(&parent.join(id.to_string())).unwrap();
                });
            }
        });
    }
}

#[test]
fn a_directory_has_one_owner_at_a_time() {
    let scratch = Scratch::new();
    let first = FileDisk::open(scratch.path()).unwrap();
    let second = FileDisk::open(scratch.path()).unwrap_err();
    assert_eq!(second.kind(), ErrorKind::WouldBlock);
    assert!(second.to_string().contains("in use"), "{second}");
    drop(first);
    FileDisk::open(scratch.path()).unwrap();
}

/// fsync reports a write-back error once and then forgets it, pages lost and all. So a second
/// attempt that succeeds means nothing, and must not be allowed to.
#[test]
fn a_failure_is_final() {
    let scratch = Scratch::new();
    let mut disk = FileDisk::open(scratch.path()).unwrap();
    // A directory where a file is expected: the simplest write error to provoke as root.
    fs::create_dir(scratch.path().join("a")).unwrap();
    disk.append("a", b"1").unwrap_err();
    fs::remove_dir(scratch.path().join("a")).unwrap();
    let error = disk.sync().unwrap_err();
    assert!(error.to_string().contains("earlier"), "{error}");
    disk.append("b", b"1").unwrap_err();
}

#[test]
fn a_log_on_files_recovers() {
    let scratch = Scratch::new();
    let hard = HardState {
        term: 3,
        vote: Some(2),
    };
    let entry = Entry {
        term: 3,
        index: 1,
        payload: Payload::Command(b"x".to_vec()),
    };
    {
        let mut disk = FileDisk::open(scratch.path()).unwrap();
        let (mut wal, _) = Wal::open(&mut disk, BugSet::NONE).unwrap();
        wal.append(&mut disk, Some(hard), std::slice::from_ref(&entry))
            .unwrap();
        disk.sync().unwrap();
        wal.on_synced(&mut disk).unwrap();
    }
    let mut disk = FileDisk::open(scratch.path()).unwrap();
    let (_, restored) = Wal::open(&mut disk, BugSet::NONE).unwrap();
    assert_eq!(restored.hard_state, hard);
    assert_eq!(restored.entries, [entry]);
}
