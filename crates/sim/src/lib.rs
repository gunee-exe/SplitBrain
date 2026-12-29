//! Deterministic cluster simulator.
//!
//! [`run`] executes a [`Scenario`] in virtual time: real replicas (the code the server runs)
//! on a simulated network, simulated disks and simulated clocks, used by simulated clients
//! and hurt by scheduled faults. The same scenario always produces the same [`Report`], on
//! every platform. Safety is checked at every step and the client history at the end.
//!
//! - [`Scenario::generate`] draws a random scenario from a seed.
//! - `world` is the event loop; `net`, `disk`, `node` and `client` are its inhabitants.
//! - `invariants` holds Raft's safety properties, stated independently of the implementation.
//! - `dice` explains why removing a fault leaves the rest of a run alone.
mod client;
mod dice;
mod disk;
mod generate;
mod invariants;
mod net;
mod node;
mod queue;
mod recorder;
mod report;
mod scenario;
mod trace;
mod world;

pub use disk::SimDisk;
pub use generate::Profile;
pub use report::{HistoryOp, Probes, Report, Rule, Stats, Violation};
pub use scenario::{
    DiskCfg, Fault, FaultKind, InvalidScenario, Net, Scenario, DEFAULT_MAX_BATCH, MAX_NODES,
};
pub use trace::{DropReason, EntryLabel, LogDelta, NodeTrace, TraceEvent, TraceKind};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunOpts {
    /// Record [`Report::trace`]. Slower, but changes nothing else.
    pub trace: bool,
    /// Return at the first violation instead of playing the scenario to its end.
    pub stop_on_violation: bool,
}

/// Runs a scenario to completion.
///
/// # Panics
/// If the scenario names an unknown bug, see [`Scenario::validate`]. Parsed scenarios never do.
pub fn run(scenario: &Scenario, opts: &RunOpts) -> Report {
    world::World::new(scenario, opts).run()
}
