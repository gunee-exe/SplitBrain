//! Records and their framing: `[len u32][crc32 u32][payload]`, payload = `[kind u8][body]`.
//!
//! A record is the unit of atomicity: after a crash it is either there or not.
use crate::codec::{entries, put_entries, put_snapshot, snapshot, TYPICAL_SIZE};
use crate::crc32::crc32;
use sb_kv::wire::{CodecError, Reader, Result, Writer};
use sb_raft::{Entry, HardState, Snapshot};
use std::io;

const HEADER: usize = 8;
const VERSION: u8 = 1;

#[derive(Debug)]
pub(super) enum Record {
    /// The first record of every segment: everything the log contains at that point.
    Checkpoint {
        segment: u64,
        hard: HardState,
        snapshot: Option<Snapshot>,
        entries: Vec<Entry>,
    },
    /// One `append`. `entries` replace the log from their first index on.
    Batch {
        hard: Option<HardState>,
        entries: Vec<Entry>,
    },
    /// Written at offset `at` after a sync: the whole segment up to here is durable. Damage in
    /// front of a barrier is therefore not a torn write.
    Barrier { at: u64 },
}

mod kind {
    pub const CHECKPOINT: u8 = 1;
    pub const BATCH: u8 = 2;
    pub const BARRIER: u8 = 3;
}

const BARRIER_PAYLOAD: u32 = 9;

pub(super) fn encode_checkpoint(
    segment: u64,
    hard: HardState,
    snapshot: Option<&Snapshot>,
    entries: &[Entry],
) -> io::Result<Vec<u8>> {
    frame(|w| {
        w.u8(kind::CHECKPOINT);
        w.u8(VERSION);
        w.u64(segment);
        put_hard_state(w, hard);
        w.option(snapshot, put_snapshot);
        put_entries(w, entries);
    })
}

pub(super) fn encode_batch(hard: Option<HardState>, entries: &[Entry]) -> io::Result<Vec<u8>> {
    frame(|w| {
        w.u8(kind::BATCH);
        w.option(hard, put_hard_state);
        put_entries(w, entries);
    })
}

pub(super) fn encode_barrier(at: u64) -> io::Result<Vec<u8>> {
    frame(|w| {
        w.u8(kind::BARRIER);
        w.u64(at);
    })
}

fn frame(put: impl FnOnce(&mut Writer)) -> io::Result<Vec<u8>> {
    let mut w = Writer::with_capacity(TYPICAL_SIZE);
    w.raw(&[0; HEADER]);
    put(&mut w);
    let mut bytes = w.into_bytes();
    let (header, payload) = bytes.split_at_mut(HEADER);
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "log record exceeds 4 GiB"))?;
    header[..4].copy_from_slice(&len.to_le_bytes());
    header[4..].copy_from_slice(&crc32(payload).to_le_bytes());
    Ok(bytes)
}

fn put_hard_state(w: &mut Writer, hard: HardState) {
    w.u64(hard.term);
    w.option(hard.vote, Writer::u64);
}

fn hard_state(r: &mut Reader) -> Result<HardState> {
    Ok(HardState {
        term: r.u64()?,
        vote: r.option(Reader::u64)?,
    })
}

pub(super) struct Frame<'a> {
    payload: &'a [u8],
    /// Whether the checksum matches.
    pub intact: bool,
    /// Offset just after this record.
    pub end: usize,
}

impl<'a> Frame<'a> {
    /// The frame starting at `at`, or `None` if no complete one does.
    pub fn at(bytes: &'a [u8], at: usize) -> Option<Self> {
        let mut r = Reader::new(bytes.get(at..)?);
        let len = r.u32().ok()? as usize;
        let crc = r.u32().ok()?;
        // No record is empty. This matters because the CRC of nothing is 0: a tail of zeros,
        // which file systems do leave behind, would otherwise read as a run of valid records.
        if len == 0 {
            return None;
        }
        let payload = r.raw(len).ok()?;
        Some(Frame {
            payload,
            intact: crc32(payload) == crc,
            end: at + HEADER + len,
        })
    }

    pub fn decode(&self) -> Result<Record> {
        Reader::decode_all(self.payload, |r| match r.u8()? {
            kind::CHECKPOINT => {
                match r.u8()? {
                    VERSION => {}
                    other => return Err(CodecError::UnsupportedVersion(other)),
                }
                Ok(Record::Checkpoint {
                    segment: r.u64()?,
                    hard: hard_state(r)?,
                    snapshot: r.option(snapshot)?,
                    entries: entries(r)?,
                })
            }
            kind::BATCH => Ok(Record::Batch {
                hard: r.option(hard_state)?,
                entries: entries(r)?,
            }),
            kind::BARRIER => Ok(Record::Barrier { at: r.u64()? }),
            tag => Err(CodecError::InvalidTag {
                what: "log record",
                tag,
            }),
        })
    }
}

/// Whether an intact barrier after `offset` vouches for the byte at `offset`.
///
/// Damage may have destroyed the length that leads to the next record, so this looks at every
/// position. A barrier states its own offset, which keeps one that a client smuggled into a
/// command from being taken for real merely because the record around it was torn.
pub(super) fn was_durable(bytes: &[u8], offset: usize) -> bool {
    let len = BARRIER_PAYLOAD.to_le_bytes();
    (offset..bytes.len())
        .filter(|at| bytes[*at..].starts_with(&len))
        .filter_map(|at| Some((at, Frame::at(bytes, at).filter(|f| f.intact)?)))
        .any(|(found_at, frame)| match frame.decode() {
            Ok(Record::Barrier { at }) => at == found_at as u64,
            _ => false,
        })
}
