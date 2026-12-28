//! Running out of budget is reported as such, never as a verdict.

mod common;

use common::*;
use sb_check::{check, check_kv, KvModel, Outcome, Verdict};
use sb_kv::Reply;

/// Overlapping appends and a read that no order explains: every order has to be tried.
fn hard(width: u64) -> Vec<KvOperation> {
    let writes = (0..width).map(|i| {
        ok(
            i,
            0,
            100,
            append("k", &((b'a' + i as u8) as char).to_string()),
            Reply::Done,
        )
    });
    history(writes.chain([ok(99, 200, 201, get("k"), value("zz"))]))
}

#[test]
fn exhausted_budget_is_unknown() {
    assert_eq!(check_kv(&hard(8), 0), Verdict::Unknown { explored: 0 });
    assert_eq!(check_kv(&hard(8), 20), Verdict::Unknown { explored: 20 });
    assert!(matches!(
        check_kv(&hard(8), 1_000_000),
        Verdict::Violation { .. }
    ));
}

#[test]
fn generic_search_respects_the_budget() {
    let result = check(&KvModel, &hard(8), 100);
    assert_eq!(result.outcome, Outcome::OutOfBudget);
    assert_eq!(result.explored, 100);
}

#[test]
fn an_empty_history_needs_no_budget() {
    assert_eq!(check_kv(&[], 0), Verdict::Linearizable { order: vec![] });
}

#[test]
fn a_violation_on_one_key_outranks_an_exhausted_other() {
    let mut ops = hard(8);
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
