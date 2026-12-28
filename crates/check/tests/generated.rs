//! Simulator-sized histories: correct ones are accepted, sabotaged ones are not.

mod common;

use common::*;
use sb_check::{check_kv, Verdict};
use sb_kv::{Op, Reply};

const BUDGET: u64 = 1_000_000;

const WORKLOADS: [Workload; 4] = [
    Workload {
        clients: 8,
        ops_per_client: 25,
        keys: 4,
        lost_percent: 0,
    },
    Workload {
        clients: 8,
        ops_per_client: 25,
        keys: 4,
        lost_percent: 10,
    },
    Workload {
        clients: 8,
        ops_per_client: 25,
        keys: 4,
        lost_percent: 30,
    },
    Workload {
        clients: 5,
        ops_per_client: 40,
        keys: 1,
        lost_percent: 15,
    },
];

#[test]
fn histories_linearizable_by_construction_are_accepted() {
    let mut rng = Rng(1);
    for workload in WORKLOADS {
        for round in 0..300 {
            let h = linearizable(&mut rng, workload);
            match check_kv(&h, BUDGET) {
                Verdict::Linearizable { order } => assert_valid_order(&h, &order),
                other => panic!("round {round}, {}% lost: {other:?}", workload.lost_percent),
            }
        }
    }
}

/// Sabotages the reply of the last read that saw a value, in a way that no linearization can
/// explain, and checks that the culprits include that read and are few.
fn sabotage(name: &str, corrupt: impl Fn(&[KvOperation], usize, &str) -> Option<String>) {
    let mut rng = Rng(2);
    let mut caught = 0;
    for workload in WORKLOADS {
        for round in 0..200 {
            let mut h = linearizable(&mut rng, workload);
            let last_seen = (0..h.len()).rev().find_map(|i| match &h[i].ret {
                Some(Reply::Value(Some(v))) => corrupt(&h, i, v).map(|bad| (i, bad)),
                _ => None,
            });
            let Some((read, bad)) = last_seen else {
                continue;
            };
            h[read].ret = Some(value(&bad));
            match check_kv(&h, BUDGET) {
                Verdict::Violation {
                    culprits,
                    explanation,
                } => {
                    assert!(
                        culprits.contains(&h[read].id),
                        "{name} {round}: {culprits:?} misses the bad read"
                    );
                    assert!(select(&h, &culprits)
                        .iter()
                        .all(|o| o.op.key() == h[read].op.key()));
                    let kept = select(&h, &culprits);
                    assert!(
                        matches!(check_kv(&kept, BUDGET), Verdict::Violation { .. }),
                        "{name} {round}"
                    );
                    assert!(explanation.contains(h[read].op.key()), "{explanation}");
                    caught += 1;
                }
                other => panic!("{name} {round}: {other:?}"),
            }
        }
    }
    assert!(caught > 400, "{name}: only {caught} histories were usable");
}

#[test]
fn values_from_nowhere_are_rejected() {
    sabotage("nowhere", |_, _, seen| Some(format!("{seen}ghost;")));
}

#[test]
fn duplicated_appends_are_rejected() {
    // Values are unique, so any fragment showing up twice was applied twice.
    sabotage("duplicate", |_, _, seen| {
        Some(format!("{seen}{}", seen.split_inclusive(';').next()?))
    });
}

#[test]
fn values_from_the_future_are_rejected() {
    sabotage("future", |h, read, _| {
        h.iter().find_map(|o| match &o.op {
            Op::Put { key, value } if key == h[read].op.key() && Some(o.call) > h[read].done => {
                Some(value.clone())
            }
            _ => None,
        })
    });
}

#[test]
fn verdicts_are_deterministic() {
    let mut rng = Rng(3);
    for _ in 0..50 {
        let mut h = linearizable(&mut rng, WORKLOADS[2]);
        if let Some(op) = h
            .iter_mut()
            .rev()
            .find(|o| matches!(o.ret, Some(Reply::Value(_))))
        {
            op.ret = Some(value("ghost;"));
        }
        assert_eq!(check_kv(&h, BUDGET), check_kv(&h, BUDGET));
    }
}

/// Unanswered writes are the classic blow-up: each may go anywhere, in any order. Forty of them
/// before a contradiction must not exhaust the budget.
#[test]
fn many_lost_writes_do_not_blow_up() {
    let mut ops: Vec<KvOperation> = (0..40)
        .map(|i| lost(i, i, append("k", &format!("lost{i};"))))
        .collect();
    for i in 0..20 {
        ops.push(ok(
            100,
            100 + 10 * i,
            105 + 10 * i,
            append("k", &format!("w{i};")),
            Reply::Done,
        ));
    }
    ops.push(ok(100, 1000, 1001, put("k", "x"), Reply::Done));
    ops.push(ok(100, 1010, 1011, get("k"), ABSENT));
    let verdict = check_kv(&history(ops), 10_000);
    assert!(matches!(verdict, Verdict::Violation { .. }), "{verdict:?}");
}
