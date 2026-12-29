//! The write-ahead log.
//!
//! The log is a sequence of segment files `wal-<id as 16 hex digits>`. Each starts with a
//! checkpoint holding everything known at that point (snapshot, hard state, remaining entries),
//! so the newest usable segment alone is the whole log and older ones are garbage. Then follow
//! batches, one per [`Wal::append`], and barriers, which record that a sync has happened.
//!
//! # Why this survives crashes
//!
//! - *Atomicity.* A checkpoint or batch is one checksummed record. A crash either keeps it or
//!   loses it, so an append that replaces a suffix never loses the old suffix without gaining
//!   the new one, and a segment never exists without its hard state and entries.
//! - *Switching segments.* The old segment is deleted only after the new one is durable. If the
//!   new checkpoint is torn it was never synced, and the old segment still has everything that
//!   was.
//! - *Recovering.* `open` syncs before it acts on what it reads, because after a process crash
//!   that may only be in the page cache, and syncs its repairs before returning. Repeating any
//!   part of recovery gives the same result.
//!
//! # What is not detected
//!
//! Damage to synced data is reported as an error, not repaired, but only if something written
//! after that sync proves it was synced. Damage to the last synced batch, or a file that lost
//! its tail or vanished altogether, looks just like a crash.
mod position;
mod record;
mod recovery;

use crate::Disk;
use position::Position;
use recovery::Segment;
use sb_raft::{Bug, BugSet, Entry, HardState, Restored, Snapshot};
use std::io;

const FIRST_SEGMENT: u64 = 1;

/// The writing end of the log. It holds no log data, only what it needs to continue the file.
#[derive(Debug)]
pub struct Wal {
    segment: u64,
    /// Its file name, kept because every append needs it.
    file: String,
    /// Length of the current segment.
    len: u64,
    /// Everything in the segment has been synced and no barrier says so yet.
    barrier_due: bool,
    /// Older segments to delete once the current one is durable.
    obsolete: Vec<u64>,
    position: Position,
    /// A write failed, so the end of the file is unknown.
    broken: bool,
}

impl Wal {
    /// Recovers the log, creating it in an empty directory. What it returns is durable.
    ///
    /// Fails with `InvalidData` if synced data is damaged; the disk is then left untouched.
    pub fn open<D: Disk>(disk: &mut D, bugs: BugSet) -> io::Result<(Wal, Restored)> {
        disk.sync()?;
        let ids = segments(disk)?;
        let verify = !bugs.has(Bug::AcceptTornWrites);
        let Some((id, segment, file_len)) = newest_usable(disk, &ids, verify)? else {
            return Self::create(disk, &ids);
        };

        let torn = segment.valid_len < file_len;
        if torn {
            disk.truncate(&file_name(id), segment.valid_len as u64)?;
        }
        for other in ids.iter().filter(|other| **other != id) {
            disk.delete(&file_name(*other))?;
        }
        if torn || ids.len() > 1 {
            // The disk does not promise that a cut or deletion survives a crash if a later append
            // to the same file does, so no append may happen before these are durable.
            disk.sync()?;
        }
        let wal = Self::durable_segment(id, segment.valid_len as u64, segment.position);
        Ok((wal, segment.restored))
    }

    fn create<D: Disk>(disk: &mut D, ids: &[u64]) -> io::Result<(Wal, Restored)> {
        let hard = HardState::default();
        let first = record::encode_checkpoint(FIRST_SEGMENT, hard, None, &[])?;
        let position = Position::of(hard, None, &[]).map_err(refused)?;

        // No usable segment is fine only if none was ever finished: nothing at all, or a first
        // segment torn by a crash in this very function. As the checkpoint is synced below
        // before anything else happens, that one cannot be longer than the checkpoint.
        let name = file_name(FIRST_SEGMENT);
        match ids {
            [] => {}
            [FIRST_SEGMENT] if disk.read(&name)?.len() <= first.len() => {
                disk.truncate(&name, 0)?;
                disk.sync()?;
            }
            [.., newest] => {
                return Err(recovery::corrupt(
                    *newest,
                    0,
                    "no segment has a usable checkpoint",
                ))
            }
        }
        disk.append(&name, &first)?;
        disk.sync()?;
        let wal = Self::durable_segment(FIRST_SEGMENT, first.len() as u64, position);
        Ok((wal, Restored::default()))
    }

    fn durable_segment(segment: u64, len: u64, position: Position) -> Wal {
        Wal {
            segment,
            file: file_name(segment),
            len,
            barrier_due: true,
            obsolete: Vec::new(),
            position,
            broken: false,
        }
    }

    /// Records a new hard state and entries, atomically. If `entries` starts at or before the
    /// end of the log, everything from there on is replaced. Durable after the next sync.
    ///
    /// Fails with `InvalidInput`, writing nothing, if this would leave a gap, touch the
    /// snapshot, or lower the term.
    ///
    /// After any other error the log accepts no more writes and must be reopened: half a record
    /// may be in the file, and recovery would ignore whatever followed it. The caller must
    /// likewise treat a failed `disk.sync()` as a crash.
    pub fn append<D: Disk>(
        &mut self,
        disk: &mut D,
        hard: Option<HardState>,
        entries: &[Entry],
    ) -> io::Result<()> {
        self.check_usable()?;
        if hard.is_none() && entries.is_empty() {
            return Ok(());
        }
        let position = self.position.after_batch(hard, entries).map_err(refused)?;
        let mut bytes = Vec::new();
        if self.barrier_due {
            bytes = record::encode_barrier(self.len)?;
        }
        bytes.extend(record::encode_batch(hard, entries)?);

        self.write(disk, &bytes)?;
        self.len += bytes.len() as u64;
        self.barrier_due = false;
        self.position = position;
        Ok(())
    }

    /// Replaces the whole log with `snap`, `hard` and `tail`, the entries right after the
    /// snapshot, in a new segment. Durable after the next sync; until then a crash may still
    /// bring back the old log. Errors are as for [`Wal::append`].
    pub fn install_snapshot<D: Disk>(
        &mut self,
        disk: &mut D,
        snap: &Snapshot,
        hard: HardState,
        tail: &[Entry],
    ) -> io::Result<()> {
        self.check_usable()?;
        let position = Position::of(hard, Some(snap), tail)
            .and_then(|next| self.position.superseded_by(next))
            .map_err(refused)?;
        let next = self
            .segment
            .checked_add(1)
            .ok_or(refused("out of segment ids"))?;
        let bytes = record::encode_checkpoint(next, hard, Some(snap), tail)?;

        self.obsolete.push(self.segment);
        self.segment = next;
        self.file = file_name(next);
        self.write(disk, &bytes)?;
        self.len = bytes.len() as u64;
        self.barrier_due = false;
        self.position = position;
        Ok(())
    }

    /// To be called after `disk.sync()` succeeded, with no write to the log in between.
    pub fn on_synced<D: Disk>(&mut self, disk: &mut D) -> io::Result<()> {
        self.check_usable()?;
        self.barrier_due = true;
        while let Some(old) = self.obsolete.last() {
            disk.delete(&file_name(*old))?;
            self.obsolete.pop();
        }
        Ok(())
    }

    /// Appends to the current segment.
    fn write<D: Disk>(&mut self, disk: &mut D, bytes: &[u8]) -> io::Result<()> {
        self.broken = true;
        disk.append(&self.file, bytes)?;
        self.broken = false;
        Ok(())
    }

    fn check_usable(&self) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::other(
                "an earlier write to the log failed; it must be reopened",
            ));
        }
        Ok(())
    }
}

/// The newest segment with a usable checkpoint, with its id and file length.
fn newest_usable<D: Disk>(
    disk: &D,
    ids: &[u64],
    verify: bool,
) -> io::Result<Option<(u64, Segment, usize)>> {
    for id in ids.iter().rev() {
        let bytes = disk.read(&file_name(*id))?;
        if let Some(segment) = recovery::replay(*id, &bytes, verify)? {
            return Ok(Some((*id, segment, bytes.len())));
        }
    }
    Ok(None)
}

fn file_name(segment: u64) -> String {
    format!("wal-{segment:016x}")
}

/// Ids of the segments on disk, ascending. Other files are none of our business.
fn segments<D: Disk>(disk: &D) -> io::Result<Vec<u64>> {
    let mut ids: Vec<u64> = disk
        .list()?
        .iter()
        .filter_map(|name| {
            let id = u64::from_str_radix(name.strip_prefix("wal-")?, 16).ok()?;
            (file_name(id) == *name).then_some(id)
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

fn refused(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}
