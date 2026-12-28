//! The checker against a brute-force reference, on random small histories.

mod common;

use common::*;
use sb_check::{check, check_kv, KvModel, Outcome, Verdict};

const BUDGET: u64 = 1_000_000;

/// Compares on `count` histories and returns how many were linearizable.
fn compare(count: u64, mut generate: impl FnMut(&mut Rng) -> Vec<KvOperation>) -> u64 {
    let mut rng = Rng(0x5eed);
    let mut accepted = 0;
    for round in 0..count {
        let h = generate(&mut rng);
        let expected = brute_force(&h);
        match check_kv(&h, BUDGET) {
            Verdict::Linearizable { order } => {
                assert!(expected, "round {round}: wrongly accepted {h:#?}");
                assert_valid_order(&h, &order);
                accepted += 1;
            }
            Verdict::Violation { culprits, .. } => {
                assert!(!expected, "round {round}: wrongly rejected {h:#?}");
                let witness = select(&h, &culprits);
                assert_eq!(witness.len(), culprits.len());
                assert!(
                    !brute_force(&witness),
                    "round {round}: culprits {culprits:?} are innocent in {h:#?}"
                );
            }
            Verdict::Unknown { explored } => panic!("round {round}: gave up after {explored}"),
        }
    }
    accepted
}

#[test]
fn agrees_on_arbitrary_single_key_histories() {
    let accepted = compare(60_000, |rng| arbitrary(rng, 6, 1));
    assert!(
        (6_000..54_000).contains(&accepted),
        "one-sided sample: {accepted} accepted"
    );
}

#[test]
fn agrees_on_arbitrary_two_key_histories() {
    let accepted = compare(30_000, |rng| arbitrary(rng, 7, 2));
    assert!(
        (3_000..27_000).contains(&accepted),
        "one-sided sample: {accepted} accepted"
    );
}

/// Take a linearizable history and give one operation the reply of another: near-misses, where
/// purely random histories tend to be blatantly wrong.
#[test]
fn agrees_on_near_misses() {
    let accepted = compare(30_000, |rng| {
        let workload = Workload {
            clients: 3,
            ops_per_client: 2,
            keys: 1,
            lost_percent: 25,
        };
        let mut h = linearizable(rng, workload);
        let (from, to) = (rng.below(6) as usize, rng.below(6) as usize);
        let same_kind = std::mem::discriminant(&h[from].op) == std::mem::discriminant(&h[to].op);
        if same_kind && h[to].ret.is_some() && h[from].ret.is_some() {
            h[to].ret = h[from].ret.clone();
        }
        h
    });
    assert!(
        (3_000..29_900).contains(&accepted),
        "one-sided sample: {accepted} accepted"
    );
}

/// The generic search over the plain, uncompressed model gives the same answers.
#[test]
fn generic_search_over_the_plain_model_agrees() {
    let mut rng = Rng(7);
    for round in 0..30_000 {
        let h = arbitrary(&mut rng, 6, 1);
        match check(&KvModel, &h, BUDGET).outcome {
            Outcome::Linearizable(order) => {
                let ids: Vec<u64> = order.iter().map(|&i| h[i].id).collect();
                assert_valid_order(&h, &ids);
            }
            Outcome::NotLinearizable => {
                assert!(!brute_force(&h), "round {round}: wrongly rejected {h:#?}")
            }
            Outcome::OutOfBudget => panic!("round {round}: gave up"),
        }
    }
}
