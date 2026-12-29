use crate::compact::Compact;
use crate::{check, explain, witness, Operation, Outcome, Search, Verdict};
use sb_kv::{Op, Reply};
use std::collections::BTreeMap;

/// After this many configurations, look for a single impossible reply before searching on: that is
/// cheap, and finds most contradictions however tangled the rest of the history is. In
/// `examples/throughput.rs`, 99% of the keys are decided in fewer than half as many. It takes at
/// least one per operation, though, so long histories get [`SUSPICIOUS_PER_OPERATION`].
const SUSPICIOUS: u64 = 2_000;
const SUSPICIOUS_PER_OPERATION: u64 = 4;

/// Checks a history of the key-value store, which starts out empty.
///
/// Every operation touches one key, so the history is linearizable exactly if its restriction to
/// each key is (Herlihy and Wing's locality theorem), and the keys are checked one at a time.
///
/// `budget` bounds the configurations visited *per key*, so that one hard key cannot hide a
/// violation on another; finding and minimising a small witness may cost as much again. A
/// violation on any key outranks an exhausted budget on others.
pub fn check_kv(history: &[Operation<Op, Reply>], budget: u64) -> Verdict {
    let mut by_key: BTreeMap<&str, Vec<&Operation<Op, Reply>>> = BTreeMap::new();
    for operation in history {
        by_key
            .entry(operation.op.key())
            .or_default()
            .push(operation);
    }

    let mut instants = Vec::with_capacity(history.len());
    let mut total_explored = 0;
    let mut gave_up = false;
    for operations in by_key.values() {
        let (model, compiled) = Compact::compile(operations);
        let suspicious = SUSPICIOUS.max(SUSPICIOUS_PER_OPERATION * operations.len() as u64);
        let mut search = check(&model, &compiled, budget.min(suspicious));
        if search.outcome == Outcome::OutOfBudget {
            if let Some(witness) = witness::around_one_reply(operations, budget.min(suspicious)) {
                return violation(&witness, budget);
            }
            if budget > suspicious {
                search = check(&model, &compiled, budget);
            }
        }
        let Search { outcome, explored } = search;
        total_explored += explored;
        match outcome {
            Outcome::Linearizable(order) => {
                // Give each operation the earliest instant its predecessors allow. That is never
                // after its return, or the order would not be legal.
                let mut now = 0;
                instants.extend(order.into_iter().map(|i| {
                    now = operations[i].call.max(now);
                    (now, operations[i].id)
                }));
            }
            Outcome::NotLinearizable => return violation(operations, budget),
            Outcome::OutOfBudget => gave_up = true,
        }
    }
    if gave_up {
        return Verdict::Unknown {
            explored: total_explored,
        };
    }
    // Instants respect real time across keys as well, so sorting by them merges the orders. The
    // sort is stable: operations on one key that share an instant stay in their order.
    instants.sort_by_key(|&(instant, _)| instant);
    Verdict::Linearizable {
        order: instants.into_iter().map(|(_, id)| id).collect(),
    }
}

fn violation(contradictory: &[&Operation<Op, Reply>], budget: u64) -> Verdict {
    let culprits = witness::minimize(contradictory, budget);
    Verdict::Violation {
        culprits: culprits.iter().map(|o| o.id).collect(),
        explanation: explain::explain(&culprits),
    }
}
