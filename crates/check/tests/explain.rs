//! Explanations name the clients, operations and values, and pick the right story.

mod common;

use common::*;
use sb_check::{check_kv, Verdict};
use sb_kv::Reply;

#[track_caller]
fn explains(ops: impl IntoIterator<Item = KvOperation>, expected: &str) {
    match check_kv(&history(ops), 100_000) {
        Verdict::Violation { explanation, .. } => assert_eq!(explanation, expected),
        other => panic!("expected a violation, got {other:?}"),
    }
}

#[test]
fn stale_read() {
    explains(
        [
            ok(1, 1_000, 1_500, put("k0", "a"), Reply::Done),
            ok(1, 2_000, 3_200, put("k0", "b"), Reply::Done),
            ok(2, 5_400, 6_100, get("k0"), value("a")),
        ],
        r#"client 2 read k0 = "a" at 5.4-6.1 ms, but client 1's put of "b" had already completed at 3.2 ms"#,
    );
    explains(
        [
            ok(1, 0, 3_200, append("k0", "b"), Reply::Done),
            ok(2, 5_400, 6_125, get("k0"), ABSENT),
        ],
        r#"client 2 found k0 absent at 5.4-6.125 ms, but client 1's append of "b" had already completed at 3.2 ms"#,
    );
    explains(
        [
            ok(1, 0, 1_000, put("k0", "a"), Reply::Done),
            ok(1, 2_000, 3_000, delete("k0"), Reply::Done),
            ok(
                2,
                4_000,
                5_000,
                cas("k0", Some("a"), "b"),
                Reply::Swapped(true),
            ),
        ],
        r#"client 2's cas of k0 from "a" to "b" succeeded at 4-5 ms, but client 1's delete had already completed at 3 ms"#,
    );
}

/// Two writes are missing from the value, but one of them alone settles the matter.
#[test]
fn stale_read_despite_several_newer_writes() {
    explains(
        [
            ok(1, 0, 2_000, put("k0", "a"), Reply::Done),
            ok(2, 1_000, 4_000, delete("k0"), Reply::Done),
            ok(3, 5_000, 6_000, append("k0", "b"), Reply::Done),
            ok(1, 7_000, 8_000, get("k0"), value("a")),
        ],
        r#"client 1 read k0 = "a" at 7-8 ms, but client 3's append of "b" had already completed at 6 ms"#,
    );
}

#[test]
fn lost_write() {
    explains(
        [
            ok(1, 0, 1_000, append("k0", "a;"), Reply::Done),
            ok(2, 2_000, 3_000, append("k0", "b;"), Reply::Done),
            ok(3, 4_000, 5_000, append("k0", "c;"), Reply::Done),
            ok(1, 6_000, 7_000, get("k0"), value("a;c;")),
        ],
        r#"client 1 read k0 = "a;c;" at 6-7 ms, but that value has client 3's append of "c;" and not client 2's append of "b;", which had completed at 3 ms before the former began: the write was lost"#,
    );
}

#[test]
fn duplicated_append() {
    explains(
        [
            ok(1, 0, 1_000, append("k0", "a;"), Reply::Done),
            ok(2, 2_000, 3_000, append("k0", "b;"), Reply::Done),
            ok(3, 6_000, 7_000, get("k0"), value("a;b;a;")),
        ],
        r#"client 3 read k0 = "a;b;a;" at 6-7 ms, but that value contains client 1's append of "a;" (0-1 ms) more than once"#,
    );
}

#[test]
fn value_from_nowhere() {
    explains(
        [
            ok(1, 0, 1_000, put("k0", "a"), Reply::Done),
            ok(2, 2_000, 3_000, get("k0"), value("ghost")),
        ],
        r#"client 2 read k0 = "ghost" at 2-3 ms, but no combination of the writes issued to k0 produces that value"#,
    );
}

#[test]
fn value_from_the_future() {
    explains(
        [
            ok(2, 2_000, 3_000, get("k0"), value("a")),
            ok(1, 4_000, 5_000, put("k0", "a"), Reply::Done),
        ],
        r#"client 2 read k0 = "a" at 2-3 ms, before client 1's put of "a" was even issued at 4 ms"#,
    );
}

#[test]
fn reordered_appends() {
    explains(
        [
            ok(1, 0, 1_000, append("k0", "a;"), Reply::Done),
            ok(2, 2_000, 3_000, append("k0", "b;"), Reply::Done),
            ok(3, 6_000, 7_000, get("k0"), value("b;a;")),
        ],
        r#"client 3 read k0 = "b;a;" at 6-7 ms, but that value puts client 2's append of "b;" before client 1's append of "a;", although the latter had completed at 1 ms before the former began at 2 ms"#,
    );
}

#[test]
fn reads_that_contradict_each_other() {
    explains(
        [
            ok(1, 0, 1_000, put("k0", "a"), Reply::Done),
            ok(1, 2_000, 9_000, put("k0", "b"), Reply::Done),
            ok(2, 3_000, 4_000, get("k0"), value("b")),
            ok(3, 5_000, 6_000, get("k0"), value("a")),
        ],
        r#"client 3 read k0 = "a" at 5-6 ms, but client 2 had already read k0 = "b" at 3-4 ms, and no order of the writes allows both"#,
    );
    explains(
        [
            ok(1, 0, 1_000, append("k0", "a"), Reply::Done),
            ok(2, 0, 1_000, append("k0", "b"), Reply::Done),
            ok(3, 2_000, 4_000, get("k0"), value("ab")),
            ok(4, 3_000, 5_000, get("k0"), value("ba")),
        ],
        r#"client 4 read k0 = "ba" at 3-5 ms, but client 3 read k0 = "ab" at 2-4 ms, and no order of the writes allows both"#,
    );
}

#[test]
fn failed_swap_that_should_have_succeeded() {
    explains(
        [
            ok(1, 0, 3_200, put("k0", "a"), Reply::Done),
            ok(
                2,
                5_400,
                6_100,
                cas("k0", Some("a"), "b"),
                Reply::Swapped(false),
            ),
        ],
        r#"client 2's cas of k0 from "a" to "b" failed at 5.4-6.1 ms, but k0 had held "a" since client 1's put of "a" completed at 3.2 ms"#,
    );
    explains(
        [ok(
            2,
            5_400,
            6_100,
            cas("k0", None, "b"),
            Reply::Swapped(false),
        )],
        r#"client 2's cas of k0 from absent to "b" failed at 5.4-6.1 ms, but nothing had been written to k0 by then"#,
    );
}

#[test]
fn anything_else_gets_an_honest_generic_text() {
    explains(
        [ok(1, 0, 1_000, put("k0", "a"), Reply::Swapped(true))],
        r#"client 1's put of "a" on k0 at 0-1 ms got a reply that such an operation cannot have"#,
    );
    // Both swaps claim to have replaced the same value, at the same time.
    explains(
        [
            ok(1, 0, 1_000, cas("k0", None, "a"), Reply::Swapped(true)),
            ok(2, 0, 1_000, cas("k0", None, "b"), Reply::Swapped(true)),
        ],
        r#"client 2's cas of k0 from absent to "b" succeeded at 0-1 ms, but no order of the 2 operations listed that respects real time allows it"#,
    );
}

/// A swap that failed wrote nothing, so it cannot be what overtook the value.
#[test]
fn a_failed_swap_is_never_blamed_as_a_write() {
    explains(
        [
            lost(1, 0, put("k0", "a")),
            ok(2, 0, 1_000, cas("k0", None, "b"), Reply::Swapped(false)),
            ok(1, 5_000, 6_000, get("k0"), ABSENT),
        ],
        "client 1 found k0 absent at 5-6 ms, but no order of the 3 operations listed that respects real time allows it",
    );
    explains(
        [
            lost(1, 0, put("k0", "a")),
            ok(2, 1_000, 2_000, cas("k0", None, "b"), Reply::Swapped(false)),
            ok(2, 3_000, 4_000, cas("k0", None, "b"), Reply::Swapped(true)),
        ],
        r#"client 2's cas of k0 from absent to "b" succeeded at 3-4 ms, but no order of the 3 operations listed that respects real time allows it"#,
    );
}

/// The last two reads get along with the writes. It takes the two before them to use up the
/// writes that would explain it.
#[test]
fn two_reads_are_blamed_only_if_they_suffice() {
    explains(
        [
            ok(1, 0, 9_000, put("k0", "a"), Reply::Done),
            ok(2, 1_000, 2_000, get("k0"), value("a")),
            ok(2, 3_000, 4_000, get("k0"), ABSENT),
            lost(3, 0, cas("k0", None, "a")),
            ok(3, 0, 9_000, delete("k0"), Reply::Done),
            ok(2, 5_000, 6_000, get("k0"), value("a")),
            ok(2, 7_000, 8_000, get("k0"), ABSENT),
        ],
        "client 2 found k0 absent at 7-8 ms, but no order of the 7 operations listed that respects real time allows it",
    );
}

#[test]
fn long_values_are_abbreviated() {
    let long = "é".repeat(500);
    let h = history([ok(1, 0, 1_000, get("k0"), value(&long))]);
    let Verdict::Violation { explanation, .. } = check_kv(&h, 100) else {
        panic!()
    };
    assert!(explanation.chars().count() < 200, "{explanation}");
    assert!(explanation.contains('…'));
}
