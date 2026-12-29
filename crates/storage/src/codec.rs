//! Binary encoding of everything that crosses a socket or reaches a disk.
//!
//! Little-endian integers, `u32` length prefixes, one tag byte per enum. The encoding is
//! canonical (see [`sb_kv::wire`]): decoders accept exactly what encoders produce, consume the
//! whole input, and never panic or allocate more than a small multiple of the input size.
//!
//! Encoders panic if a single string, blob or list is longer than `u32::MAX`.
use sb_kv::wire::{Reader, Result, Writer};
use sb_kv::{Command, Op, Reply};
use sb_raft::{Entry, Membership, Message, Payload, Snapshot, SnapshotMeta};
use std::collections::BTreeSet;

pub use sb_kv::CodecError;

pub fn encode_message(msg: &Message) -> Vec<u8> {
    encode(|w| put_message(w, msg))
}

pub fn decode_message(bytes: &[u8]) -> Result<Message> {
    Reader::decode_all(bytes, message)
}

pub fn encode_entry(entry: &Entry) -> Vec<u8> {
    encode(|w| put_entry(w, entry))
}

pub fn decode_entry(bytes: &[u8]) -> Result<Entry> {
    Reader::decode_all(bytes, entry)
}

pub fn encode_snapshot(snapshot: &Snapshot) -> Vec<u8> {
    encode(|w| put_snapshot(w, snapshot))
}

pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot> {
    Reader::decode_all(bytes, snapshot)
}

pub fn encode_command(cmd: &Command) -> Vec<u8> {
    encode(|w| put_command(w, cmd))
}

pub fn decode_command(bytes: &[u8]) -> Result<Command> {
    Reader::decode_all(bytes, command)
}

pub fn encode_reply(reply: &Reply) -> Vec<u8> {
    encode(|w| w.reply(reply))
}

pub fn decode_reply(bytes: &[u8]) -> Result<Reply> {
    Reader::decode_all(bytes, Reader::reply)
}

/// Enough for a command with a short key and value, or any message without entries.
pub(crate) const TYPICAL_SIZE: usize = 128;

fn encode(put: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::with_capacity(TYPICAL_SIZE);
    put(&mut w);
    w.into_bytes()
}

fn put_membership(w: &mut Writer, m: &Membership) {
    w.count(m.voters.len());
    for id in &m.voters {
        w.u64(*id);
    }
}

fn membership(r: &mut Reader) -> Result<Membership> {
    let mut voters = BTreeSet::new();
    for _ in 0..r.count(8)? {
        let id = r.u64()?;
        if voters.last().is_some_and(|last| *last >= id) {
            return Err(CodecError::Unordered("voters"));
        }
        voters.insert(id);
    }
    Ok(Membership { voters })
}

fn put_entry(w: &mut Writer, entry: &Entry) {
    w.u64(entry.term);
    w.u64(entry.index);
    match &entry.payload {
        Payload::Noop => w.u8(0),
        Payload::Command(data) => {
            w.u8(1);
            w.bytes(data);
        }
        Payload::Config(m) => {
            w.u8(2);
            put_membership(w, m);
        }
    }
}

fn entry(r: &mut Reader) -> Result<Entry> {
    Ok(Entry {
        term: r.u64()?,
        index: r.u64()?,
        payload: match r.u8()? {
            0 => Payload::Noop,
            1 => Payload::Command(r.bytes()?.to_vec()),
            2 => Payload::Config(membership(r)?),
            tag => {
                return Err(CodecError::InvalidTag {
                    what: "payload",
                    tag,
                })
            }
        },
    })
}

pub(crate) fn put_entries(w: &mut Writer, entries: &[Entry]) {
    w.count(entries.len());
    for entry in entries {
        put_entry(w, entry);
    }
}

pub(crate) fn entries(r: &mut Reader) -> Result<Vec<Entry>> {
    /// Term, index and payload tag.
    const MIN_ENTRY: usize = 17;
    let n = r.count(MIN_ENTRY)?;
    (0..n).map(|_| entry(r)).collect()
}

pub(crate) fn put_snapshot(w: &mut Writer, snapshot: &Snapshot) {
    w.u64(snapshot.meta.last_index);
    w.u64(snapshot.meta.last_term);
    put_membership(w, &snapshot.meta.membership);
    w.bytes(&snapshot.data);
}

pub(crate) fn snapshot(r: &mut Reader) -> Result<Snapshot> {
    Ok(Snapshot {
        meta: SnapshotMeta {
            last_index: r.u64()?,
            last_term: r.u64()?,
            membership: membership(r)?,
        },
        data: r.bytes()?.to_vec(),
    })
}

fn put_message(w: &mut Writer, msg: &Message) {
    match msg {
        Message::Vote {
            term,
            last_index,
            last_term,
            pre,
        } => {
            w.u8(0);
            w.u64(*term);
            w.u64(*last_index);
            w.u64(*last_term);
            w.bool(*pre);
        }
        Message::VoteReply { term, granted, pre } => {
            w.u8(1);
            w.u64(*term);
            w.bool(*granted);
            w.bool(*pre);
        }
        Message::Append {
            term,
            prev_index,
            prev_term,
            entries,
            commit,
            seq,
        } => {
            w.u8(2);
            w.u64(*term);
            w.u64(*prev_index);
            w.u64(*prev_term);
            put_entries(w, entries);
            w.u64(*commit);
            w.u64(*seq);
        }
        Message::AppendReply {
            term,
            success,
            match_index,
            seq,
        } => {
            w.u8(3);
            w.u64(*term);
            w.bool(*success);
            w.u64(*match_index);
            w.u64(*seq);
        }
        Message::InstallSnapshot {
            term,
            snapshot,
            seq,
        } => {
            w.u8(4);
            w.u64(*term);
            put_snapshot(w, snapshot);
            w.u64(*seq);
        }
    }
}

fn message(r: &mut Reader) -> Result<Message> {
    // Struct fields are evaluated in the order written, which is the order on the wire.
    Ok(match r.u8()? {
        0 => Message::Vote {
            term: r.u64()?,
            last_index: r.u64()?,
            last_term: r.u64()?,
            pre: r.bool()?,
        },
        1 => Message::VoteReply {
            term: r.u64()?,
            granted: r.bool()?,
            pre: r.bool()?,
        },
        2 => Message::Append {
            term: r.u64()?,
            prev_index: r.u64()?,
            prev_term: r.u64()?,
            entries: entries(r)?,
            commit: r.u64()?,
            seq: r.u64()?,
        },
        3 => Message::AppendReply {
            term: r.u64()?,
            success: r.bool()?,
            match_index: r.u64()?,
            seq: r.u64()?,
        },
        4 => Message::InstallSnapshot {
            term: r.u64()?,
            snapshot: snapshot(r)?,
            seq: r.u64()?,
        },
        tag => {
            return Err(CodecError::InvalidTag {
                what: "message",
                tag,
            })
        }
    })
}

fn put_command(w: &mut Writer, cmd: &Command) {
    w.u64(cmd.client);
    w.u64(cmd.seq);
    match &cmd.op {
        Op::Get { key } => {
            w.u8(0);
            w.str(key);
        }
        Op::Put { key, value } => {
            w.u8(1);
            w.str(key);
            w.str(value);
        }
        Op::Append { key, value } => {
            w.u8(2);
            w.str(key);
            w.str(value);
        }
        Op::Cas { key, expect, value } => {
            w.u8(3);
            w.str(key);
            w.option(expect.as_deref(), Writer::str);
            w.str(value);
        }
        Op::Delete { key } => {
            w.u8(4);
            w.str(key);
        }
    }
}

fn command(r: &mut Reader) -> Result<Command> {
    Ok(Command {
        client: r.u64()?,
        seq: r.u64()?,
        op: match r.u8()? {
            0 => Op::Get { key: r.string()? },
            1 => Op::Put {
                key: r.string()?,
                value: r.string()?,
            },
            2 => Op::Append {
                key: r.string()?,
                value: r.string()?,
            },
            3 => Op::Cas {
                key: r.string()?,
                expect: r.option(Reader::string)?,
                value: r.string()?,
            },
            4 => Op::Delete { key: r.string()? },
            tag => return Err(CodecError::InvalidTag { what: "op", tag }),
        },
    })
}
