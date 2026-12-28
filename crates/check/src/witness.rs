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
    let w = history[index];
    let others = || {
        history
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, o)| *o)
    };

    let before = |a: &KvOperation, b: &KvOperation| a.done.is_some_and(|done| done < b.call);
    let apart = |r: &KvOperation| {
        before(r, w)
            || others().any(|u| {
                matches!(u.op, Op::Put { .. } | Op::Delete { .. }) && before(w, u) && before(u, r)
            })
    };

    is_pure(w)
        || others().all(|r| match (observation(r), &w.op) {
            (Observation::Nothing, _) => true,
            (Observation::Other, _) => apart(r),
            (Observation::Value(Some(seen)), Op::Put { value, .. } | Op::Cas { value, .. }) => {
                !seen.starts_with(value.as_str())
            }
            (Observation::Value(Some(seen)), Op::Append { value, .. }) => {
                !seen.contains(value.as_str())
            }
            (Observation::Value(None), Op::Delete { .. }) => apart(r),
            (Observation::Value(Some(seen)), Op::Delete { .. }) => {
                let rebuilt = others().any(
                |o| matches!(&o.op, Op::Append { value, .. } if seen.starts_with(value.as_str())),
            );
                !rebuilt || apart(r)
            }
            (Observation::Value(None), _) => true,
            (Observation::Value(_), Op::Get { .. }) => unreachable!("gets are pure"),
        })
}

/// Removes every operation that `expendable` selects and [`can_drop`] permits.
fn drop_all<'a>(
    history: &[&'a KvOperation],
    expendable: impl Fn(&KvOperation) -> bool,
) -> Vec<&'a KvOperation> {
    let mut kept = history.to_vec();
    // Observers first, as they are what holds the writes in place.
    kept.retain(|o| !(is_pure(o) && expendable(o)));
    for i in (0..kept.len()).rev() {
        if expendable(kept[i]) && can_drop(&kept, i) {
            kept.remove(i);
        }
    }
    kept
}

/// Whether `history` was proven non-linearizable within the `left` over budget, which is reduced.
fn is_contradictory(history: &[&KvOperation], left: &mut u64) -> bool {
    let (model, compiled) = Compact::compile(history);
    let result = check(&model, &compiled, *left);
    *left -= result.explored;
    result.outcome == Outcome::NotLinearizable
}

/// Looks for a reply that is impossible given little more than the writes it depends on. Most
/// violations are of this kind, and the searches are tiny. Finding none proves nothing.
pub(crate) fn around_one_reply<'a>(
    history: &[&'a KvOperation],
    budget: u64,
) -> Option<Vec<&'a KvOperation>> {
    let mut left = budget;
    history
        .iter()
        .filter(|o| o.ret.is_some())
        .map(|reply| drop_all(history, |o| o.id != reply.id))
        .find(|candidate| is_contradictory(candidate, &mut left))
}

/// Shrinks a non-linearizable history of one key until no single permitted removal keeps the
/// contradiction. The result is in call order.
///
/// Proving that a contradiction is still there takes an exhaustive search, so large steps come
/// first: [`around_one_reply`] if that succeeds, otherwise blocks of shrinking size are removed, as in delta debugging.
///
/// Either phase visits at most `budget` configurations; past that, the smallest witness
/// so far is returned, which is still a contradiction.
pub(crate) fn minimize<'a>(history: &[&'a KvOperation], budget: u64) -> Vec<&'a KvOperation> {
    let mut kept = history.to_vec();
    kept.sort_by_key(|o| (o.call, o.id));
    let mut block = kept.len().div_ceil(2);
    if let Some(found) = around_one_reply(&kept, budget) {
        kept = found;
        block = 1;
    }

    let mut left = budget;
    loop {
        let size = kept.len();
        let mut end = size;
        while end > 0 {
            let start = end.saturating_sub(block);
            let ids: Vec<u64> = kept[start..end].iter().map(|o| o.id).collect();
            let candidate = drop_all(&kept, |o| ids.contains(&o.id));
            if candidate.len() < kept.len() && is_contradictory(&candidate, &mut left) {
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
