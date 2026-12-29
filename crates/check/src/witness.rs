//! Honest sub-histories.
//!
//! Removing operations from a history can *create* a contradiction: without the put that wrote
//! it, any value read comes from nowhere. A sub-history is evidence against the full one only if
//! it was reached by removals that keep linearizable histories linearizable. Then a contradiction
//! that remains at the end was there from the start. [`can_drop`] admits such removals only.
//!
//! # Why the rule is sound
//!
//! Take any legal order of the history and strike out the operation `w`.
//!
//! *If `w` is a get or a failed swap*, it did not change the state, so everything else still fits.
//!
//! *If `w` is a write*, the state differs from `w` up to the next operation that overwrites the
//! value; call that stretch the window. All is well if no operation in the window depends on the
//! state. An operation `r` that does is
//!
//! - *not in the window by time*, if `r` returned before `w` was called, or if some put or delete
//!   lies entirely between `w` and `r`; or
//! - *not in the window by value*, if `r` observed a definite value that cannot occur there. In the
//!   window the value starts with what `w` put, or contains what `w` appended, or, after a delete,
//!   is absent or starts with some appended fragment. For an unanswered swap "observed" means
//!   expected: in the window it does not match, so it did nothing and can be left out.
//!
//! A failed swap, or one with an unrecorded reply, observes no definite value: removing `w` might
//! make it match. For those only the argument by time counts.
//!
//! # Beyond soundness
//!
//! In "put a, put b, read a" the argument by time alone would allow removing the put of a, and
//! leave a true but misleading "read a from nowhere". So a write that may have contributed to an
//! observed value stays, even where dropping it would be sound.

use crate::compact::Compact;
use crate::{check, Operation, Outcome};
use sb_kv::{Op, Reply};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

type KvOperation = Operation<Op, Reply>;

/// What an operation reveals about the state it executed in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Observation<'a> {
    Nothing,
    /// The value was this one. For a swap that never returned: it had an effect only if it was.
    Value(Option<&'a str>),
    /// Its outcome depends on the state in some other way.
    Other,
}

pub(crate) fn observation(o: &KvOperation) -> Observation<'_> {
    match (&o.op, &o.ret) {
        (Op::Get { .. }, Some(Reply::Value(value))) => Observation::Value(value.as_deref()),
        (Op::Cas { expect, .. }, Some(Reply::Swapped(true))) => {
            Observation::Value(expect.as_deref())
        }
        (Op::Cas { expect, .. }, None) if o.done.is_none() => Observation::Value(expect.as_deref()),
        (Op::Cas { .. }, _) => Observation::Other,
        _ => Observation::Nothing,
    }
}

/// Whether the operation certainly left the state alone.
fn is_pure(o: &KvOperation) -> bool {
    o.op.is_read()
        || matches!(
            (&o.op, &o.ret),
            (Op::Cas { .. }, Some(Reply::Swapped(false)))
        )
}

/// Whether removing `history[index]` is certain not to create a contradiction, and does not take
/// away the source of an observed value. All operations must be on the same key.
pub fn can_drop(history: &[&KvOperation], index: usize) -> bool {
    Influence::of(history).permits_dropping(history[index])
}

/// The operations that matter when another is to be dropped. In a long history they are few, once
/// the gets are gone.
struct Influence<'a> {
    /// Whatever observes something.
    observers: ById<'a>,
    /// Puts and deletes.
    overwriters: ById<'a>,
    appends: ById<'a>,
    /// How many pairs of operations have been compared, roughly.
    comparisons: Cell<u64>,
}

type ById<'a> = BTreeMap<u64, &'a KvOperation>;

impl<'a> Influence<'a> {
    fn of(history: &[&'a KvOperation]) -> Self {
        let select = |wanted: fn(&KvOperation) -> bool| {
            let wanted = history.iter().filter(|o| wanted(o));
            wanted.map(|o| (o.id, *o)).collect()
        };
        Influence {
            observers: select(|o| observation(o) != Observation::Nothing),
            overwriters: select(|o| matches!(o.op, Op::Put { .. } | Op::Delete { .. })),
            appends: select(|o| matches!(o.op, Op::Append { .. })),
            comparisons: Cell::new(0),
        }
    }

    fn remove(&mut self, dropped: &KvOperation) {
        self.observers.remove(&dropped.id);
        self.overwriters.remove(&dropped.id);
        self.appends.remove(&dropped.id);
    }

    /// Notes that something is about to be compared with all of `others`.
    fn count(&self, others: &ById) {
        let total = self.comparisons.get() + others.len() as u64;
        self.comparisons.set(total);
    }

    fn permits_dropping(&self, w: &KvOperation) -> bool {
        let before = |a: &KvOperation, b: &KvOperation| a.done.is_some_and(|done| done < b.call);
        let apart = |r: &KvOperation| {
            self.count(&self.overwriters);
            let mut overwriters = self.overwriters.values();
            before(r, w) || overwriters.any(|u| before(w, u) && before(u, r))
        };

        self.count(&self.observers);
        is_pure(w)
            || self.observers.values().filter(|r| r.id != w.id).all(|r| {
                match (observation(r), &w.op) {
                    (Observation::Nothing, _) => true,
                    (Observation::Other, _) => apart(r),
                    (
                        Observation::Value(Some(seen)),
                        Op::Put { value, .. } | Op::Cas { value, .. },
                    ) => !seen.starts_with(value.as_str()),
                    (Observation::Value(Some(seen)), Op::Append { value, .. }) => {
                        !seen.contains(value.as_str())
                    }
                    (Observation::Value(None), Op::Delete { .. }) => apart(r),
                    (Observation::Value(Some(seen)), Op::Delete { .. }) => {
                        self.count(&self.appends);
                        let rebuilt = self.appends.values().any(|o| {
                            matches!(&o.op, Op::Append { value, .. } if seen.starts_with(value.as_str()))
                        });
                        !rebuilt || apart(r)
                    }
                    (Observation::Value(None), _) => true,
                    (Observation::Value(_), Op::Get { .. }) => unreachable!("gets are pure"),
                }
            })
    }
}

/// What finding a witness may still cost.
struct Effort {
    /// Configurations to visit.
    configurations: u64,
    /// Pairs of operations to compare. Without this limit, histories of many thousand operations
    /// would take minutes. Those of a few hundred never get near it.
    comparisons: u64,
}

impl Effort {
    fn new(configurations: u64) -> Effort {
        Effort {
            configurations,
            comparisons: 100_000_000,
        }
    }

    /// Removes every operation that `expendable` selects and [`can_drop`] permits. `None` if that
    /// takes too long.
    fn drop_all<'a>(
        &mut self,
        history: &[&'a KvOperation],
        expendable: impl Fn(&KvOperation) -> bool,
    ) -> Option<Vec<&'a KvOperation>> {
        let mut kept = history.to_vec();
        // Observers first, as they are what holds the writes in place.
        kept.retain(|o| !(is_pure(o) && expendable(o)));
        let mut influence = Influence::of(&kept);
        let mut dropped = BTreeSet::new();
        for o in kept.iter().rev().filter(|o| expendable(o)) {
            if influence.comparisons.get() > self.comparisons {
                return None;
            }
            if influence.permits_dropping(o) {
                influence.remove(o);
                dropped.insert(o.id);
            }
        }
        self.comparisons = self.comparisons.saturating_sub(influence.comparisons.get());
        kept.retain(|o| !dropped.contains(&o.id));
        Some(kept)
    }

    /// Whether `history` was proven non-linearizable with the configurations left over.
    fn is_contradictory(&mut self, history: &[&KvOperation]) -> bool {
        let (model, compiled) = Compact::compile(history);
        let result = check(&model, &compiled, self.configurations);
        self.configurations -= result.explored;
        result.outcome == Outcome::NotLinearizable
    }
}

/// Looks for a reply that is impossible given little more than the writes it depends on. Most
/// violations are of this kind, and the searches are tiny. Finding none proves nothing.
pub(crate) fn around_one_reply<'a>(
    history: &[&'a KvOperation],
    budget: u64,
) -> Option<Vec<&'a KvOperation>> {
    let mut effort = Effort::new(budget);
    for reply in history.iter().filter(|o| o.ret.is_some()) {
        let candidate = effort.drop_all(history, |o| o.id != reply.id)?;
        if effort.is_contradictory(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Shrinks a non-linearizable history of one key until no single permitted removal keeps the
/// contradiction. The result is in call order.
///
/// Proving that a contradiction is still there takes an exhaustive search, so large steps come
/// first: [`around_one_reply`] if that succeeds, otherwise blocks of shrinking size are removed, as in delta debugging.
///
/// Either phase visits at most `budget` configurations and is limited in time; past that, the
/// smallest witness so far is returned, which is still a contradiction.
pub(crate) fn minimize<'a>(history: &[&'a KvOperation], budget: u64) -> Vec<&'a KvOperation> {
    let mut kept = history.to_vec();
    kept.sort_by_key(|o| (o.call, o.id));
    let mut block = kept.len().div_ceil(2);
    if let Some(found) = around_one_reply(&kept, budget) {
        kept = found;
        block = 1;
    }

    let mut effort = Effort::new(budget);
    loop {
        let size = kept.len();
        let mut end = size;
        while end > 0 {
            let start = end.saturating_sub(block);
            let ids: BTreeSet<u64> = kept[start..end].iter().map(|o| o.id).collect();
            let Some(candidate) = effort.drop_all(&kept, |o| ids.contains(&o.id)) else {
                return kept;
            };
            if candidate.len() < kept.len() && effort.is_contradictory(&candidate) {
                kept = candidate;
            }
            end = start;
        }
        if block > 1 {
            block = block.div_ceil(2);
        } else if kept.len() == size {
            return kept;
        }
    }
}
