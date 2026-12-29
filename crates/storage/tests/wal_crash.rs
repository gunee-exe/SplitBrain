//! Crashes a scripted workload at every disk operation with every possible outcome, and random
//! workloads at random points. Recovery must always return a state the log actually went
//! through, no older than the last sync.
mod common;

use common::crash_disk::{CrashDisk, Image, Recorder};
use common::gen::Rng;
use common::model::{entries, hard, snapshot, Step};
use sb_raft::{BugSet, Restored};
use sb_storage::{Disk, Wal};
use std::collections::{BTreeMap, BTreeSet};

fn open<D: Disk>(disk: &mut D) -> (Wal, Restored) {
    Wal::open(disk, BugSet::NONE).expect("a crash is never reported as corruption")
}

fn reopen(image: Image) -> Restored {
    open(&mut CrashDisk::from(image)).1
}

/// `None` is a sync followed by `on_synced`.
fn script() -> Vec<Option<Step>> {
    use Step::{Append, Snapshot};
    vec![
        Some(Append(Some(hard(1, Some(1))), entries(1, 1, "abc"))),
        None,
        Some(Append(None, entries(1, 4, "d"))),
        // Two unsynced writes to one segment, the second replacing a durable suffix.
        Some(Append(Some(hard(2, None)), entries(2, 3, "C"))),
        None,
        // Replaced by identical entries plus one: losing 2..=3 half-way would lose acknowledged data.
        Some(Append(
            None,
            [entries(1, 2, "b"), entries(2, 3, "CD")].concat(),
        )),
        None,
        // Compaction with unsynced appends on both sides of the segment switch.
        Some(Append(Some(hard(3, Some(2))), vec![])),
        Some(Snapshot(
            snapshot(2, 1),
            hard(3, Some(2)),
            entries(2, 3, "CD"),
        )),
        Some(Append(None, entries(3, 5, "e"))),
        None,
        Some(Append(None, entries(3, 6, "f"))),
        None,
        // Two snapshots between syncs: three segments alive, two of them volatile.
        Some(Snapshot(
            snapshot(4, 2),
            hard(3, Some(2)),
            entries(3, 5, "ef"),
        )),
        Some(Snapshot(snapshot(9, 4), hard(4, None), vec![])),
        None,
        // The old segments' deletion is still volatile when the next snapshot arrives.
        Some(Snapshot(snapshot(10, 4), hard(5, Some(3)), vec![])),
        None,
        Some(Append(None, entries(5, 11, "z"))),
        None,
    ]
}

/// A moment at which a crash may happen, and which states recovery may then return.
struct Moment {
    disk: CrashDisk,
    synced: usize,
    written: usize,
}

/// Runs the script; returns all moments and the states the log went through.
fn run_script() -> (Vec<Moment>, Vec<Restored>) {
    let mut states = vec![Restored::default()];
    let mut moments = Vec::new();
    let mut disk = Recorder::new(CrashDisk::default());
    let (mut wal, restored) = open(&mut disk);
    assert_eq!(restored, states[0]);
    let mut synced = 0;
    let mut record = |disk: &mut Recorder, synced, written| {
        moments.extend(disk.take_moments().into_iter().map(|disk| Moment {
            disk,
            synced,
            written,
        }));
    };
    record(&mut disk, 0, 0);
    for step in script() {
        match step {
            Some(step) => {
                states.push(step.apply(&states[states.len() - 1]));
                step.run(&mut wal, &mut disk).unwrap();
            }
            None => {
                disk.sync().unwrap();
                synced = states.len() - 1;
                wal.on_synced(&mut disk).unwrap();
            }
        }
        record(&mut disk, synced, states.len() - 1);
    }
    (moments, states)
}

fn assert_allowed(found: &Restored, states: &[Restored], (synced, written): (usize, usize)) {
    assert!(
        states[synced..=written].contains(found),
        "recovered {found:#?}\nwhich is not one of the states {synced}..={written}"
    );
}

#[test]
fn power_failure_at_every_operation_with_every_surviving_prefix() {
    let (moments, states) = run_script();
    let mut images: BTreeMap<Image, BTreeSet<(usize, usize)>> = BTreeMap::new();
    for m in &moments {
        for image in m.disk.crash_images() {
            let windows = images.entry(image).or_default();
            windows.insert((m.synced, m.written));
        }
    }
    println!("{} moments, {} images", moments.len(), images.len());

    let mut second_crashes = 0;
    for (image, windows) in images {
        let mut disk = Recorder::new(image.into());
        let (mut wal, found) = open(&mut disk);
        for window in windows {
            assert_allowed(&found, &states, window);
        }

        // Crash again anywhere inside recovery: the outcome is already decided.
        for moment in disk.take_moments() {
            for image in moment.crash_images() {
                assert_eq!(reopen(image), found, "recovery is not idempotent");
                second_crashes += 1;
            }
        }

        // The log is fully usable: a new write is not hidden behind leftovers.
        let next = found.entries.last().map_or_else(
            || found.snapshot.as_ref().map_or(1, |s| s.meta.last_index + 1),
            |e| e.index + 1,
        );
        let more = Step::Append(Some(hard(9, Some(9))), entries(9, next, "!"));
        let compact = Step::Snapshot(snapshot(next, 9), hard(9, Some(9)), vec![]);
        let mut expected = found;
        for step in [more, compact] {
            step.run(&mut wal, &mut disk).unwrap();
            disk.sync().unwrap();
            wal.on_synced(&mut disk).unwrap();
            expected = step.apply(&expected);
            assert_eq!(reopen(disk.disk.lose_everything()), expected);
        }
    }
    println!("{second_crashes} crashes during recovery");
}

/// `kill -9` leaves unsynced data in the page cache. Recovery reads it, and must not build on
/// it (or delete what it replaces) until it is really on disk.
#[test]
fn power_failure_during_recovery_from_a_process_crash() {
    let (moments, states) = run_script();
    for m in moments {
        let mut disk = Recorder::new(m.disk);
        let (_, found) = open(&mut disk);
        assert_eq!(found, states[m.written], "nothing was lost yet");
        for moment in disk.take_moments() {
            for image in moment.crash_images() {
                assert_allowed(&reopen(image), &states, (m.synced, m.written));
            }
        }
        assert_eq!(
            reopen(disk.disk.lose_everything()),
            found,
            "recovery returned a state that was not durable"
        );
    }
}

/// A random but valid next step. Terms grow slowly so overwrites are common.
fn random_step(rng: &mut Rng, state: &Restored) -> Step {
    let base = state.snapshot.as_ref().map_or(0, |s| s.meta.last_index);
    let last = base + state.entries.len() as u64;
    let term = state.hard_state.term + u64::from(rng.below(4) == 0);
    let vote = rng.flip().then(|| rng.below(3) + 1);
    if rng.below(6) == 0 {
        let at = base + rng.below(last - base + 3);
        let mut tail = state.entries.clone();
        tail.retain(|e| e.index > at);
        return Step::Snapshot(snapshot(at, term), hard(term, vote), tail);
    }
    let first = base + 1 + rng.below(last - base + 1);
    let data = &"abcdef"[..rng.below(6) as usize];
    let hard = rng.flip().then(|| hard(term, vote));
    Step::Append(hard, entries(term, first, data))
}

#[test]
fn random_workloads_across_many_crashes() {
    for seed in 0..1500 {
        let mut rng = Rng::new(seed);
        let mut image = Image::new();
        let mut state = Restored::default();
        for _boot in 0..6 {
            let mut disk = CrashDisk::from(image);
            let (mut wal, found) = open(&mut disk);
            assert_eq!(found, state, "seed {seed}");
            let mut states = vec![state];
            let mut synced = 0;
            for _ in 0..rng.below(12) {
                if rng.below(3) == 0 {
                    disk.sync().unwrap();
                    synced = states.len() - 1;
                    wal.on_synced(&mut disk).unwrap();
                } else {
                    let step = random_step(&mut rng, &states[states.len() - 1]);
                    step.run(&mut wal, &mut disk).unwrap();
                    states.push(step.apply(&states[states.len() - 1]));
                }
            }
            image = disk.random_crash(&mut rng);
            state = reopen(image.clone());
            assert_allowed(&state, &states, (synced, states.len() - 1));
        }
    }
}
