//! Lines on stderr.
use sb_raft::NodeId;
use std::fmt::Display;
use std::io::Write;
use std::time::Instant;

#[derive(Clone, Copy)]
pub struct Log {
    id: NodeId,
    start: Instant,
}

impl Log {
    pub fn new(id: NodeId) -> Log {
        Log {
            id,
            start: Instant::now(),
        }
    }

    pub fn line(&self, text: impl Display) {
        let at = self.start.elapsed().as_secs_f64();
        // Unlike `eprintln!`, survives that nobody is reading any more.
        let _ = writeln!(std::io::stderr(), "[{at:10.3}s server {}] {text}", self.id);
    }
}
