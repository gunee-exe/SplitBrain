//! Snapshot format, version 1:
//!
//! ```text
//! "SBKV" version:u8  n:u32 (key value){n}  m:u32 (client:u64 seq:u64 reply){m}
//! ```
//!
//! Keys and clients are strictly ascending, so a state has exactly one encoding. There is no
//! checksum here: the log and the transport each protect the bytes they carry.
use crate::store::{Session, State};
use crate::types::{Key, Value};
use crate::wire::{CodecError, Reader, Result, Writer};
use std::collections::BTreeMap;

const MAGIC: &[u8; 4] = b"SBKV";
const VERSION: u8 = 1;

/// Two empty strings.
const MIN_PAIR: usize = 8;
/// Client, seq and the shortest reply.
const MIN_SESSION: usize = 17;

pub(crate) fn encode(data: &BTreeMap<Key, Value>, sessions: &BTreeMap<u64, Session>) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw(MAGIC);
    w.u8(VERSION);
    w.count(data.len());
    for (key, value) in data {
        w.str(key);
        w.str(value);
    }
    w.count(sessions.len());
    for (client, session) in sessions {
        w.u64(*client);
        w.u64(session.seq);
        w.reply(&session.reply);
    }
    w.into_bytes()
}

pub(crate) fn decode(bytes: &[u8]) -> Result<State> {
    Reader::decode_all(bytes, |r| {
        if r.raw(MAGIC.len())? != MAGIC {
            return Err(CodecError::BadMagic);
        }
        match r.u8()? {
            VERSION => {}
            other => return Err(CodecError::UnsupportedVersion(other)),
        }
        let mut state = State::default();
        for _ in 0..r.count(MIN_PAIR)? {
            let (key, value) = (r.string()?, r.string()?);
            insert_ascending(&mut state.data, key, value, "keys")?;
        }
        for _ in 0..r.count(MIN_SESSION)? {
            let client = r.u64()?;
            let session = Session {
                seq: r.u64()?,
                reply: r.reply()?,
            };
            insert_ascending(&mut state.sessions, client, session, "sessions")?;
        }
        Ok(state)
    })
}

fn insert_ascending<K: Ord, V>(
    map: &mut BTreeMap<K, V>,
    key: K,
    value: V,
    what: &'static str,
) -> Result<()> {
    if map.last_key_value().is_some_and(|(last, _)| *last >= key) {
        return Err(CodecError::Unordered(what));
    }
    map.insert(key, value);
    Ok(())
}
