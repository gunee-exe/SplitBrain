//! Talking to the person (or pipe) at the other end.
use std::io::{ErrorKind, IsTerminal, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Prints to standard output. A reader that has seen enough (`| head`) is not an error.
pub fn say(text: &str) {
    if let Err(e) = std::io::stdout().write_all(text.as_bytes()) {
        let code = if e.kind() == ErrorKind::BrokenPipe {
            0
        } else {
            eprintln!("splitbrain: cannot write to standard output: {e}");
            2
        };
        std::process::exit(code);
    }
}

/// A status line that rewrites itself, on standard error and only if somebody is watching.
pub struct Status {
    last: Option<Mutex<Instant>>,
}

const INTERVAL: Duration = Duration::from_millis(100);

impl Status {
    pub fn new() -> Self {
        let watched = std::io::stderr().is_terminal();
        Status {
            last: watched.then(|| Mutex::new(Instant::now())),
        }
    }

    /// Shows the line unless another was shown a moment ago. Callable from any thread.
    pub fn show(&self, line: impl FnOnce() -> String) {
        // Whoever finds the lock taken has nothing to add to what is being printed.
        let Some(Ok(mut last)) = self.last.as_ref().map(Mutex::try_lock) else {
            return;
        };
        if last.elapsed() >= INTERVAL {
            *last = Instant::now();
            eprint!("\r\x1b[2K{}", line());
        }
    }
}

impl Drop for Status {
    fn drop(&mut self) {
        if self.last.is_some() {
            eprint!("\r\x1b[2K");
        }
    }
}

/// `72 s`, `41 min`, `3.2 h`, `12 days`.
pub fn simulated(us: u64) -> String {
    let s = us as f64 / 1e6;
    match s {
        _ if s < 120.0 => format!("{s:.1} s"),
        _ if s < 7_200.0 => format!("{:.0} min", s / 60.0),
        _ if s < 172_800.0 => format!("{:.1} h", s / 3_600.0),
        _ => format!("{:.0} days", s / 86_400.0),
    }
}
