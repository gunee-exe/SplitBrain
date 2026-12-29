//! Running out of budget is reported as such, never as a verdict.

mod common;

use common::*;
use sb_check::{check, check_kv, KvModel, Outcome, Verdict};
use sb_kv::Reply;

/// Overlapping identical appends, and a read that claims `read` of them: unless that is all of
/// them, every subset has to be tried, and none of them can be left out of the argument.
fn tangled(appends: u64, read: usize) -> Vec<KvOperation> {
    let writes = (0..appends).map(|i| ok(i, 0, 100, append("k", "a"), Reply::Done));
    history(writes.chain([ok(99, 200, 201, get("k"), value(&"a".repeat(read)))]))
}

fn hard() -> Vec<KvOperation> {
    tangled(8, 9)
}

#[test]
fn exhausted_budget_is_unknown() {
    assert_eq!(check_kv(&hard(), 0), Verdict::Unknown { explored: 0 });
    assert_eq!(check_kv(&hard(), 20), Verdict::Unknown { explored: 20 });
    assert!(matches!(
        check_kv(&hard(), 1_000_000),
        Verdict::Violation { .. }
    ));
}

#[test]
fn generic_search_respects_the_budget() {
    let result = check(&KvModel, &hard(), 100);
    assert_eq!(result.outcome, Outcome::OutOfBudget);
    assert_eq!(result.explored, 100);
}

#[test]
fn an_empty_history_needs_no_budget() {
    assert_eq!(check_kv(&[], 0), Verdict::Linearizable { order: vec![] });
}

#[test]
fn a_violation_on_one_key_outranks_an_exhausted_other() {
    let mut ops = hard();
    ops.push(ok(1, 300, 301, get("z"), value("ghost")));
    let h = history(ops);
    match check_kv(&h, 20) {
        Verdict::Violation { culprits, .. } => assert_eq!(culprits, [10]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_larger_budget_never_changes_a_verdict() {
    let mut rng = Rng(11);
    for _ in 0..2_000 {
        let h = arbitrary(&mut rng, 7, 1);
        let full = check_kv(&h, 1_000_000);
        for budget in [1, 3, 10, 30] {
            match (check_kv(&h, budget), &full) {
                (Verdict::Unknown { explored }, _) => assert!(explored <= budget),
                (Verdict::Linearizable { order }, Verdict::Linearizable { order: expected }) => {
                    assert_eq!(order, *expected);
                }
                (Verdict::Violation { culprits, .. }, Verdict::Violation { .. }) => {
                    assert!(!brute_force(&select(&h, &culprits)));
                }
                (small, full) => panic!("{small:?} with budget {budget}, but {full:?}"),
            }
        }
    }
}

/// One impossible reply in a history far too tangled to search exhaustively on this budget.
#[test]
fn an_impossible_reply_is_found_even_when_the_full_search_gives_up() {
    let mut ops = tangled(20, 20);
    ops.push(ok(1, 300, 301, get("k"), value("ghost")));
    let h = history(ops);
    assert_eq!(check(&KvModel, &h, 3_000).outcome, Outcome::OutOfBudget);
    let verdict = check_kv(&h, 5_000);
    assert!(
        matches!(&verdict, Verdict::Violation { culprits, .. } if *culprits == [22]),
        "{verdict:?}"
    );
}

/// The budget is meant to bound the time as well. Nothing here takes any searching, so what is
/// left is the overhead, which used to grow with the cube of the length: 90 s for this one.
#[test]
fn long_histories_of_one_key_take_seconds_not_minutes() {
    let ops = (0..4_000u64).flat_map(|i| {
        let v = format!("v{i};");
        [
            ok(1, 20 * i, 20 * i + 5, put("k", &v), Reply::Done),
            ok(2, 20 * i + 10, 20 * i + 15, get("k"), value(&v)),
        ]
    });
    let mut ops: Vec<KvOperation> = ops.collect();
    let began = std::time::Instant::now();
    let good = check_kv(&history(ops.clone()), 1_000_000);
    assert!(matches!(good, Verdict::Linearizable { .. }), "{good:?}");
    ops.push(ok(3, 90_000, 90_001, get("k"), value("v0;")));
    let Verdict::Violation { culprits, .. } = check_kv(&history(ops), 1_000_000) else {
        panic!("accepted a stale read")
    };
    assert_eq!(culprits, [1, 7_999, 8_001]);
    assert!(began.elapsed().as_secs() < 20, "{:?}", began.elapsed());
}
