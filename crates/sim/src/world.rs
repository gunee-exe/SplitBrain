//! The event loop that ties nodes, network, clients and faults together.
//!
//! This file runs processes and carries messages. The submodules hold what happens to the
//! cluster ([`faults`]), who uses it ([`workload`]) and who watches it ([`observe`]).
mod faults;
mod observe;
mod workload;

use crate::client::Client;
use crate::dice::{Dice, Purpose};
use crate::disk::{PowerLoss, SimDisk};
use crate::invariants::Finding;
use crate::net::{Addr, Network};
use crate::node::{Node, Power, Work, TICK};
use crate::queue::{EventQueue, Micros};
use crate::recorder::{message_fingerprint, Recorder};
use crate::report::{Report, Rule};
use crate::scenario::{Scenario, MAX_NODES};
use crate::trace::{describe, DropReason, TraceKind};
use crate::RunOpts;
use sb_kv::Command;
use sb_raft::{BugSet, Membership, Message, NodeId};
use sb_replica::{ClientResult, Input, Output, Replica, ReplicaConfig};
use sb_storage::{Disk, Wal};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Crashes that hit only the process: the page cache survives, durable or not.
const KILL_PERCENT: u32 = 25;
const RECOVERY_INTERRUPTED_PERCENT: u32 = 25;

/// Request ids with this bit belong to operators, the rest is the fault index.
const OPERATOR: u64 = 1 << 63;

enum Event {
    Tick {
        node: NodeId,
        life: u32,
    },
    SyncDone {
        node: NodeId,
        life: u32,
    },
    Deliver(Box<Packet>),
    FaultStart(usize),
    FaultEnd(usize),
    OperatorTry(usize),
    ClientNext(usize),
    /// The client gave up waiting for an answer to `attempt`.
    ClientTimeout {
        client: usize,
        attempt: u32,
    },
    /// The client was turned away and has backed off long enough.
    ClientRetry {
        client: usize,
        attempt: u32,
    },
    Horizon,
    ConvergenceCheck,
}

#[derive(Clone)]
struct Packet {
    id: u64,
    from: Addr,
    to: Addr,
    body: Body,
}

#[derive(Clone)]
enum Body {
    Raft(Message),
    Request { req: u64, cmd: Command },
    Response { req: u64, result: ClientResult },
}

/// Lifecycle of a fault.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FaultState {
    Pending,
    Active,
    Over,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Turbulent,
    /// Clients and faults are done early. The run ends as soon as the cluster has converged.
    /// Nothing is made easier for it yet: as long as this phase only ever cuts a run short,
    /// removing the last fault cannot change what happened before it.
    Idle,
    /// Everything has healed and the cluster is expected to converge.
    Quiet {
        since: Micros,
    },
    Finished,
}

pub(crate) struct World<'a> {
    scenario: &'a Scenario,
    bugs: BugSet,
    stop_on_violation: bool,
    queue: EventQueue<Event>,
    /// `nodes[i]` has id `i + 1`.
    nodes: Vec<Node>,
    net: Network,
    clients: Vec<Client>,
    faults: Vec<FaultState>,
    keys: Vec<String>,
    phase: Phase,
    /// Entries applied by all nodes together when last checked, and when that last changed.
    progress: (u64, Micros),
    next_packet: u64,
    rec: Recorder,
}

impl<'a> World<'a> {
    /// # Panics
    /// If the scenario names unknown bugs. Anything parsed from JSON has been validated.
    pub fn new(scenario: &'a Scenario, opts: &RunOpts) -> Self {
        let bugs = scenario.bug_set().unwrap_or_else(|e| panic!("{e}"));
        let seed = scenario.seed;
        let client = |id| {
            Client::new(
                seed,
                id,
                scenario.ops_per_client,
                scenario.keys,
                scenario.nodes,
            )
        };
        let mut world = World {
            scenario,
            bugs,
            stop_on_violation: opts.stop_on_violation,
            queue: EventQueue::new(),
            nodes: (1..=MAX_NODES)
                .map(|id| Node::new(id.into(), id <= scenario.nodes))
                .collect(),
            net: Network::new(scenario.net, seed, scenario.clients),
            clients: (1..=scenario.clients.into()).map(client).collect(),
            faults: vec![FaultState::Pending; scenario.faults.len()],
            keys: (0..scenario.keys).map(|k| format!("k{k}")).collect(),
            phase: Phase::Turbulent,
            progress: (0, 0),
            next_packet: 1,
            rec: Recorder::new(opts.trace),
        };
        world.start();
        world
    }

    fn start(&mut self) {
        for node in 1..=self.scenario.nodes {
            self.boot(node.into());
        }
        for (i, fault) in self.scenario.faults.iter().enumerate() {
            if self.scenario.is_effective(fault) {
                self.queue.at(fault.at_us, Event::FaultStart(i));
                self.queue
                    .at(fault.at_us.saturating_add(fault.dur_us), Event::FaultEnd(i));
            } else {
                self.faults[i] = FaultState::Over;
            }
        }
        for client in 0..self.clients.len() {
            self.queue
                .at(self.clients[client].think_time(), Event::ClientNext(client));
        }
        self.queue.at(self.scenario.horizon_us(), Event::Horizon);
    }

    pub fn run(mut self) -> Report {
        while self.phase != Phase::Finished && !(self.stop_on_violation && self.rec.has_violation())
        {
            let Some(event) = self.queue.pop() else { break };
            self.rec.stats.events += 1;
            self.dispatch(event);
        }
        if !self.rec.has_violation() {
            self.rec.check_linearizability();
        }
        self.rec.finish(self.queue.now())
    }

    fn dispatch(&mut self, event: Event) {
        match event {
            Event::Tick { node, life } => self.on_tick(node, life),
            Event::SyncDone { node, life } => self.on_sync_done(node, life),
            Event::Deliver(packet) => self.on_deliver(*packet),
            Event::FaultStart(i) => self.start_fault(i),
            Event::FaultEnd(i) => self.end_fault(i),
            Event::OperatorTry(i) => self.on_operator_try(i),
            Event::ClientNext(client) => self.on_client_next(client),
            Event::ClientTimeout { client, attempt } => self.on_client_timeout(client, attempt),
            Event::ClientRetry { client, attempt } => self.on_client_retry(client, attempt),
            Event::Horizon => self.enter_quiet_period(),
            Event::ConvergenceCheck => self.on_convergence_check(),
        }
    }

    fn node(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id as usize - 1]
    }

    /// For ids that come out of a node's state. A corrupted disk can make up members.
    fn find_node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    fn dice(&self, purpose: Purpose) -> Dice {
        Dice::new(self.scenario.seed, purpose)
    }

    // ---- processes ----

    /// Starts (or restarts) the process on `id` from its disk.
    fn boot(&mut self, id: NodeId) {
        let now = self.queue.now();
        let mut disk = match std::mem::replace(&mut self.node(id).power, Power::Dead) {
            Power::Off(disk) => disk,
            other => {
                self.node(id).power = other;
                return;
            }
        };
        let is_founder = id <= self.scenario.nodes.into();
        let cfg = ReplicaConfig {
            raft: sb_raft::Config {
                id,
                initial_voters: Membership {
                    voters: if is_founder {
                        self.scenario.initial_voters()
                    } else {
                        Default::default()
                    },
                },
                election_ticks: 10,
                heartbeat_ticks: 2,
                max_batch: self.scenario.max_batch.into(),
                // Keyed by time rather than by boot count, so that removing an earlier crash
                // does not change how this boot behaves.
                seed: self.dice(Purpose::Raft).sub(id).sub(now).value(),
                bugs: self.bugs,
            },
            snapshot_every: self.scenario.snapshot_every,
        };
        if let Err(reason) = self.interrupt_recovery(id, &mut disk) {
            return self.on_death(id, &format!("could not recover: {reason}"));
        }
        let found = disk.sizes();
        let replica = match guarded(|| Replica::open(cfg, disk)) {
            Ok(replica) => replica,
            Err(reason) => return self.on_death(id, &format!("could not recover: {reason}")),
        };
        let left = replica.disk().sizes();
        let was_cut = |(name, size): (&String, &usize)| left.get(name).is_some_and(|l| l < size);
        self.rec.probes.torn_recoveries += u64::from(found.iter().any(was_cut));
        self.rec.probes.multi_segment_recoveries += u64::from(found.len() > 1);
        let phase = self
            .dice(Purpose::ClockPhase)
            .sub(id)
            .sub(now)
            .between(0, TICK - 1);
        let node = self.node(id);
        node.power = Power::On(Box::new(replica));
        node.life += 1;
        let life = node.life;
        self.queue.after(phase, Event::Tick { node: id, life });
        self.observe_boot(id);
    }

    /// Now and then the power fails again while the node is still recovering its log.
    fn interrupt_recovery(&mut self, id: NodeId, disk: &mut SimDisk) -> Result<(), String> {
        let dice = self.dice(Purpose::Recovery).sub(id).sub(self.queue.now());
        if !dice.sub(0).percent(RECOVERY_INTERRUPTED_PERCENT) {
            return Ok(());
        }
        disk.fail_after(dice.sub(1).between(1, 5) as u32);
        let outcome = guarded(|| Wal::open(disk, self.bugs));
        if disk.restore_power() {
            disk.crash(dice.sub(2));
            self.rec.probes.interrupted_recoveries += 1;
            return Ok(());
        }
        // It was done before the power could fail. Then it starts once more for good.
        outcome.map(|_| ())
    }

    fn on_death(&mut self, id: NodeId, reason: &str) {
        let node = self.node(id);
        node.power = Power::Dead;
        let unread = node.lose_memory();
        self.drop_unread(unread);
        let finding = Finding {
            rule: Rule::NodePanic,
            detail: format!("node {id} {reason}"),
            nodes: vec![id],
        };
        self.rec.check(self.queue.now(), Err(finding));
        self.trace_node(id, None);
    }

    fn on_tick(&mut self, id: NodeId, life: u32) {
        let node = self.node(id);
        if node.life != life || !node.is_up() {
            return;
        }
        let interval = node.tick_interval();
        self.queue.after(interval, Event::Tick { node: id, life });
        self.offer(id, Work::Tick);
    }

    /// Gives work to a node, now or when its process gets around to it.
    fn offer(&mut self, id: NodeId, work: Work) {
        let node = self.node(id);
        if node.is_ready() {
            self.process(id, work);
            self.drain_inbox(id);
        } else if let Err(Work::Peer { id: packet, .. }) = node.enqueue(work) {
            self.drop_packet(packet, DropReason::Paused);
        }
    }

    fn drain_inbox(&mut self, id: NodeId) {
        while self.node(id).is_ready() {
            let Some(work) = self.node(id).next_work() else {
                return;
            };
            self.process(id, work);
        }
    }

    fn process(&mut self, id: NodeId, work: Work) {
        let input = match work {
            Work::Tick => Input::Tick,
            Work::Peer {
                id: packet,
                from,
                msg,
            } => {
                self.rec
                    .trace(self.queue.now(), || TraceKind::Recv { id: packet });
                Input::Peer { from, msg }
            }
            Work::Client { req, cmd } => Input::Client { req, cmd },
            Work::Reconfigure { fault } => match self.reconfiguration(id, fault) {
                Some(input) => input,
                None => return,
            },
        };
        let asked = match &input {
            Input::Client { req, .. } => Some(*req),
            _ => None,
        };
        let Power::On(replica) = &mut self.node(id).power else {
            return;
        };
        let result = guarded(|| replica.handle(input));
        if let Ok(out) = &result {
            self.count_abandoned(out, asked);
        }
        match result {
            Err(reason) => self.on_death(id, &reason),
            Ok(out) if out.needs_sync => self.begin_sync(id, out),
            Ok(out) => self.release(id, out),
        }
    }

    /// Requests that were accepted once and are refused now. `asked` was refused on the spot.
    fn count_abandoned(&mut self, out: &Output, asked: Option<u64>) {
        for (req, result) in &out.replies {
            let is_late = Some(*req) != asked && req & OPERATOR == 0;
            if !is_late || !matches!(result, ClientResult::NotLeader { .. }) {
                continue;
            }
            match &self.clients[(req >> 32) as usize - 1].in_flight {
                Some(op) if op.cmd.op.is_read() => self.rec.probes.abandoned_reads += 1,
                Some(_) => self.rec.probes.abandoned_writes += 1,
                None => {}
            }
        }
    }

    /// The process blocks in fsync. Until it returns nobody learns what the node did.
    fn begin_sync(&mut self, id: NodeId, out: Output) {
        let cfg = self.scenario.disk;
        let dice = self.dice(Purpose::Fsync).sub(id);
        let node = self.node(id);
        let latency = dice
            .sub(node.fsyncs)
            .between(cfg.min_us.into(), cfg.max_us.into());
        node.fsyncs += 1;
        node.syncing = Some(out);
        let life = node.life;
        self.rec.stats.fsyncs += 1;
        self.queue
            .after(latency, Event::SyncDone { node: id, life });
    }

    fn on_sync_done(&mut self, id: NodeId, life: u32) {
        let node = self.node(id);
        if node.life != life {
            return;
        }
        let Power::On(replica) = &mut node.power else {
            return;
        };
        // The device finished whether or not the process is awake to notice.
        let synced = guarded(|| {
            replica.disk_mut().sync()?;
            replica.synced()
        });
        node.sync_landed = true;
        if let Err(reason) = synced {
            return self.on_death(id, &reason);
        }
        self.resume(id);
    }

    /// Continues a process that may have been waiting for a sync, a pause, or both.
    fn resume(&mut self, id: NodeId) {
        let node = self.node(id);
        if node.pauses > 0 {
            return;
        }
        if std::mem::take(&mut node.sync_landed) {
            if let Some(out) = node.syncing.take() {
                self.release(id, out);
            }
        }
        self.drain_inbox(id);
    }

    fn crash(&mut self, id: NodeId, fault_at: Micros) {
        let dice = self.dice(Purpose::Crash).sub(id).sub(fault_at);
        let node = self.node(id);
        node.crashes += 1;
        if !node.is_up() {
            return;
        }
        let unread = node.lose_memory();
        if let Power::On(replica) = std::mem::replace(&mut node.power, Power::Dead) {
            let writes_snapshot =
                node.interrupted.is_some() && replica.snapshot_index() != node.seen_snapshot;
            let mut disk = replica.into_disk();
            let killed = dice.sub(0).percent(KILL_PERCENT);
            let loss = if killed {
                PowerLoss::default()
            } else {
                disk.crash(dice)
            };
            node.power = Power::Off(disk);
            let probes = &mut self.rec.probes;
            probes.kills += u64::from(killed);
            probes.crashes_during_snapshot += u64::from(writes_snapshot);
            probes.dirty_power_losses += u64::from(loss.dirty_files > 0);
            probes.multi_file_power_losses += u64::from(loss.dirty_files > 1);
            probes.lossy_power_losses += u64::from(loss.lossy);
            probes.torn_writes += u64::from(loss.torn);
        }
        self.rec.stats.crashes += 1;
        self.drop_unread(unread);
        self.trace_node(id, None);
    }

    fn drop_unread(&mut self, unread: impl IntoIterator<Item = Work>) {
        for work in unread {
            if let Work::Peer { id, .. } = work {
                self.drop_packet(id, DropReason::Down);
            }
        }
    }

    // ---- outputs ----

    /// Makes the results of a step visible to the rest of the world, checks included.
    fn release(&mut self, id: NodeId, out: Output) {
        self.observe(id, &out);
        self.trace_node(id, out.log_changed_from);
        for (to, msg) in out.messages {
            self.rec.stats.messages += 1;
            self.rec.mix([id, to, message_fingerprint(&msg)]);
            if self.find_node(to).is_some() {
                self.send(Addr::Node(id), Addr::Node(to), Body::Raft(msg));
            }
        }
        for (req, result) in out.replies {
            if req & OPERATOR != 0 {
                if matches!(result, ClientResult::Ok(_)) {
                    self.end_fault((req & !OPERATOR) as usize);
                }
                continue;
            }
            let client = Addr::Client(req >> 32);
            self.send(Addr::Node(id), client, Body::Response { req, result });
        }
    }

    fn send(&mut self, from: Addr, to: Addr, body: Body) {
        let now = self.queue.now();
        let id = self.next_packet;
        self.next_packet += 1;
        let fate = self.net.send(from, to);
        let why = if self.net.is_cut(from, to) {
            Some(DropReason::Partition)
        } else if fate.arrives.is_none() {
            Some(DropReason::Loss)
        } else {
            None
        };
        let arrive = fate.arrives.filter(|_| why.is_none());
        if let (Body::Raft(msg), Addr::Node(from), Addr::Node(to)) = (&body, from, to) {
            self.rec.trace(now, || {
                let (kind, term, info) = describe(msg);
                TraceKind::Send {
                    id,
                    from,
                    to,
                    kind,
                    term,
                    info,
                    arrive: arrive.map(|latency| now + latency),
                }
            });
            if let Some(why) = why {
                self.drop_packet(id, why);
            }
        }
        let Some(latency) = arrive else { return };
        let packet = Packet { id, from, to, body };
        if let Some(latency) = fate.duplicate {
            self.queue
                .after(latency, Event::Deliver(Box::new(packet.clone())));
        }
        self.queue.after(latency, Event::Deliver(Box::new(packet)));
    }

    fn drop_packet(&mut self, id: u64, why: DropReason) {
        self.rec.stats.dropped += 1;
        self.rec.mix([id, why as u64]);
        self.rec
            .trace(self.queue.now(), || TraceKind::Drop { id, why });
    }

    fn on_deliver(&mut self, packet: Packet) {
        let Packet { id, from, to, body } = packet;
        self.rec.mix([self.queue.now(), id]);
        match (from, to, body) {
            (Addr::Node(sender), Addr::Node(node), Body::Raft(msg)) => {
                if self.net.is_cut(from, to) {
                    self.drop_packet(id, DropReason::Partition);
                } else if !self.node(node).is_up() {
                    self.drop_packet(id, DropReason::Down);
                } else {
                    let from = sender;
                    self.offer(node, Work::Peer { id, from, msg });
                }
            }
            (_, Addr::Node(node), Body::Request { req, cmd }) => {
                if self.node(node).is_up() {
                    self.offer(node, Work::Client { req, cmd });
                }
            }
            (Addr::Node(node), _, Body::Response { req, result }) => {
                self.on_response(node, req, result);
            }
            _ => unreachable!("nodes send no requests and clients no answers"),
        }
    }
}

/// Runs node code, turning both errors and panics into a reason for the node's death. (On
/// targets that abort on panic, such as wasm, the host sees the abort instead.)
fn guarded<T>(step: impl FnOnce() -> io::Result<T>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(step)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(format!("failed: {e}")),
        Err(panic) => {
            let text = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied());
            Err(format!("panicked: {}", text.unwrap_or("(no message)")))
        }
    }
}
