//! Culprit sub-histories are honest: small, contradictory on their own, and never contradictory
//! merely because something that explains them was left out.

mod common;

use common::*;
use sb_check::{check_kv, witness::can_drop, Verdict};
use sb_kv::Reply;

const BUDGET: u64 = 1_000_000;

/// The property the whole argument rests on: an allowed drop never breaks a good history.
#[test]
fn an_allowed_drop_preserves_linearizability() {
    let mut rng = Rng(21);
    let (mut good, mut drops_of_writes) = (0, 0);
    for round in 0..120_000 {
        let h = if rng.percent(50) {
            arbitrary(&mut rng, 6, 1)
        } else {
            linearizable(
                &mut rng,
                Workload {
                    clients: 3,
                    ops_per_client: 2,
                    keys: 1,
                    lost_percent: 25,
                },
            )
        };
        if !brute_force(&h) {
            continue;
        }
        good += 1;
        let refs: Vec<&KvOperation> = h.iter().collect();
        for i in (0..h.len()).filter(|&i| can_drop(&refs, i)) {
            drops_of_writes += u32::from(!h[i].op.is_read());
            let mut rest = h.clone();
            rest.remove(i);
            assert!(
                brute_force(&rest),
                "round {round}: dropping op {} broke {h:#?}",
                h[i].id
            );
        }
    }
    assert!(
        good > 20_000 && drops_of_writes > 10_000,
        "weak sample: {good} histories, {drops_of_writes} writes"
    );
}

/// Nothing more can be removed: any further allowed drop would lose the contradiction.
#[test]
fn culprits_are_minimal() {
    let mut rng = Rng(22);
    let mut violations = 0;
    for _ in 0..20_000 {
        let h = arbitrary(&mut rng, 7, 1);
        let Verdict::Violation { culprits, .. } = check_kv(&h, BUDGET) else {
            continue;
        };
        violations += 1;
        let kept = select(&h, &culprits);
        let refs: Vec<&KvOperation> = kept.iter().collect();
        for i in (0..kept.len()).filter(|&i| can_drop(&refs, i)) {
            let mut rest = kept.clone();
            rest.remove(i);
            assert!(
                brute_force(&rest),
                "op {} is superfluous in {kept:#?}",
                kept[i].id
            );
        }
    }
    assert!(violations > 5_000, "weak sample: {violations}");
}

#[test]
fn the_source_of_an_observed_value_is_kept() {
    let h = history([
        ok(1, 0, 1, put("k", "a"), Reply::Done),
        ok(1, 2, 3, append("k", "b"), Reply::Done),
        ok(2, 4, 5, get("k"), value("ab")),
        lost(3, 0, append("k", "never seen")),
    ]);
    let refs: Vec<&KvOperation> = h.iter().collect();
    let droppable: Vec<bool> = (0..h.len()).map(|i| can_drop(&refs, i)).collect();
    assert_eq!(droppable, [false, false, true, true]);
}

#[test]
fn a_failed_swap_pins_the_writes_that_may_explain_it() {
    let h = history([
        ok(1, 0, 1, put("k", "old"), Reply::Done), // overwritten before the swap started
        ok(1, 2, 3, put("k", "b"), Reply::Done),   // the reason it failed
        ok(2, 4, 5, cas("k", Some("a"), "c"), Reply::Swapped(false)),
        ok(1, 6, 7, put("k", "z"), Reply::Done), // too late to matter
    ]);
    let refs: Vec<&KvOperation> = h.iter().collect();
    let droppable: Vec<bool> = (0..h.len()).map(|i| can_drop(&refs, i)).collect();
    assert_eq!(droppable, [true, false, true, true]);
}

#[test]
fn a_stale_read_in_a_long_history_needs_three_culprits() {
    let mut ops: Vec<KvOperation> = (0..30u64)
        .flat_map(|i| {
            let v = format!("v{i};");
            [
                ok(1, 100 * i, 100 * i + 10, put("k", &v), Reply::Done),
                ok(2, 100 * i + 20, 100 * i + 30, get("k"), value(&v)),
                lost(10 + i, 100 * i + 5, append("k", &format!("lost{i};"))),
            ]
        })
        .collect();
    ops.push(ok(3, 5000, 5001, get("k"), value("v28;")));
    let h = history(ops);
    let Verdict::Violation { culprits, .. } = check_kv(&h, BUDGET) else {
        panic!("accepted a stale read")
    };
    assert_eq!(culprits, [85, 88, 91]);
}
