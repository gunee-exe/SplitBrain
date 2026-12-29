//! Injecting faults, healing them, and the quiet period in which the cluster must recover.
use super::{Event, FaultState, Phase, World, OPERATOR};
use crate::disk::SimDisk;
use crate::invariants::Finding;
use crate::node::{Power, Work};
use crate::queue::Micros;
use crate::report::Rule;
use crate::scenario::FaultKind;
use crate::trace::TraceKind;
use sb_raft::NodeId;
use sb_replica::{Input, Replica};

/// Operators poll at this interval until their membership change is accepted.
const OPERATOR_INTERVAL: Micros = 25_000;
const CONVERGENCE_CHECK_INTERVAL: Micros = 10_000;
/// A healed cluster may take as long as it needs, provided that it gets somewhere: a node with a
/// long backlog, a slow disk and tiny messages is not stuck. This is fifteen to thirty election
/// timeouts without a single entry applied anywhere.
const STALL_LIMIT: Micros = 3_000_000;
/// Elections that never end apply a no-op each and would pass for progress.
const QUIET_LIMIT: Micros = 30_000_000;

impl World<'_> {
    pub(super) fn start_fault(&mut self, i: usize) {
        if self.faults[i] != FaultState::Pending {
            return;
        }
        self.faults[i] = FaultState::Active;
        self.announce(i, true);
        let fault = &self.scenario.faults[i];
        match &fault.kind {
            FaultKind::Crash { node } => self.crash((*node).into(), fault.at_us),
            FaultKind::Partition { group } => self.net.set_partition(group, true),
            FaultKind::CutLink { from, to } => self.net.set_cut(*from, *to, true),
            FaultKind::Pause { node } => self.node((*node).into()).pauses += 1,
            FaultKind::ClockRate { node, .. } => self.adjust_clock(*node),
            FaultKind::Slow { node, extra_us } => self.net.set_slow(*node, *extra_us, true),
            FaultKind::AddNode { node } => {
                self.provision((*node).into());
                self.queue.after(0, Event::OperatorTry(i));
            }
            FaultKind::RemoveNode { .. } => self.queue.after(0, Event::OperatorTry(i)),
        }
    }

    pub(super) fn end_fault(&mut self, i: usize) {
        if self.faults[i] != FaultState::Active {
            return;
        }
        self.faults[i] = FaultState::Over;
        self.announce(i, false);
        match &self.scenario.faults[i].kind {
            FaultKind::Crash { node } => {
                let id = NodeId::from(*node);
                self.node(id).crashes -= 1;
                if self.node(id).crashes == 0 {
                    self.boot(id);
                }
            }
            FaultKind::Partition { group } => self.net.set_partition(group, false),
            FaultKind::CutLink { from, to } => self.net.set_cut(*from, *to, false),
            FaultKind::Pause { node } => {
                self.node((*node).into()).pauses -= 1;
                self.resume((*node).into());
            }
            FaultKind::ClockRate { node, .. } => self.adjust_clock(*node),
            FaultKind::Slow { node, extra_us } => self.net.set_slow(*node, *extra_us, false),
            FaultKind::AddNode { .. } | FaultKind::RemoveNode { .. } => {}
        }
        self.settle_early();
    }

    fn announce(&mut self, i: usize, on: bool) {
        let now = self.queue.now();
        self.rec.mix([now, i as u64, u64::from(on)]);
        self.rec.trace(now, || TraceKind::Fault { i, on });
    }

    /// Of several active clock faults on one node, the last in the scenario wins.
    fn adjust_clock(&mut self, node: u8) {
        let active = self.scenario.faults.iter().zip(&self.faults).rev();
        let rate = active
            .filter(|(_, state)| **state == FaultState::Active)
            .find_map(|(fault, _)| match fault.kind {
                FaultKind::ClockRate { node: n, permille } if n == node => Some(permille),
                _ => None,
            });
        self.node(node.into()).permille = rate.unwrap_or(1000);
    }

    /// Racks a spare machine the first time somebody wants to add it.
    fn provision(&mut self, id: NodeId) {
        let node = self.node(id);
        if matches!(node.power, Power::Unborn) {
            node.power = Power::Off(SimDisk::new());
            if node.crashes == 0 {
                self.boot(id);
            }
        }
    }

    // ---- membership changes ----

    /// The operator does not know who leads, so everybody is asked.
    pub(super) fn on_operator_try(&mut self, i: usize) {
        for id in 1..=self.nodes.len() as NodeId {
            if self.faults[i] == FaultState::Active && self.node(id).is_up() {
                self.offer(id, Work::Reconfigure { fault: i });
            }
        }
        if self.faults[i] == FaultState::Active {
            self.queue.after(OPERATOR_INTERVAL, Event::OperatorTry(i));
        }
    }

    /// The change requested by fault `i`, relative to what `id` believes the cluster is.
    pub(super) fn reconfiguration(&mut self, id: NodeId, i: usize) -> Option<Input> {
        let replica = self.nodes[id as usize - 1].replica()?;
        if self.faults[i] != FaultState::Active || !replica.is_leader() {
            return None;
        }
        let mut voters = replica.raft().membership().clone();
        let changes = match self.scenario.faults[i].kind {
            FaultKind::AddNode { node } => voters.voters.insert(node.into()),
            FaultKind::RemoveNode { node } => voters.voters.remove(&node.into()),
            _ => false,
        };
        let req = OPERATOR | i as u64;
        changes.then_some(Input::Reconfig { req, voters })
    }

    // ---- the quiet period ----

    /// Starts looking for the end once there is nothing left to wait for.
    pub(super) fn settle_early(&mut self) {
        let is_over = |f: &FaultState| *f == FaultState::Over;
        if self.phase == Phase::Turbulent
            && self.clients.iter().all(|c| c.is_finished())
            && self.faults.iter().all(is_over)
        {
            self.phase = Phase::Idle;
            self.queue.after(0, Event::ConvergenceCheck);
        }
    }

    /// Heals everything and stops new load. Unanswered operations keep being retried.
    pub(super) fn enter_quiet_period(&mut self) {
        if self.phase == Phase::Turbulent {
            self.queue.after(0, Event::ConvergenceCheck);
        }
        self.phase = Phase::Quiet {
            since: self.queue.now(),
        };
        self.net.calm();
        for i in 0..self.faults.len() {
            if self.faults[i] == FaultState::Pending {
                self.faults[i] = FaultState::Over;
            }
            self.end_fault(i);
        }
    }

    pub(super) fn on_convergence_check(&mut self) {
        let now = self.queue.now();
        let applied = self.nodes.iter().filter_map(|n| n.replica());
        let applied = applied.map(|r| r.applied()).sum();
        if applied != self.progress.0 {
            self.progress = (applied, now);
        }
        let obstacle = self.obstacle_to_convergence();
        let out_of_time = match self.phase {
            Phase::Quiet { since } => {
                now >= since + QUIET_LIMIT || now >= since.max(self.progress.1) + STALL_LIMIT
            }
            _ => false,
        };
        if obstacle.is_some() && !out_of_time {
            self.queue
                .after(CONVERGENCE_CHECK_INTERVAL, Event::ConvergenceCheck);
            return;
        }
        self.phase = Phase::Finished;
        self.compare_final_states();
        // Several bugs legitimately wedge the cluster. The interesting question about them is
        // whether they break safety, so only a correct cluster is held to liveness.
        if let (Some((detail, nodes)), true) = (obstacle, self.bugs.is_empty()) {
            let finding = Finding {
                rule: Rule::Liveness,
                detail: format!("{detail} long after all faults healed"),
                nodes,
            };
            self.rec.check(now, Err(finding));
        }
    }

    /// What still separates the cluster from having a leader, identical logs, everything
    /// applied and every client answered.
    fn obstacle_to_convergence(&self) -> Option<(String, Vec<NodeId>)> {
        let leaders = self.nodes.iter().filter_map(|n| n.settled_leader());
        let Some(leader) = leaders.map(|r| r.raft()).max_by_key(|r| r.term()) else {
            return Some(("there is no leader".to_owned(), Vec::new()));
        };
        let end = leader.last_index();
        for &id in &leader.membership().voters {
            let caught_up = self.find_node(id).is_some_and(|node| {
                let at_end = |r: &Replica<_>| r.applied() == end && r.raft().last_index() == end;
                node.syncing.is_none() && node.replica().is_some_and(at_end)
            });
            if !caught_up {
                return Some((format!("node {id} has not caught up"), vec![id]));
            }
        }
        let waiting = self.clients.iter().find(|c| c.in_flight.is_some())?;
        Some((format!("client {} has no answer", waiting.id), Vec::new()))
    }
}
