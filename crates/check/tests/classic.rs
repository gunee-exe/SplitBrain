//! Hand-written histories whose verdict is known from the definition.

mod common;

use common::*;
use sb_check::{check_kv, Operation, Verdict};
use sb_kv::Reply;

const BUDGET: u64 = 100_000;

#[track_caller]
fn accept(ops: impl IntoIterator<Item = KvOperation>) -> Vec<u64> {
    let h = history(ops);
    match check_kv(&h, BUDGET) {
        Verdict::Linearizable { order } => {
            assert_valid_order(&h, &order);
            order
        }
        other => panic!("expected linearizable, got {other:?}"),
    }
}

/// Returns the culprits.
#[track_caller]
fn reject(ops: impl IntoIterator<Item = KvOperation>) -> Vec<u64> {
    let h = history(ops);
    match check_kv(&h, BUDGET) {
        Verdict::Violation { culprits, .. } => culprits,
        other => panic!("expected a violation, got {other:?}"),
    }
}

#[test]
fn empty_history() {
    assert_eq!(accept([]), Vec::<u64>::new());
}

#[test]
fn sequential_history_keeps_its_order() {
    let order = accept([
        ok(1, 0, 1, get("k"), ABSENT),
        ok(1, 2, 3, put("k", "a"), Reply::Done),
        ok(1, 4, 5, append("k", "b"), Reply::Done),
        ok(1, 6, 7, get("k"), value("ab")),
        ok(1, 8, 9, cas("k", Some("ab"), "c"), Reply::Swapped(true)),
        ok(1, 10, 11, cas("k", Some("ab"), "d"), Reply::Swapped(false)),
        ok(1, 12, 13, delete("k"), Reply::Done),
        ok(1, 14, 15, cas("k", None, "e"), Reply::Swapped(true)),
        ok(1, 16, 17, get("k"), value("e")),
    ]);
    assert_eq!(order, (1..=9).collect::<Vec<_>>());
}

#[test]
fn read_concurrent_with_a_write_may_see_either_value() {
    for seen in [ABSENT, value("a")] {
        accept([
            ok(1, 0, 10, put("k", "a"), Reply::Done),
            ok(2, 5, 6, get("k"), seen),
        ]);
    }
}

#[test]
fn stale_read_after_a_completed_write() {
    let culprits = reject([
        ok(1, 0, 10, put("k", "a"), Reply::Done),
        ok(1, 20, 30, put("k", "b"), Reply::Done),
        ok(2, 40, 50, get("k"), value("a")),
    ]);
    assert_eq!(culprits, [1, 2, 3]);
}

#[test]
fn reads_may_not_go_back_in_time() {
    let new_then_old = |second_call| {
        [
            ok(1, 0, 1, put("k", "a"), Reply::Done),
            ok(1, 10, 100, put("k", "b"), Reply::Done),
            ok(2, 20, 30, get("k"), value("b")),
            ok(3, second_call, 50, get("k"), value("a")),
        ]
    };
    assert_eq!(reject(new_then_old(40)), [1, 2, 3, 4]);
    accept(new_then_old(25)); // overlapping reads may disagree
}

#[test]
fn touching_intervals_count_as_concurrent() {
    // A return and a call in the same microsecond have no known order.
    accept([
        ok(1, 0, 10, put("k", "a"), Reply::Done),
        ok(2, 10, 20, get("k"), ABSENT),
    ]);
    reject([
        ok(1, 0, 10, put("k", "a"), Reply::Done),
        ok(2, 11, 20, get("k"), ABSENT),
    ]);
}

#[test]
fn herlihy_and_wing_register_examples() {
    // H1-style: write 0; write 1 overlapping a read of 1, then a read of 0 by someone else.
    reject([
        ok(1, 0, 10, put("k", "0"), Reply::Done),
        ok(1, 20, 60, put("k", "1"), Reply::Done),
        ok(2, 25, 30, get("k"), value("1")),
        ok(3, 35, 40, get("k"), value("0")),
    ]);
    // Two overlapping writes, and readers that agree on one order.
    accept([
        ok(1, 0, 50, put("k", "0"), Reply::Done),
        ok(2, 0, 50, put("k", "1"), Reply::Done),
        ok(3, 10, 20, get("k"), value("1")),
        ok(3, 30, 40, get("k"), value("0")),
        ok(4, 60, 70, get("k"), value("0")),
    ]);
}

#[test]
fn readers_must_agree_on_the_order_of_concurrent_appends() {
    let two_readers = |second: &str| {
        [
            ok(1, 0, 10, append("k", "a"), Reply::Done),
            ok(2, 0, 10, append("k", "b"), Reply::Done),
            ok(3, 20, 30, get("k"), value("ab")),
            ok(4, 20, 30, get("k"), value(second)),
        ]
    };
    accept(two_readers("ab"));
    assert_eq!(reject(two_readers("ba")), [1, 2, 3, 4]);
}

#[test]
fn a_write_that_never_returned_may_take_effect_late_or_never() {
    let with_reads = |first: Reply, second: Reply| {
        [
            lost(1, 0, put("k", "a")),
            ok(2, 100, 110, get("k"), first),
            ok(2, 120, 130, get("k"), second),
        ]
    };
    let order = accept(with_reads(ABSENT, ABSENT));
    assert_eq!(order, [2, 3], "a write nobody saw is left out");
    assert_eq!(accept(with_reads(ABSENT, value("a"))), [2, 1, 3]);
    assert_eq!(accept(with_reads(value("a"), value("a"))), [1, 2, 3]);
    reject(with_reads(value("a"), ABSENT));
}

#[test]
fn a_lost_operation_takes_effect_at_most_once_and_not_before_its_call() {
    reject([
        lost(1, 0, append("k", "a")),
        ok(2, 10, 20, get("k"), value("aa")),
    ]);
    reject([
        ok(2, 10, 20, get("k"), value("a")),
        lost(1, 21, append("k", "a")),
    ]);
}

/// Two lost swaps look alike, but the first is on record as having failed, which it never can
/// here. It must not stand in the way of the other.
#[test]
fn a_lost_operation_with_a_reply_is_not_mistaken_for_one_without() {
    let failed = KvOperation {
        ret: Some(Reply::Swapped(false)),
        ..lost(1, 0, cas("k", None, "a"))
    };
    let order = accept([
        failed,
        lost(2, 1, cas("k", None, "a")),
        ok(3, 5, 6, get("k"), value("a")),
    ]);
    assert_eq!(order, [2, 3]);
}

#[test]
fn a_returned_operation_without_a_recorded_reply_must_still_happen() {
    let unknown = Operation {
        ret: None,
        ..ok(1, 0, 10, put("k", "a"), Reply::Done)
    };
    accept([unknown.clone(), ok(2, 20, 30, get("k"), value("a"))]);
    reject([unknown, ok(2, 20, 30, get("k"), ABSENT)]);
}

#[test]
fn competing_compare_and_swaps_have_one_winner() {
    let race = |second| {
        [
            ok(1, 0, 10, cas("k", None, "a"), Reply::Swapped(true)),
            ok(2, 0, 10, cas("k", None, "b"), Reply::Swapped(second)),
        ]
    };
    accept(race(false));
    assert_eq!(reject(race(true)), [1, 2]);
}

/// All overlap, and only one order works: the reverse of the one in which they were called.
#[test]
fn a_chain_of_swaps_is_followed_through_any_crowd() {
    let swaps = (0..8u64).map(|i| {
        let from = (i < 7).then(|| format!("v{}", i + 1));
        let swap = cas("k", from.as_deref(), &format!("v{i}"));
        ok(i, i, 100, swap, Reply::Swapped(true))
    });
    assert_eq!(accept(swaps), [8, 7, 6, 5, 4, 3, 2, 1]);
}

#[test]
fn a_failed_swap_needs_a_reason() {
    reject([ok(1, 0, 10, cas("k", None, "a"), Reply::Swapped(false))]);
    reject([
        ok(1, 0, 10, put("k", "a"), Reply::Done),
        ok(2, 20, 30, cas("k", Some("a"), "b"), Reply::Swapped(false)),
    ]);
    // An unanswered write whose value nobody ever observes can be that reason.
    accept([
        lost(3, 0, put("k", "z")),
        ok(1, 0, 10, put("k", "a"), Reply::Done),
        ok(2, 20, 30, cas("k", Some("a"), "b"), Reply::Swapped(false)),
    ]);
}

#[test]
fn an_empty_value_is_not_an_absent_one() {
    reject([
        ok(1, 0, 1, put("k", ""), Reply::Done),
        ok(1, 2, 3, get("k"), ABSENT),
    ]);
    reject([ok(1, 2, 3, get("k"), value(""))]);
    accept([
        ok(1, 0, 1, append("k", ""), Reply::Done),
        ok(1, 2, 3, get("k"), value("")),
    ]);
}

#[test]
fn a_reply_of_the_wrong_kind_is_a_violation() {
    assert_eq!(
        reject([ok(1, 0, 1, put("k", "a"), Reply::Swapped(true))]),
        [1]
    );
    assert_eq!(reject([ok(1, 0, 1, get("k"), Reply::Done)]), [1]);
}

#[test]
fn keys_are_independent_but_the_reported_order_is_global() {
    let order = accept([
        ok(1, 0, 10, put("x", "1"), Reply::Done),
        ok(1, 20, 30, put("y", "1"), Reply::Done),
        ok(1, 40, 50, put("x", "2"), Reply::Done),
        ok(2, 0, 60, get("y"), value("1")),
        ok(2, 70, 80, get("x"), value("2")),
    ]);
    assert_eq!(order.len(), 5);

    // The healthy key contributes nothing to the culprits.
    let culprits = reject([
        ok(1, 0, 10, put("x", "1"), Reply::Done),
        ok(1, 20, 30, put("y", "1"), Reply::Done),
        ok(2, 40, 50, get("x"), value("1")),
        ok(2, 60, 70, get("y"), ABSENT),
    ]);
    assert_eq!(culprits, [2, 4]);
}
