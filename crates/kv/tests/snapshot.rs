//! Snapshots must be indistinguishable from replaying the log, and restoring untrusted bytes
//! must never panic or leave a half-restored store.
mod common;

use common::Rng;
use sb_kv::wire::Reader;
use sb_kv::{CodecError, Command, KvStore, Op, Reply};

fn append(client: u64, seq: u64, value: &str) -> Command {
    Command {
        client,
        seq,
        op: Op::Append {
            key: "a".into(),
            value: value.into(),
        },
    }
}

fn restored(bytes: &[u8]) -> KvStore {
    let mut kv = KvStore::default();
    kv.restore(bytes).expect("own snapshot restores");
    kv
}

#[test]
fn restoring_mid_log_equals_replaying_the_whole_log() {
    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let log: Vec<Command> = (0..60).map(|_| rng.command()).collect();
        let cut = rng.below(60) as usize;

        let mut replayed = KvStore::default();
        for c in &log[..cut] {
            replayed.apply(c);
        }
        let mut resumed = restored(&replayed.snapshot());
        assert_eq!(resumed.digest(), replayed.digest(), "seed {seed}");
        for c in &log[cut..] {
            assert_eq!(resumed.apply(c), replayed.apply(c), "seed {seed}");
        }
        assert_eq!(resumed.snapshot(), replayed.snapshot(), "seed {seed}");
        assert_eq!(resumed.digest(), replayed.digest(), "seed {seed}");
    }
}

#[test]
fn restore_replaces_previous_contents() {
    let mut source = KvStore::default();
    source.apply(&append(1, 1, "x"));
    let mut kv = KvStore::default();
    kv.apply(&append(9, 9, "gone"));
    kv.restore(&source.snapshot()).unwrap();
    assert_eq!(kv.snapshot(), source.snapshot());
    // Client 9's session is gone along with its data.
    kv.apply(&append(9, 1, "y"));
    assert_eq!(kv.get("a"), Some("xy"));
}

#[test]
fn encoding_does_not_depend_on_insertion_order() {
    let put = |client, key: &str| Command {
        client,
        seq: 1,
        op: Op::Put {
            key: key.into(),
            value: "v".into(),
        },
    };
    let (mut a, mut b) = (KvStore::default(), KvStore::default());
    a.apply(&put(1, "x"));
    a.apply(&put(2, "y"));
    b.apply(&put(2, "y"));
    b.apply(&put(1, "x"));
    assert_eq!(a.snapshot(), b.snapshot());
    assert_eq!(a.digest(), b.digest());
}

#[test]
fn format_and_digest_are_pinned() {
    let mut kv = KvStore::default();
    kv.apply(&append(7, 3, "hi"));
    #[rustfmt::skip]
    let expected = [
        b'S', b'B', b'K', b'V', 1,          // magic, version
        1, 0, 0, 0,                         // one pair
        1, 0, 0, 0, b'a',
        2, 0, 0, 0, b'h', b'i',
        1, 0, 0, 0,                         // one session
        7, 0, 0, 0, 0, 0, 0, 0,             // client
        3, 0, 0, 0, 0, 0, 0, 0,             // seq
        1,                                  // Reply::Done
    ];
    assert_eq!(kv.snapshot(), expected);
    // FNV-1a over the bytes above, recomputed here independently of the crate.
    let fnv = expected.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    assert_eq!(kv.digest(), fnv);
}

#[test]
fn digest_sees_sessions_as_well_as_data() {
    let mut a = KvStore::default();
    a.apply(&append(1, 1, "x"));
    let mut b = KvStore::default();
    b.apply(&append(1, 2, "x"));
    assert_eq!(a.get("a"), b.get("a"));
    assert_ne!(a.digest(), b.digest());
}

#[test]
fn dropping_sessions_from_snapshots_reopens_the_door_to_duplicates() {
    let mut leader = KvStore::new(true, false);
    leader.apply(&append(1, 1, "x"));
    let mut follower = KvStore::new(true, false);
    follower.restore(&leader.snapshot()).unwrap();
    assert_eq!(follower.get("a"), Some("x"));
    assert_eq!(leader.apply(&append(1, 1, "x")), Reply::Done);
    follower.apply(&append(1, 1, "x"));
    assert_eq!(leader.get("a"), Some("x"));
    assert_eq!(follower.get("a"), Some("xx"));
}

/// The bug loses all sessions, not just some: the snapshot looks as if it never had any.
#[test]
fn a_snapshot_without_sessions_has_nothing_but_the_data() {
    let snapshot = |sessions, clients: std::ops::Range<u64>| {
        let mut kv = KvStore::new(true, sessions);
        for client in clients {
            kv.apply(&append(client, 1, "x"));
        }
        kv.snapshot()
    };
    let (three, full) = (snapshot(false, 0..3), snapshot(true, 0..3));
    assert!(full.starts_with(&three[..three.len() - 4]));
    assert_eq!(three[three.len() - 4..], [0; 4]);
}

/// Callers reserve memory for that many.
#[test]
fn a_count_is_bounded_by_what_the_input_can_hold() {
    let input = [2, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    assert_eq!(Reader::new(&input).count(6), Ok(2));
    assert_eq!(Reader::new(&input).count(7), Err(CodecError::UnexpectedEnd));
}

#[test]
fn a_damaged_snapshot_is_rejected_or_canonical_and_never_half_applied() {
    let mut rng = Rng::new(1);
    let mut source = KvStore::default();
    for _ in 0..40 {
        source.apply(&rng.command());
    }
    let good = source.snapshot();

    let mut kv = KvStore::default();
    kv.apply(&append(5, 5, "keep"));
    let before = kv.snapshot();

    for len in 0..good.len() {
        assert!(kv.restore(&good[..len]).is_err(), "prefix of {len} bytes");
        assert_eq!(kv.snapshot(), before);
    }
    for at in 0..good.len() {
        for bit in 0..8 {
            let mut bad = good.clone();
            bad[at] ^= 1 << bit;
            let mut kv = kv.clone();
            match kv.restore(&bad) {
                // Every accepted byte string is the one encoding of the state it produced.
                Ok(()) => assert_eq!(kv.snapshot(), bad),
                Err(_) => assert_eq!(kv.snapshot(), before),
            }
        }
    }
    let mut long = good;
    long.push(0);
    assert!(kv.restore(&long).is_err());
}
