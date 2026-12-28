//! The decision procedure: Wing and Gong's search with Lowe's memoisation.
//!
//! The search builds a linearization front to back. Only an operation that was called before the
//! earliest outstanding return can come next; the calls and returns still outstanding are kept in
//! a doubly linked list in time order, so those candidates are the calls before the first return,
//! and undoing a choice relinks its two entries in constant time. What remains to be done depends
//! only on *which* operations were linearized and on the state they led to, never on their order,
//! so every such configuration is explored once (Lowe, "Testing for linearizability", 2017; the
//! same design as Horn and Kroening's P-compositional checker and Porcupine).
//!
//! Operations that never returned are the expensive part, as nothing bounds when they happen. The
//! search ends when all *returned* operations are placed, and it is trimmed in three ways, none
//! of which can change the verdict:
//!
//! 1. **Pure operations go first.** If a returned operation is legal now and never changes the
//!    state, any linearization that has it later stays valid when it is moved here. So it is
//!    placed at once and no alternative is tried.
//! 2. **No idle unanswered operations.** Placing one that leaves the state as it is achieves
//!    nothing that leaving it for later (or never) does not.
//! 3. **Identical unanswered operations are taken in call order.** Swapping two of them in a
//!    linearization changes nothing, and the one called first can go wherever the other can.

use crate::{Model, Operation};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::BuildHasherDefault;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Indices into the history, in a legal order. Omits unanswered operations that need not have
    /// taken effect.
    Linearizable(Vec<usize>),
    NotLinearizable,
    OutOfBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub outcome: Outcome,
    /// Distinct configurations visited, never more than the budget.
    pub explored: u64,
}

/// Decides whether `history` is linearizable with respect to `model`, visiting at most `budget`
/// configurations.
pub fn check<M: Model>(model: &M, history: &[Operation<M::Op, M::Ret>], budget: u64) -> Search {
    Searcher::new(model, history).run(budget)
}

/// Index of an entry in the list of outstanding calls and returns.
type Entry = usize;

/// The sentinel that closes the list into a ring.
const HEAD: Entry = 0;

struct Links {
    prev: Vec<Entry>,
    next: Vec<Entry>,
}

impl Links {
    fn ring(len: usize) -> Links {
        Links {
            prev: (0..len).map(|i| (i + len - 1) % len).collect(),
            next: (0..len).map(|i| (i + 1) % len).collect(),
        }
    }

    fn unlink(&mut self, e: Entry) {
        let (prev, next) = (self.prev[e], self.next[e]);
        self.next[prev] = next;
        self.prev[next] = prev;
    }

    /// Undoes `unlink(e)`, provided that everything unlinked since has been relinked.
    fn relink(&mut self, e: Entry) {
        let (prev, next) = (self.prev[e], self.next[e]);
        self.next[prev] = e;
        self.prev[next] = e;
    }
}

/// An operation that returned, with its two list entries. Entries are numbered in time order.
struct Returned {
    op: usize,
    call: Entry,
    ret: Entry,
    pure: bool,
}

impl Returned {
    fn choice(&self, alternatives: Cursor) -> Choice {
        Choice {
            op: self.op,
            entries: Some((self.call, self.ret)),
            alternatives,
        }
    }
}

/// An operation that never returned.
struct Unanswered {
    op: usize,
    /// It may be placed once every return numbered below this has been.
    after: Entry,
    /// The previous unanswered operation that is identical to this one.
    twin: Option<usize>,
}

/// Where to look for the next operation to place.
#[derive(Clone, Copy)]
enum Cursor {
    /// Any pure operation, else the first returned one.
    Start,
    /// Returned operations from this entry on, then unanswered ones.
    Returned(Entry),
    /// Unanswered operations from this position on.
    Unanswered(usize),
    /// Nothing else is worth trying.
    Exhausted,
}

/// An operation to place next, and where to look if that turns out wrong.
struct Choice {
    op: usize,
    /// Its call and return, if it returned.
    entries: Option<(Entry, Entry)>,
    alternatives: Cursor,
}

/// Which operations have been placed, one bit each.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Placed(Box<[u64]>);

impl Placed {
    fn flip(&mut self, op: usize) {
        self.0[op / 64] ^= 1 << (op % 64);
    }
    fn contains(&self, op: usize) -> bool {
        self.0[op / 64] >> (op % 64) & 1 == 1
    }
}

/// Only ever asked for membership; hashed with fixed keys, so runs are reproducible.
type Visited<S> = HashSet<(Placed, S), BuildHasherDefault<DefaultHasher>>;

struct Searcher<'a, M: Model> {
    model: &'a M,
    history: &'a [Operation<M::Op, M::Ret>],
    links: Links,
    returned: Vec<Returned>,
    /// For each entry that is a call, the position in `returned`.
    calls: Vec<Option<usize>>,
    /// In call order.
    unanswered: Vec<Unanswered>,
}

impl<'a, M: Model> Searcher<'a, M> {
    fn new(model: &'a M, history: &'a [Operation<M::Op, M::Ret>]) -> Self {
        // (time, is it a return, operation): at equal times calls come first, so that operations
        // whose intervals touch overlap.
        let mut events = Vec::with_capacity(2 * history.len());
        for (i, op) in history.iter().enumerate() {
            events.push((op.call, false, i));
            if let Some(done) = op.done {
                events.push((done.max(op.call), true, i));
            }
        }
        events.sort_unstable();

        let mut returned: Vec<Returned> = Vec::with_capacity(history.len());
        let mut unanswered: Vec<Unanswered> = Vec::new();
        let mut calls = vec![None]; // the sentinel
        let mut position = vec![0; history.len()]; // operation -> index in `returned`
        for (_, is_return, i) in events {
            let entry = calls.len();
            let Operation { op, ret, done, .. } = &history[i];
            if is_return {
                returned[position[i]].ret = entry;
                calls.push(None);
            } else if done.is_some() {
                position[i] = returned.len();
                calls.push(Some(returned.len()));
                let pure = model.is_pure(op, ret.as_ref());
                returned.push(Returned {
                    op: i,
                    call: entry,
                    ret: entry,
                    pure,
                });
            } else {
                let twin = unanswered.iter().rposition(|u| {
                    let other = &history[u.op];
                    other.op == *op && other.ret == *ret
                });
                unanswered.push(Unanswered {
                    op: i,
                    after: entry,
                    twin,
                });
            }
        }
        Searcher {
            model,
            history,
            links: Links::ring(calls.len()),
            returned,
            calls,
            unanswered,
        }
    }

    fn run(mut self, budget: u64) -> Search {
        let mut explored = 0;
        let mut visited: Visited<M::State> = HashSet::default();
        let mut placed = Placed(vec![0; self.history.len().div_ceil(64)].into());
        let mut state = self.model.init();
        // Every placed operation, with the state before it.
        let mut path: Vec<(Choice, M::State)> = Vec::with_capacity(self.history.len());
        let mut cursor = Cursor::Start;

        let outcome = loop {
            if self.links.next[HEAD] == HEAD {
                break Outcome::Linearizable(path.iter().map(|(c, _)| c.op).collect());
            }
            let Some((choice, next)) = self.candidate(cursor, &state, &placed) else {
                let Some((choice, before)) = path.pop() else {
                    break Outcome::NotLinearizable;
                };
                if let Some((call, ret)) = choice.entries {
                    self.links.relink(ret);
                    self.links.relink(call);
                }
                placed.flip(choice.op);
                state = before;
                cursor = choice.alternatives;
                continue;
            };
            if explored == budget {
                break Outcome::OutOfBudget;
            }
            placed.flip(choice.op);
            if visited.insert((placed.clone(), next.clone())) {
                explored += 1;
                if let Some((call, ret)) = choice.entries {
                    self.links.unlink(call);
                    self.links.unlink(ret);
                }
                path.push((choice, std::mem::replace(&mut state, next)));
                cursor = Cursor::Start;
            } else {
                placed.flip(choice.op);
                cursor = choice.alternatives;
            }
        };
        Search { outcome, explored }
    }

    /// The next operation worth placing in `state`, and the state it leads to.
    fn candidate(
        &self,
        cursor: Cursor,
        state: &M::State,
        placed: &Placed,
    ) -> Option<(Choice, M::State)> {
        let first = match cursor {
            Cursor::Start => {
                for r in self.callable(self.links.next[HEAD]).filter(|r| r.pure) {
                    if let Some(next) = self.step(state, r.op) {
                        return Some((r.choice(Cursor::Exhausted), next));
                    }
                }
                Some(self.links.next[HEAD])
            }
            Cursor::Returned(entry) => Some(entry),
            Cursor::Unanswered(_) => None,
            Cursor::Exhausted => return None,
        };
        if let Some(entry) = first {
            for r in self.callable(entry).filter(|r| !r.pure) {
                if let Some(next) = self.step(state, r.op) {
                    let rest = Cursor::Returned(self.links.next[r.call]);
                    return Some((r.choice(rest), next));
                }
            }
        }
        let from = if let Cursor::Unanswered(from) = cursor {
            from
        } else {
            0
        };
        let first_return = self.first_return();
        for (i, u) in self.unanswered.iter().enumerate().skip(from) {
            if u.after > first_return {
                break;
            }
            let twin_waits = u
                .twin
                .is_some_and(|t| !placed.contains(self.unanswered[t].op));
            if twin_waits || placed.contains(u.op) {
                continue;
            }
            if let Some(next) = self.step(state, u.op).filter(|next| next != state) {
                let alternatives = Cursor::Unanswered(i + 1);
                return Some((
                    Choice {
                        op: u.op,
                        entries: None,
                        alternatives,
                    },
                    next,
                ));
            }
        }
        None
    }

    fn step(&self, state: &M::State, op: usize) -> Option<M::State> {
        let Operation { op, ret, .. } = &self.history[op];
        self.model.step(state, op, ret.as_ref())
    }

    /// Returned operations called before the first outstanding return, from list entry `from` on.
    fn callable(&self, from: Entry) -> impl Iterator<Item = &Returned> {
        let mut entry = from;
        std::iter::from_fn(move || {
            let r = &self.returned[self.calls[entry]?];
            entry = self.links.next[entry];
            Some(r)
        })
    }

    fn first_return(&self) -> Entry {
        self.callable(self.links.next[HEAD])
            .last()
            .map_or(HEAD, |r| self.links.next[r.call])
    }
}
