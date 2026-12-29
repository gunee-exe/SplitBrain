//! Turns a minimal witness into a sentence.
//!
//! Each specific story is told only when it is demonstrably what is wrong: either it is a
//! contradiction by itself (a value that cannot be composed from the writes), or it accounts for
//! every operation of the witness. As the witness is contradictory, the story then is the reason.
//! Everything else gets a generic sentence that is always true.

use crate::witness::{observation, Observation};
use crate::Operation;
use sb_kv::{Op, Reply};

type KvOperation = Operation<Op, Reply>;

/// Explains a non-linearizable, minimised history of one key.
pub fn explain(witness: &[&KvOperation]) -> String {
    if let Some(o) = witness.iter().find(|o| !reply_fits(o)) {
        let (who, key, when) = (write(o), o.op.key(), span(o));
        return format!("{who} on {key} at {when} got a reply that such an operation cannot have");
    }
    // Blame the last operation that observed something: up to there all was still well.
    let victim = witness
        .iter()
        .filter(|o| o.ret.is_some() && observation(o) != Observation::Nothing)
        .max_by_key(|o| (o.call, o.id));
    let Some(victim) = victim else {
        return format!(
            "no order of the {} operations listed allows their replies",
            witness.len()
        );
    };
    let rest: Vec<&KvOperation> = witness
        .iter()
        .copied()
        .filter(|o| o.id != victim.id)
        .collect();
    let reason = match (observation(victim), &victim.op) {
        (Observation::Value(seen), _) => bad_observation(victim, seen, &rest),
        (Observation::Other, Op::Cas { expect, .. }) => {
            bad_failure(victim, expect.as_deref(), &rest)
        }
        _ => None,
    };
    let reason = reason.unwrap_or_else(|| {
        let n = witness.len();
        format!("but no order of the {n} operations listed that respects real time allows it")
    });
    format!("{}, {reason}", outcome(victim))
}

/// Why `victim` cannot have observed `seen`.
fn bad_observation(
    victim: &KvOperation,
    seen: Option<&str>,
    rest: &[&KvOperation],
) -> Option<String> {
    let that = if victim.op.is_read() {
        "that value"
    } else {
        "the value it replaced"
    };
    let sources = match seen {
        None => Vec::new(),
        Some(seen) => {
            let issued: Vec<&KvOperation> = rest
                .iter()
                .copied()
                .filter(|w| !returned_before(victim, w))
                .collect();
            match compose(seen, &issued, Use::Once).ok()? {
                Some(sources) => sources,
                None => return impossible_value(victim, seen, that, rest, &issued),
            }
        }
    };

    let (reads, writes): (Vec<&KvOperation>, Vec<&KvOperation>) =
        rest.iter().partition(|o| o.op.is_read());
    // What follows blames the writes, or one read and the writes. If a swap that wrote nothing, or
    // may not have, belongs to the contradiction, that is not the whole story.
    if writes.iter().any(|w| observation(w) == Observation::Other) || reads.len() > 1 {
        return None;
    }
    if let Some(other) = reads.first() {
        if observation(other) == Observation::Value(seen) {
            return None;
        }
        let already = if returned_before(other, victim) {
            "had already "
        } else {
            ""
        };
        let read = format!("{already}{}", read(other));
        return Some(format!(
            "but client {} {read}, and no order of the writes allows both",
            other.client
        ));
    }

    // What the observed state consists of: the writes that made the value, or for no value at all,
    // the deletes that may have removed one.
    let basis: Vec<&KvOperation> = match seen {
        Some(_) => sources.clone(),
        None => writes.iter().copied().filter(|w| is_delete(w)).collect(),
    };
    let mut missing: Vec<&KvOperation> = writes
        .into_iter()
        .filter(|w| sources.iter().all(|s| s.id != w.id))
        .collect();
    if missing.len() > 1 && starts_absent(&sources) {
        // Deletes are part of how the value came about.
        missing.retain(|w| !is_delete(w));
    }
    let superseding = missing
        .iter()
        .filter(|w| returned_before(w, victim) && basis.iter().all(|b| returned_before(b, w)))
        .max_by_key(|w| (w.done, w.id));
    if let Some(newer) = superseding {
        return Some(format!(
            "but {} had already completed at {}",
            write(newer),
            ms(newer.done?)
        ));
    }
    match missing[..] {
        [] => sources.iter().enumerate().find_map(|(i, first)| {
            let second = sources[i + 1..]
                .iter()
                .find(|second| returned_before(second, first))?;
            Some(format!(
                "but {that} puts {} before {}, although the latter had completed at {} before \
                 the former began at {}",
                write(first),
                write(second),
                ms(second.done?),
                ms(first.call),
            ))
        }),
        [missing] if returned_before(missing, victim) => {
            let (write_missing, done) = (write(missing), ms(missing.done?));
            Some(match sources.iter().find(|s| returned_before(missing, s)) {
                Some(later) => format!(
                    "but {that} has {} and not {write_missing}, which had completed at {done} \
                     before the former began: the write was lost",
                    write(later),
                ),
                None => format!("but {write_missing} had already completed at {done}"),
            })
        }
        _ => None,
    }
}

/// Why no order of the writes `issued` before `victim` returned can ever produce `seen`.
fn impossible_value(
    victim: &KvOperation,
    seen: &str,
    that: &str,
    rest: &[&KvOperation],
    issued: &[&KvOperation],
) -> Option<String> {
    if let Some(sources) = compose(seen, rest, Use::Once).ok()? {
        let future = sources.iter().find(|w| returned_before(victim, w))?;
        return Some(format!(
            "before {} was even issued at {}",
            write(future),
            ms(future.call)
        ));
    }
    if let Some(sources) = compose(seen, issued, Use::Repeatedly).ok()? {
        let (_, repeated) = sources
            .iter()
            .enumerate()
            .find(|(i, w)| sources[..*i].iter().any(|earlier| earlier.id == w.id))?;
        return Some(format!(
            "but {that} contains {} ({}) more than once",
            write(repeated),
            span(repeated)
        ));
    }
    if compose(seen, rest, Use::Repeatedly).ok()?.is_some() {
        return None; // both repeated and from the future
    }
    let key = victim.op.key();
    Some(format!(
        "but no combination of the writes issued to {key} produces {that}"
    ))
}

/// Why a swap that expected `expect` cannot have failed.
fn bad_failure(
    victim: &KvOperation,
    expect: Option<&str>,
    rest: &[&KvOperation],
) -> Option<String> {
    let key = victim.op.key();
    let sources = match expect {
        None if rest.is_empty() => {
            return Some(format!("but nothing had been written to {key} by then"));
        }
        None => Vec::new(),
        Some(expect) => compose(expect, rest, Use::Once).ok()??,
    };
    let accounted_for = rest.iter().all(|o| {
        let harmless_delete = is_delete(o) && starts_absent(&sources);
        returned_before(o, victim) && (harmless_delete || sources.iter().any(|s| s.id == o.id))
    });
    if !accounted_for {
        return None;
    }
    let last = rest.iter().max_by_key(|o| (o.done, o.id))?;
    let held = match expect {
        Some(value) => format!("{key} had held {}", quote(value)),
        None => format!("{key} had been absent"),
    };
    Some(format!(
        "but {held} since {} completed at {}",
        write(last),
        ms(last.done?)
    ))
}

// ---------------------------------------------------------------------------------------------
// How a value may have come about.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Once,
    Repeatedly,
}

/// Composition was abandoned because the fragments are too ambiguous.
struct TooAmbiguous;

/// Finds writes that produce exactly `value`: optionally a put or swap, then appends. Real time is
/// not considered. The writes are returned in the order in which they contribute.
fn compose<'a>(
    value: &str,
    writes: &[&'a KvOperation],
    usage: Use,
) -> Result<Option<Vec<&'a KvOperation>>, TooAmbiguous> {
    let mut composer = Composer {
        writes,
        usage,
        steps_left: 10_000,
    };
    for w in writes {
        let written = match (&w.op, &w.ret) {
            (Op::Cas { .. }, Some(Reply::Swapped(false))) => continue,
            (Op::Put { value, .. } | Op::Cas { value, .. }, _) => value,
            _ => continue,
        };
        if let Some(rest) = value.strip_prefix(written.as_str()) {
            let mut sources = vec![*w];
            if rest.is_empty() || composer.append(rest, &mut sources)? {
                return Ok(Some(sources));
            }
        }
    }
    let mut sources = Vec::new();
    Ok(composer.append(value, &mut sources)?.then_some(sources))
}

struct Composer<'a, 'b> {
    writes: &'b [&'a KvOperation],
    usage: Use,
    steps_left: u32,
}

impl<'a> Composer<'a, '_> {
    /// Extends `sources` with one or more appends that together produce `rest`.
    fn append(
        &mut self,
        rest: &str,
        sources: &mut Vec<&'a KvOperation>,
    ) -> Result<bool, TooAmbiguous> {
        self.steps_left = self.steps_left.checked_sub(1).ok_or(TooAmbiguous)?;
        for w in self.writes {
            let Op::Append { value, .. } = &w.op else {
                continue;
            };
            let Some(after) = rest.strip_prefix(value.as_str()) else {
                continue;
            };
            let idle = value.is_empty() && !rest.is_empty();
            if idle || self.usage == Use::Once && sources.iter().any(|s| s.id == w.id) {
                continue;
            }
            sources.push(w);
            if after.is_empty() || self.append(after, sources)? {
                return Ok(true);
            }
            sources.pop();
        }
        Ok(false)
    }
}

fn starts_absent(sources: &[&KvOperation]) -> bool {
    sources
        .first()
        .is_none_or(|s| matches!(s.op, Op::Append { .. }))
}

// ---------------------------------------------------------------------------------------------
// Facts and phrases.

fn returned_before(a: &KvOperation, b: &KvOperation) -> bool {
    a.done.is_some_and(|done| done < b.call)
}

fn is_delete(o: &KvOperation) -> bool {
    matches!(o.op, Op::Delete { .. })
}

fn reply_fits(o: &KvOperation) -> bool {
    match (&o.op, &o.ret) {
        (_, None) => true,
        (Op::Get { .. }, Some(ret)) => matches!(ret, Reply::Value(_)),
        (Op::Cas { .. }, Some(ret)) => matches!(ret, Reply::Swapped(_)),
        (_, Some(ret)) => *ret == Reply::Done,
    }
}

/// What the client saw: `client 2 read k0 = "a" at 5.4-6.1 ms`.
fn outcome(o: &KvOperation) -> String {
    let Op::Cas { key, expect, value } = &o.op else {
        return format!("client {} {}", o.client, read(o));
    };
    let result = if o.ret == Some(Reply::Swapped(true)) {
        "succeeded"
    } else {
        "failed"
    };
    let (from, to) = (
        expect.as_deref().map_or("absent".into(), quote),
        quote(value),
    );
    format!(
        "client {}'s cas of {key} from {from} to {to} {result} at {}",
        o.client,
        span(o)
    )
}

fn read(o: &KvOperation) -> String {
    let (key, when) = (o.op.key(), span(o));
    match &o.ret {
        Some(Reply::Value(Some(value))) => format!("read {key} = {} at {when}", quote(value)),
        _ => format!("found {key} absent at {when}"),
    }
}

/// The operation as a noun: `client 1's put of "b"`.
fn write(o: &KvOperation) -> String {
    let what = match &o.op {
        Op::Get { .. } => "get".into(),
        Op::Put { value, .. } => format!("put of {}", quote(value)),
        Op::Append { value, .. } => format!("append of {}", quote(value)),
        Op::Delete { .. } => "delete".into(),
        Op::Cas { expect, value, .. } => {
            let from = expect.as_deref().map_or("absent".into(), quote);
            format!("cas from {from} to {}", quote(value))
        }
    };
    format!("client {}'s {what}", o.client)
}

fn quote(value: &str) -> String {
    const LIMIT: usize = 40;
    const SHOWN: usize = 18; // at either end
    let length = value.chars().count();
    if length <= LIMIT {
        return format!("{value:?}");
    }
    let head: String = value.chars().take(SHOWN).collect();
    let tail: String = value.chars().skip(length - SHOWN).collect();
    format!("{:?}", format!("{head}…{tail}"))
}

fn span(o: &KvOperation) -> String {
    match o.done {
        Some(done) => format!("{}-{}", millis(o.call), ms(done)),
        None => format!("issued at {}, never returned", ms(o.call)),
    }
}

fn ms(us: u64) -> String {
    format!("{} ms", millis(us))
}

/// Exact, without trailing zeros.
fn millis(us: u64) -> String {
    let text = format!("{}.{:03}", us / 1000, us % 1000);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}
