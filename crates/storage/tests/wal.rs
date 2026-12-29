//! Segment lifecycle, damage that is not a torn tail, misuse, and the `accept-torn-writes` bug.
mod common;

use common::gen::Rng;
use common::model::{entries, hard, snapshot, Step};
use sb_raft::{Bug, BugSet, Entry, Payload, Restored};
use sb_storage::crc32::crc32;
use sb_storage::{Disk, MemDisk, Wal};
use std::io::{self, ErrorKind};

const FIRST: &str = "wal-0000000000000001";
const SECOND: &str = "wal-0000000000000002";
/// Size of a barrier record: frame header, kind, its own offset.
const BARRIER: usize = 8 + 1 + 8;

fn open(disk: &mut MemDisk) -> io::Result<(Wal, Restored)> {
    Wal::open(disk, BugSet::NONE)
}

fn recover(disk: &MemDisk) -> io::Result<Restored> {
    open(&mut disk.clone()).map(|(_, restored)| restored)
}

fn size(disk: &MemDisk, file: &str) -> usize {
    disk.read(file).unwrap().len()
}

fn rewrite(disk: &mut MemDisk, file: &str, edit: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = disk.read(file).unwrap();
    edit(&mut bytes);
    disk.truncate(file, 0).unwrap();
    disk.append(file, &bytes).unwrap();
}

/// Byte offsets of the records in a segment, and its end.
fn offsets(bytes: &[u8]) -> Vec<usize> {
    let mut at = 0;
    let mut out = vec![0];
    while at < bytes.len() {
        let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        at += 8 + len as usize;
        out.push(at);
    }
    out
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u32;
    [&len.to_le_bytes(), &crc32(payload).to_le_bytes(), payload].concat()
}

/// Three synced batches "a", "b", "c" in one segment.
fn three_batches() -> MemDisk {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    for (i, data) in (1..).zip(["a", "b", "c"]) {
        wal.append(&mut disk, Some(hard(i, None)), &entries(i, i, data))
            .unwrap();
        wal.on_synced(&mut disk).unwrap();
    }
    disk
}

fn kind<T>(result: io::Result<T>) -> ErrorKind {
    result.err().expect("must fail").kind()
}

#[test]
fn an_empty_directory_is_a_fresh_node() {
    let mut disk = MemDisk::default();
    let (_, restored) = open(&mut disk).unwrap();
    assert_eq!(restored, Restored::default());
    assert_eq!(disk.list().unwrap(), [FIRST]);
    assert_eq!(recover(&disk).unwrap(), Restored::default());
}

#[test]
fn unrelated_files_are_left_alone() {
    let mut disk = MemDisk::default();
    let strangers = [
        "LOCK",
        "wal-1",
        "wal-000000000000000G",
        "wal-000000000000000A",
    ];
    for name in strangers {
        disk.append(name, b"?").unwrap();
    }
    open(&mut disk).unwrap();
    open(&mut disk).unwrap();
    for name in strangers {
        assert_eq!(disk.read(name).unwrap(), b"?");
    }
}

#[test]
fn old_segments_go_only_once_the_new_one_is_durable() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.append(&mut disk, Some(hard(1, Some(1))), &entries(1, 1, "abc"))
        .unwrap();
    wal.install_snapshot(
        &mut disk,
        &snapshot(2, 1),
        hard(1, Some(1)),
        &entries(1, 3, "c"),
    )
    .unwrap();
    assert_eq!(disk.list().unwrap(), [FIRST, SECOND]);
    wal.on_synced(&mut disk).unwrap();
    assert_eq!(disk.list().unwrap(), [SECOND]);
    assert_eq!(
        recover(&disk).unwrap(),
        Restored {
            hard_state: hard(1, Some(1)),
            snapshot: Some(snapshot(2, 1)),
            entries: entries(1, 3, "c"),
        }
    );
}

#[test]
fn recovery_removes_the_old_segment_a_crash_left_behind() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.install_snapshot(&mut disk, &snapshot(5, 1), hard(1, None), &[])
        .unwrap();
    open(&mut disk).unwrap();
    assert_eq!(disk.list().unwrap(), [SECOND]);
}

#[test]
fn an_empty_write_leaves_no_trace() {
    let mut disk = three_batches();
    let before = size(&disk, FIRST);
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.append(&mut disk, None, &[]).unwrap();
    assert_eq!(size(&disk, FIRST), before);
}

/// Data written by one build must be readable by the next.
#[test]
fn the_file_format_is_pinned() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.append(&mut disk, Some(hard(2, Some(7))), &entries(2, 1, "a"))
        .unwrap();
    #[rustfmt::skip]
    let checkpoint = [
        1, 1,                       // kind, version
        1, 0, 0, 0, 0, 0, 0, 0,     // segment
        0, 0, 0, 0, 0, 0, 0, 0, 0,  // term 0, no vote
        0,                          // no snapshot
        0, 0, 0, 0,                 // no entries
    ];
    let barrier = [3, 32, 0, 0, 0, 0, 0, 0, 0]; // kind, own offset
    #[rustfmt::skip]
    let batch = [
        2,                          // kind
        1,                          // hard state follows
        2, 0, 0, 0, 0, 0, 0, 0,     // term
        1, 7, 0, 0, 0, 0, 0, 0, 0,  // vote
        1, 0, 0, 0,                 // one entry
        2, 0, 0, 0, 0, 0, 0, 0,     // term
        1, 0, 0, 0, 0, 0, 0, 0,     // index
        1, 1, 0, 0, 0, b'a',        // command
    ];
    let expected = [frame(&checkpoint), frame(&barrier), frame(&batch)].concat();
    assert_eq!(disk.read(FIRST).unwrap(), expected);
}

// Damage ---------------------------------------------------------------------------------------

#[test]
fn a_torn_tail_is_cut_off() {
    let mut disk = three_batches();
    let end = size(&disk, FIRST);
    disk.append(FIRST, &frame(b"whatever")[..10]).unwrap();
    let restored = recover(&disk).unwrap();
    assert_eq!(restored.entries.len(), 3);
    open(&mut disk).unwrap();
    assert_eq!(size(&disk, FIRST), end);
}

/// `crc32("") == 0`, so eight zero bytes would pass for an empty record.
#[test]
fn a_zero_filled_tail_is_not_a_run_of_empty_records() {
    for zeros in 1..40 {
        let mut disk = three_batches();
        let end = size(&disk, FIRST);
        disk.append(FIRST, &vec![0; zeros]).unwrap();
        let (_, restored) = open(&mut disk).unwrap();
        assert_eq!(restored.entries.len(), 3);
        assert_eq!(size(&disk, FIRST), end);
    }
}

#[test]
fn a_flipped_bit_in_data_known_to_be_durable_is_an_error_not_a_shorter_log() {
    let disk = three_batches();
    let bytes = disk.read(FIRST).unwrap();
    let records = offsets(&bytes);
    // checkpoint, (barrier, batch) x 3. The last barrier vouches for everything before it.
    assert_eq!(records.len(), 1 + 7);
    let vouched = records[5];
    for at in 0..vouched {
        for bit in 0..8 {
            let mut disk = disk.clone();
            rewrite(&mut disk, FIRST, |b| b[at] ^= 1 << bit);
            assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData, "byte {at}");
        }
    }
}

/// The honest limit: nothing after the final batch proves that it was ever synced, so damage
/// there is indistinguishable from a torn write.
#[test]
fn damage_to_the_very_last_batch_looks_like_a_torn_write() {
    let disk = three_batches();
    let bytes = disk.read(FIRST).unwrap();
    for at in offsets(&bytes)[5]..bytes.len() {
        let mut disk = disk.clone();
        rewrite(&mut disk, FIRST, |b| b[at] ^= 1);
        assert_eq!(recover(&disk).unwrap().entries.len(), 2);
    }
}

#[test]
fn a_segment_that_was_durable_is_never_skipped_in_favour_of_an_older_one() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    let old = disk.read(FIRST).unwrap();
    wal.install_snapshot(&mut disk, &snapshot(5, 1), hard(4, Some(1)), &[])
        .unwrap();
    wal.on_synced(&mut disk).unwrap();
    wal.append(&mut disk, None, &entries(4, 6, "x")).unwrap();
    rewrite(&mut disk, SECOND, |b| b[20] ^= 1);

    // The old segment is gone ...
    assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData);
    // ... or its deletion was undone by a crash. Its term and vote are stale either way.
    disk.append(FIRST, &old).unwrap();
    assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData);
}

#[test]
fn a_torn_first_segment_is_a_fresh_node_only_if_it_never_held_anything() {
    let mut fresh = MemDisk::default();
    open(&mut fresh).unwrap();
    let len = size(&fresh, FIRST);
    for cut in 0..len {
        let mut disk = fresh.clone();
        disk.truncate(FIRST, cut as u64).unwrap();
        assert_eq!(recover(&disk).unwrap(), Restored::default());
    }
    let mut disk = fresh;
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.append(&mut disk, None, &entries(1, 1, "a")).unwrap();
    // Even with no barrier left to vouch for the checkpoint, the length gives it away.
    rewrite(&mut disk, FIRST, |b| {
        b[9] ^= 1;
        b.truncate(len + 1);
    });
    assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData);
}

/// Clients choose the bytes inside commands. A torn command that contains something shaped like
/// a barrier must not turn a routine crash into a refusal to start.
#[test]
fn a_barrier_forged_inside_a_command_is_not_believed() {
    for claimed_offset in [0_u64, 1000] {
        let mut barrier = vec![3];
        barrier.extend(claimed_offset.to_le_bytes());
        let mut disk = three_batches();
        let end = size(&disk, FIRST);
        let (mut wal, _) = open(&mut disk).unwrap();
        let evil = Entry {
            term: 3,
            index: 4,
            payload: Payload::Command(frame(&barrier)),
        };
        wal.append(&mut disk, None, &[evil]).unwrap();
        // Damage the outer record only; the forged one inside stays intact.
        rewrite(&mut disk, FIRST, |b| b[end + BARRIER + 8] ^= 1);
        assert_eq!(recover(&disk).unwrap().entries.len(), 3);
    }
}

/// The first thing every leader writes, and the smallest entry there is.
#[test]
fn a_lone_noop_is_read_back() {
    let noop = Entry {
        term: 1,
        index: 1,
        payload: Payload::Noop,
    };
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.append(&mut disk, None, std::slice::from_ref(&noop))
        .unwrap();
    assert_eq!(recover(&disk).unwrap().entries, [noop]);
}

/// One sync can cover several snapshots.
#[test]
fn all_old_segments_go_at_once() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    for index in 1..=3 {
        wal.install_snapshot(&mut disk, &snapshot(index, 1), hard(1, None), &[])
            .unwrap();
    }
    wal.on_synced(&mut disk).unwrap();
    assert_eq!(disk.list().unwrap(), ["wal-0000000000000004"]);
}

#[test]
fn a_valid_checksum_over_nonsense_is_an_error() {
    for payload in [&[99][..], &[2, 7], &[3, 0]] {
        let mut disk = three_batches();
        disk.append(FIRST, &frame(payload)).unwrap();
        assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData);
    }
}

#[test]
fn a_segment_under_another_name_is_an_error() {
    let mut disk = three_batches();
    let bytes = disk.read(FIRST).unwrap();
    disk.append(SECOND, &bytes).unwrap();
    assert_eq!(kind(recover(&disk)), ErrorKind::InvalidData);
}

/// Checksums are no defence against a hostile file; decoding still must not panic.
#[test]
fn arbitrary_payloads_with_valid_checksums_never_panic() {
    let mut disk = three_batches();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.install_snapshot(
        &mut disk,
        &snapshot(3, 3),
        hard(3, None),
        &entries(3, 4, "xy"),
    )
    .unwrap();
    let bytes = disk.read(SECOND).unwrap();
    let mut rng = Rng::new(3);
    let last_possible = Entry {
        term: u64::MAX,
        index: u64::MAX,
        payload: Payload::Noop,
    };
    for at in 8..bytes.len() {
        for byte in [0, 1, 0x7f, 0xff, rng.next() as u8] {
            let mut payload = bytes[8..].to_vec();
            payload[at - 8] = byte;
            let mut disk = MemDisk::default();
            disk.append(SECOND, &frame(&payload)).unwrap();
            for bugs in [BugSet::NONE, BugSet::NONE.with(Bug::AcceptTornWrites)] {
                if let Ok((mut wal, _)) = Wal::open(&mut disk.clone(), bugs) {
                    let entries = std::slice::from_ref(&last_possible);
                    let _ = wal.append(&mut disk.clone(), None, entries);
                }
            }
        }
    }
}

// Misuse and I/O errors ------------------------------------------------------------------------

#[test]
fn writes_that_would_corrupt_the_log_are_refused_and_change_nothing() {
    let mut disk = MemDisk::default();
    let (mut wal, _) = open(&mut disk).unwrap();
    wal.install_snapshot(
        &mut disk,
        &snapshot(5, 2),
        hard(3, None),
        &entries(3, 6, "ab"),
    )
    .unwrap();
    let before = disk.clone();
    let gap = [entries(3, 8, "a"), entries(3, 10, "b")].concat();
    let refused = [
        Step::Append(None, entries(3, 9, "x")),    // leaves a hole
        Step::Append(None, entries(3, 5, "x")),    // already in the snapshot
        Step::Append(None, entries(3, 0, "x")),    // there is no entry 0
        Step::Append(None, gap),                   // hole inside the batch
        Step::Append(Some(hard(2, None)), vec![]), // term goes back
        Step::Snapshot(snapshot(4, 2), hard(3, None), vec![]), // snapshot goes back
        Step::Snapshot(snapshot(6, 2), hard(2, None), vec![]), // term goes back
        Step::Snapshot(snapshot(6, 2), hard(3, None), entries(3, 8, "x")), // tail not adjacent
    ];
    for step in refused {
        assert_eq!(
            kind(step.run(&mut wal, &mut disk)),
            ErrorKind::InvalidInput,
            "{step:?}"
        );
        assert_eq!(disk, before);
    }
    wal.append(&mut disk, None, &entries(3, 8, "c")).unwrap();
}

/// Writes half of the next append, then fails.
struct Failing(MemDisk);

impl Disk for Failing {
    fn list(&self) -> io::Result<Vec<String>> {
        self.0.list()
    }
    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        self.0.read(file)
    }
    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        self.0.append(file, &bytes[..bytes.len() / 2])?;
        Err(io::Error::other("disk full"))
    }
    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        self.0.truncate(file, len)
    }
    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.0.delete(file)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.0.sync()
    }
}

/// Appending after half a record would hide everything that follows from recovery.
#[test]
fn after_a_failed_write_the_log_refuses_to_go_on_until_reopened() {
    let steps = [
        Step::Append(None, entries(3, 4, "d")),
        Step::Snapshot(snapshot(3, 3), hard(3, None), vec![]),
    ];
    for step in steps {
        let mut failing = Failing(three_batches());
        let (mut wal, before) = open(&mut failing.0).unwrap();
        step.run(&mut wal, &mut failing).unwrap_err();

        let mut disk = failing.0;
        step.run(&mut wal, &mut disk).unwrap_err();
        wal.on_synced(&mut disk).unwrap_err();

        let (mut wal, restored) = open(&mut disk).unwrap();
        assert_eq!(restored, before);
        step.run(&mut wal, &mut disk).unwrap();
        assert_eq!(recover(&disk).unwrap(), step.apply(&before));
    }
}

// The bug --------------------------------------------------------------------------------------

fn recover_without_checksums(disk: &MemDisk) -> io::Result<Restored> {
    let bugs = BugSet::NONE.with(Bug::AcceptTornWrites);
    Wal::open(&mut disk.clone(), bugs).map(|(_, restored)| restored)
}

#[test]
fn accept_torn_writes_believes_a_damaged_but_decodable_record() {
    let mut disk = three_batches();
    rewrite(&mut disk, FIRST, |b| *b.last_mut().unwrap() = b'?');
    assert_eq!(recover(&disk).unwrap().entries.len(), 2);

    let fooled = recover_without_checksums(&disk).unwrap();
    assert_eq!(fooled.entries[2].payload, Payload::Command(vec![b'?']));
}

#[test]
fn accept_torn_writes_still_stops_where_nothing_can_be_decoded() {
    let good = three_batches();
    let mut short = good.clone();
    short
        .truncate(FIRST, size(&good, FIRST) as u64 - 1)
        .unwrap();
    let mut zeros = good.clone();
    zeros.append(FIRST, &[0; 64]).unwrap();
    assert_eq!(recover_without_checksums(&short).unwrap().entries.len(), 2);
    assert_eq!(recover_without_checksums(&zeros).unwrap().entries.len(), 3);
}

#[test]
fn accept_torn_writes_changes_nothing_on_an_undamaged_log() {
    let disk = three_batches();
    let restored = recover(&disk).unwrap();
    assert_eq!(recover_without_checksums(&disk).unwrap(), restored);
    assert_eq!(restored.hard_state, hard(3, None));
}
