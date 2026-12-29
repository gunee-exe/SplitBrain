//! The event queue: virtual time, ordered by `(time, insertion order)`.
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Virtual microseconds since the start of the run.
pub type Micros = u64;

struct Scheduled<E> {
    at: Micros,
    seq: u64,
    event: E,
}

impl<E> Scheduled<E> {
    fn key(&self) -> (Micros, u64) {
        (self.at, self.seq)
    }
}

// Reversed, because `BinaryHeap` is a max-heap and the earliest event must surface first.
impl<E> Ord for Scheduled<E> {
    fn cmp(&self, other: &Self) -> Ordering {
        other.key().cmp(&self.key())
    }
}
impl<E> PartialOrd for Scheduled<E> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<E> PartialEq for Scheduled<E> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl<E> Eq for Scheduled<E> {}

pub struct EventQueue<E> {
    heap: BinaryHeap<Scheduled<E>>,
    next_seq: u64,
    now: Micros,
}

impl<E> EventQueue<E> {
    pub fn new() -> Self {
        EventQueue {
            heap: BinaryHeap::with_capacity(256),
            next_seq: 0,
            now: 0,
        }
    }

    pub fn now(&self) -> Micros {
        self.now
    }

    /// Schedules `event` at absolute time `at`, or now if that is already past.
    pub fn at(&mut self, at: Micros, event: E) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.heap.push(Scheduled {
            at: at.max(self.now),
            seq,
            event,
        });
    }

    pub fn after(&mut self, delay: Micros, event: E) {
        self.at(self.now + delay, event);
    }

    /// Pops the next event and advances the clock to it.
    pub fn pop(&mut self) -> Option<E> {
        let next = self.heap.pop()?;
        self.now = next.at;
        Some(next.event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_time_then_insertion() {
        let mut q = EventQueue::new();
        q.at(20, 'c');
        q.at(10, 'a');
        q.at(20, 'd');
        q.at(10, 'b');
        let mut order = String::new();
        while let Some(e) = q.pop() {
            order.push(e);
        }
        assert_eq!(order, "abcd");
        assert_eq!(q.now(), 20);
    }

    #[test]
    fn time_never_runs_backwards() {
        let mut q = EventQueue::new();
        q.at(50, 1);
        q.pop();
        q.at(10, 2);
        q.after(5, 3);
        assert_eq!((q.pop(), q.now()), (Some(2), 50));
        assert_eq!((q.pop(), q.now()), (Some(3), 55));
        assert_eq!(q.pop(), None);
    }
}
