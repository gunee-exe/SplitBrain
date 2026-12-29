//! Searching seeds for a run that breaks a rule.
use sb_raft::BugSet;
use sb_sim::{run, Profile, Report, RunOpts, Scenario, Violation};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Seeds a worker claims at a time: enough to keep the shared counter cool, few enough that
/// little work is wasted once somebody finds a failure.
const BATCH: u64 = 16;

/// How exploration runs scenarios. Nobody looks at the trace of a run that found nothing.
pub(crate) const QUICK: RunOpts = RunOpts {
    trace: false,
    stop_on_violation: true,
};

/// What to search. The seeds are `from, from + 1, …`, `count` of them (fewer if u64 runs out).
#[derive(Clone, Copy, Debug)]
pub struct Hunt {
    pub bugs: BugSet,
    pub from: u64,
    pub count: u64,
    /// With 1, no thread is spawned; that is the only choice in a browser.
    pub threads: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub scenario: Scenario,
    pub violation: Violation,
}

/// Work done, counted up to and including the failing seed. Threads also start on seeds
/// beyond it, but leaving those out makes the numbers a function of the search alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HuntStats {
    pub runs: u64,
    pub events: u64,
    pub simulated_us: u64,
    /// Runs whose history was too tangled for the linearizability checker's budget. They are
    /// neither good nor bad.
    pub unverified: u64,
}

impl HuntStats {
    fn count(&mut self, report: &Report) {
        self.add(HuntStats {
            runs: 1,
            events: report.stats.events,
            simulated_us: report.stats.end_us,
            unverified: report.stats.lin_unknown,
        });
    }

    fn add(&mut self, other: HuntStats) {
        self.runs += other.runs;
        self.events += other.events;
        self.simulated_us += other.simulated_us;
        self.unverified += other.unverified;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HuntOutcome {
    /// The failure with the lowest seed in the range, whatever the number of threads.
    pub found: Option<Found>,
    pub stats: HuntStats,
}

/// One worker's result for the batch that starts `offset` seeds into the range.
struct Batch {
    offset: u64,
    found: Option<Found>,
    stats: HuntStats,
}

/// Runs scenarios until one fails or the range is exhausted. `progress` is told the number of
/// finished runs from time to time, from whichever thread happens to finish them.
pub fn hunt(hunt: &Hunt, progress: impl Fn(u64) + Sync) -> HuntOutcome {
    // The range may include u64::MAX, so work with offsets instead of an exclusive end.
    let count = hunt.count.min((u64::MAX - hunt.from).saturating_add(1));
    let next = AtomicU64::new(0);
    let finished = AtomicU64::new(0);
    // Batches at or beyond this offset cannot contain the lowest failure any more.
    let limit = AtomicU64::new(count);
    let batches = Mutex::new(Vec::new());
    let profile = Profile::for_bugs(hunt.bugs);

    let work = || loop {
        let offset = next.fetch_add(BATCH, Ordering::Relaxed);
        if offset >= limit.load(Ordering::Relaxed) {
            return;
        }
        let batch = run_batch(hunt, &profile, offset, BATCH.min(count - offset));
        if batch.found.is_some() {
            limit.fetch_min(offset, Ordering::Relaxed);
        }
        let runs = batch.stats.runs;
        progress(finished.fetch_add(runs, Ordering::Relaxed) + runs);
        batches.lock().expect("no worker panics").push(batch);
    };
    if hunt.threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..hunt.threads {
                scope.spawn(work);
            }
        });
    }
    first_failure(batches.into_inner().expect("no worker panics"))
}

fn run_batch(hunt: &Hunt, profile: &Profile, offset: u64, count: u64) -> Batch {
    let mut stats = HuntStats::default();
    let mut found = None;
    for i in 0..count {
        let seed = hunt.from + offset + i;
        let scenario = Scenario::generate_from(seed, hunt.bugs, profile);
        // Panics of simulated nodes are findings. One that gets here is the simulator's own,
        // and the seed is what it takes to look into it.
        let report = catch_unwind(AssertUnwindSafe(|| run(&scenario, &QUICK)))
            .unwrap_or_else(|_| panic!("the simulator itself panicked on seed {seed}"));
        stats.count(&report);
        if let Some(violation) = report.violation {
            found = Some(Found {
                scenario,
                violation,
            });
            break;
        }
    }
    Batch {
        offset,
        found,
        stats,
    }
}

/// Every batch before the first failing one is complete, because workers claim them in order
/// and finish what they claimed.
fn first_failure(mut batches: Vec<Batch>) -> HuntOutcome {
    batches.sort_unstable_by_key(|b| b.offset);
    let mut stats = HuntStats::default();
    for batch in batches {
        stats.add(batch.stats);
        if batch.found.is_some() {
            return HuntOutcome {
                found: batch.found,
                stats,
            };
        }
    }
    HuntOutcome { found: None, stats }
}
