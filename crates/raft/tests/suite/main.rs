//! Everything is tested through the public API, the way a host uses it.
//!
//! * `support`: an in-memory cluster with disks, a wire and a safety checker
//! * the scenario modules: scripted situations from the Raft paper and dissertation
//! * `chaos`: the same cluster under seeded random faults
mod bugs;
mod chaos;
mod election;
mod membership;
mod reads;
mod ready;
mod replication;
mod snapshot;
mod support;
