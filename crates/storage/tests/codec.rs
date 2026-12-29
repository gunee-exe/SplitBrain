//! Round trips, canonical form and hostile input for every public codec.
#[path = "common/gen.rs"]
mod gen;

use gen::Rng;
use sb_kv::CodecError;
use sb_raft::{Entry, Message, Payload};
use sb_storage::codec::*;
use std::fmt::Debug;

/// Checks one codec against random values, then against every truncation and every single-bit
/// flip of their encodings, then against noise.
fn exercise<T: PartialEq + Debug>(
    generate: impl Fn(&mut Rng) -> T,
    encode: impl Fn(&T) -> Vec<u8>,
    decode: impl Fn(&[u8]) -> Result<T, CodecError>,
) {
    // One encoding per value: whatever is accepted must re-encode to the same bytes.
    let check_canonical = |bytes: &[u8]| {
        if let Ok(value) = decode(bytes) {
            assert_eq!(
                encode(&value),
                bytes,
                "accepted a second encoding: {value:?}"
            );
        }
    };
    let mut rng = Rng::new(7);
    for _ in 0..300 {
        let value = generate(&mut rng);
        let bytes = encode(&value);
        assert_eq!(decode(&bytes).as_ref(), Ok(&value));

        for len in 0..bytes.len() {
            assert!(decode(&bytes[..len]).is_err(), "{len} bytes of {value:?}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(decode(&longer).is_err());

        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut bad = bytes.clone();
                bad[at] ^= 1 << bit;
                check_canonical(&bad);
            }
        }
        // Lengths near u32::MAX everywhere, including where a real length prefix sits.
        for at in 0..bytes.len().saturating_sub(3) {
            let mut bad = bytes.clone();
            bad[at..at + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
            check_canonical(&bad);
        }
    }
    for _ in 0..20_000 {
        check_canonical(&rng.bytes());
    }
}

#[test]
fn message() {
    exercise(Rng::message, encode_message, decode_message);
}

#[test]
fn entry() {
    exercise(Rng::entry, encode_entry, decode_entry);
}

#[test]
fn snapshot() {
    exercise(Rng::snapshot, encode_snapshot, decode_snapshot);
}

#[test]
fn command() {
    exercise(Rng::command, encode_command, decode_command);
}

#[test]
fn reply() {
    exercise(Rng::reply, encode_reply, decode_reply);
}

#[test]
fn a_forged_length_is_rejected_before_anything_is_allocated() {
    let mut bytes = encode_message(&Message::Append {
        term: 1,
        prev_index: 0,
        prev_term: 0,
        entries: vec![],
        commit: 0,
        seq: 0,
    });
    // Tag, then three u64 fields, then the entry count.
    bytes[25..29].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(decode_message(&bytes), Err(CodecError::UnexpectedEnd));
}

/// The format is on disks and on the wire; changing it by accident must fail a test.
#[test]
fn format_is_pinned() {
    let entry = Entry {
        term: 2,
        index: 0x0102_0304_0506_0708,
        payload: Payload::Command(b"hi".to_vec()),
    };
    #[rustfmt::skip]
    let expected = [
        2, 0, 0, 0, 0, 0, 0, 0,     // term
        8, 7, 6, 5, 4, 3, 2, 1,     // index, little endian
        1,                          // Payload::Command
        2, 0, 0, 0, b'h', b'i',
    ];
    assert_eq!(encode_entry(&entry), expected);
}
