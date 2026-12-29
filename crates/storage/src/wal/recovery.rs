//! Reading a segment back, and telling a torn write from corruption.
//!
//! A crash damages only data that was never synced, so nobody was promised anything about it:
//! dropping it is correct. Damage to synced data is different. Dropping an acknowledged entry or
//! vote silently can break consensus for the whole cluster, so where the two can be told apart
//! (see [`Record::Barrier`]) recovery fails instead and leaves the disk as it found it.
use super::position::Position;
use super::record::{was_durable, Frame, Record};
use sb_raft::Restored;
use std::io;

pub(super) struct Segment {
    pub restored: Restored,
    pub position: Position,
    /// Where the good records end; anything after is a torn write.
    pub valid_len: usize,
}

/// Replays a segment up to the first bad record. `None` if not even its checkpoint is usable,
/// meaning the crash hit while the segment was being created.
pub(super) fn replay(id: u64, bytes: &[u8], verify: bool) -> io::Result<Option<Segment>> {
    let mut segment = None;
    let mut at = 0;
    while let Some(frame) = Frame::at(bytes, at) {
        // Correct behaviour is to stop at the first checksum mismatch, always.
        if verify && !frame.intact {
            break;
        }
        let applied = match frame.decode() {
            Ok(record) => apply(&mut segment, id, record).map_err(str::to_owned),
            Err(e) => Err(e.to_string()),
        };
        match applied {
            Ok(()) => at = frame.end,
            // These are the bytes we meant to write, so no crash explains them.
            Err(why) if frame.intact => return Err(corrupt(id, at, &why)),
            Err(_) => break,
        }
    }
    if was_durable(bytes, at) {
        return Err(corrupt(id, at, "data that had been synced is damaged"));
    }
    Ok(segment.map(|s| Segment { valid_len: at, ..s }))
}

fn apply(segment: &mut Option<Segment>, id: u64, record: Record) -> Result<(), &'static str> {
    match (segment, record) {
        (
            empty @ None,
            Record::Checkpoint {
                segment,
                hard,
                snapshot,
                entries,
            },
        ) => {
            if segment != id {
                return Err("checkpoint belongs to another segment");
            }
            *empty = Some(Segment {
                position: Position::of(hard, snapshot.as_ref(), &entries)?,
                restored: Restored {
                    hard_state: hard,
                    snapshot,
                    entries,
                },
                valid_len: 0,
            });
        }
        (None, _) => return Err("segment does not start with a checkpoint"),
        (Some(_), Record::Checkpoint { .. }) => return Err("second checkpoint in one segment"),
        (Some(s), Record::Batch { hard, entries }) => {
            s.position = s.position.after_batch(hard, &entries)?;
            if let Some(hard) = hard {
                s.restored.hard_state = hard;
            }
            if let Some(first) = entries.first() {
                let log = &mut s.restored.entries;
                let keep = log.partition_point(|e| e.index < first.index);
                log.truncate(keep);
                log.extend(entries);
            }
        }
        (Some(_), Record::Barrier { .. }) => {}
    }
    Ok(())
}

pub(super) fn corrupt(segment: u64, offset: usize, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("log segment {segment:#x} is corrupt at byte {offset}: {why}"),
    )
}
