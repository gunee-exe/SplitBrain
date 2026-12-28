//! A model equivalent to [`KvModel`](crate::KvModel) for one given history, with far fewer states.
//!
//! The replies in a history only ever compare the value with a known, finite set of strings: what
//! the gets returned and what the swaps expected. Call these the *observed* strings. A value that
//! is not a prefix of any of them fails every comparison, and so does anything appended to it.
//! No future reply can tell two such values apart, so they are merged into one state,
//! [`State::Unobservable`]. The merge is exact, not a heuristic.
//!
//! This matters because the search is exponential in unanswered operations only as long as they
//! lead to different states. Appending ten fragments in the wrong order now gives one state, not
//! 10!, and writes that nobody can have seen all become the same operation.

use crate::{Model, Operation};
use sb_kv as kv;
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Absent,
    /// The first `len` bytes of `observed[word]`, the first observed string that starts that way.
    Prefix {
        word: usize,
        len: usize,
    },
    Unobservable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op<'a> {
    Get,
    /// Put or delete.
    Set(State),
    Append(&'a str),
    Cas {
        expect: State,
        new: State,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ret {
    Value(State),
    Done,
    Swapped(bool),
}

pub struct Compact<'a> {
    /// Sorted and free of duplicates, so strings with a common prefix are neighbours.
    observed: Vec<&'a str>,
}

impl<'a> Compact<'a> {
    /// Translates the history of a single key. The model is also valid for any part of it.
    pub fn compile(
        history: &[&'a Operation<kv::Op, kv::Reply>],
    ) -> (Self, Vec<Operation<Op<'a>, Ret>>) {
        let mut observed: Vec<&str> = history
            .iter()
            .flat_map(|o| {
                let expected = match &o.op {
                    kv::Op::Cas { expect, .. } => expect.as_deref(),
                    _ => None,
                };
                let returned = match &o.ret {
                    Some(kv::Reply::Value(value)) => value.as_deref(),
                    _ => None,
                };
                expected.into_iter().chain(returned)
            })
            .collect();
        observed.sort_unstable();
        observed.dedup();
        let model = Compact { observed };
        let ops = history.iter().map(|o| model.translate(o)).collect();
        (model, ops)
    }

    fn translate(&self, o: &'a Operation<kv::Op, kv::Reply>) -> Operation<Op<'a>, Ret> {
        let op = match &o.op {
            kv::Op::Get { .. } => Op::Get,
            kv::Op::Put { value, .. } => Op::Set(self.state(Some(value))),
            kv::Op::Delete { .. } => Op::Set(State::Absent),
            // Only worth recognising where the search profits from identical operations.
            kv::Op::Append { value, .. }
                if o.done.is_none()
                    && !self.observed.iter().any(|w| w.contains(value.as_str())) =>
            {
                Op::Set(State::Unobservable)
            }
            kv::Op::Append { value, .. } => Op::Append(value),
            kv::Op::Cas { expect, value, .. } => Op::Cas {
                expect: self.state(expect.as_deref()),
                new: self.state(Some(value)),
            },
        };
        let ret = o.ret.as_ref().map(|ret| match ret {
            kv::Reply::Value(value) => Ret::Value(self.state(value.as_deref())),
            kv::Reply::Done => Ret::Done,
            kv::Reply::Swapped(swapped) => Ret::Swapped(*swapped),
        });
        Operation {
            id: o.id,
            client: o.client,
            op,
            ret,
            call: o.call,
            done: o.done,
        }
    }

    fn state(&self, value: Option<&str>) -> State {
        value.map_or(State::Absent, |value| self.concat(0, 0, value))
    }

    /// The state for the first `len` bytes of `observed[word]` followed by `suffix`.
    fn concat(&self, word: usize, len: usize, suffix: &str) -> State {
        let Some(first) = self.observed.get(word) else {
            return State::Unobservable;
        };
        let (prefix, suffix) = (&first.as_bytes()[..len], suffix.as_bytes());
        let split = |w: &'a str| w.as_bytes().split_at(len.min(w.len()));

        // Whatever starts with the result also starts with `prefix`, so it sorts after `first`.
        let word = word
            + self.observed[word..].partition_point(|w| {
                let (head, tail) = split(w);
                head.cmp(prefix).then_with(|| tail.cmp(suffix)) == Ordering::Less
            });
        match self.observed.get(word).map(|w| split(w)) {
            Some((head, tail)) if head == prefix && tail.starts_with(suffix) => State::Prefix {
                word,
                len: len + suffix.len(),
            },
            _ => State::Unobservable,
        }
    }
}

impl<'a> Model for Compact<'a> {
    type State = State;
    type Op = Op<'a>;
    type Ret = Ret;

    fn init(&self) -> State {
        State::Absent
    }

    fn step(&self, state: &State, op: &Op<'a>, ret: Option<&Ret>) -> Option<State> {
        let (next, reply) = match *op {
            Op::Get => (*state, Ret::Value(*state)),
            Op::Set(new) => (new, Ret::Done),
            Op::Append(suffix) => {
                let next = match *state {
                    State::Absent => self.concat(0, 0, suffix),
                    State::Prefix { word, len } => self.concat(word, len, suffix),
                    State::Unobservable => State::Unobservable,
                };
                (next, Ret::Done)
            }
            Op::Cas { expect, new } if *state == expect => (new, Ret::Swapped(true)),
            Op::Cas { .. } => (*state, Ret::Swapped(false)),
        };
        ret.is_none_or(|ret| *ret == reply).then_some(next)
    }

    fn is_pure(&self, op: &Op<'a>, ret: Option<&Ret>) -> bool {
        matches!(
            (op, ret),
            (Op::Get, _) | (Op::Cas { .. }, Some(Ret::Swapped(false)))
        )
    }
}
