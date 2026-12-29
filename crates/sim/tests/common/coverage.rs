//! Counts the situations that consensus implementations get wrong.
//!
//! Most are recognised in the trace, from the outside; what happens inside a machine comes from
//! [`sb_sim::Probes`].
use sb_sim::{EntryLabel, FaultKind, NodeTrace, Report, Scenario, TraceKind};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::AddAssign;

/// Followers give up on a leader after 100 to 200 ms.
const ELECTION_TIMEOUT: u64 = 200_000;

/// Situations and how often one run got into them.
#[derive(Default)]
pub struct Counts(pub BTreeMap<(u8, &'static str), u64>);

impl Counts {
    /// `section` orders the table.
    fn add(&mut self, section: u8, what: &'static str, n: u64) {
        self.0.entry((section, what)).or_default().add_assign(n);
    }
}

/// A node as far as the trace tells.
#[derive(Default)]
struct Machine {
    last: Option<NodeTrace>,
    log: BTreeMap<u64, EntryLabel>,
}

pub fn measure(scenario: &Scenario, report: &Report) -> Counts {
    let mut c = Counts::default();
    measure_faults(scenario, report, &mut c);
    measure_network(report, &mut c);
    measure_nodes(scenario, report, &mut c);
    measure_probes(report, &mut c);
    c
}

fn measure_faults(scenario: &Scenario, report: &Report, c: &mut Counts) {
    let mut leaders = BTreeSet::new();
    let mut pauses_of_leaders = 0;
    for e in &report.trace {
        match &e.what {
            TraceKind::Node(n) if n.up && n.role == "leader" => _ = leaders.insert(n.n),
            TraceKind::Node(n) => _ = leaders.remove(&n.n),
            TraceKind::Fault { i, on: true } => {
                let fault = &scenario.faults[*i];
                if let FaultKind::Pause { node } = fault.kind {
                    let long = fault.dur_us > ELECTION_TIMEOUT;
                    pauses_of_leaders += u64::from(long && leaders.contains(&node.into()));
                }
            }
            _ => {}
        }
    }
    let count = |is: fn(&FaultKind) -> bool| {
        let hits = scenario.faults.iter().filter(|f| is(&f.kind)).count();
        hits as u64
    };
    c.add(
        0,
        "one-way link cuts",
        count(|k| matches!(k, FaultKind::CutLink { .. })),
    );
    c.add(
        0,
        "clocks running fast or slow",
        count(|k| matches!(k, FaultKind::ClockRate { .. })),
    );
    c.add(
        0,
        "leader paused beyond the election timeout",
        pauses_of_leaders,
    );
}

fn measure_network(report: &Report, c: &mut Counts) {
    let mut sent = BTreeMap::new();
    let mut read = BTreeSet::new();
    let mut newest_on_link = BTreeMap::new();
    let mut terms = BTreeMap::new();
    let (mut duplicates, mut overtaken, mut late, mut old_term) = (0, 0, 0, 0);
    for e in &report.trace {
        match &e.what {
            TraceKind::Node(n) => _ = terms.insert(n.n, n.term),
            TraceKind::Send {
                id, from, to, term, ..
            } => {
                sent.insert(*id, (e.t, *from, *to, *term));
            }
            TraceKind::Recv { id } => {
                let (at, from, to, term) = sent[id];
                duplicates += u64::from(!read.insert(*id));
                let newest = newest_on_link.entry((from, to)).or_insert(0);
                overtaken += u64::from(id < newest);
                *newest = *id.max(newest);
                late += u64::from(e.t - at > ELECTION_TIMEOUT);
                old_term += u64::from(Some(&term) < terms.get(&to));
            }
            _ => {}
        }
    }
    c.add(1, "message read twice", duplicates);
    c.add(1, "message read after a younger one", overtaken);
    c.add(1, "message read more than 200 ms after it was sent", late);
    c.add(1, "message from an earlier term read", old_term);
}

fn measure_nodes(scenario: &Scenario, report: &Report, c: &mut Counts) {
    let mut machines = BTreeMap::<u64, Machine>::new();
    let mut candidates = BTreeMap::<u64, BTreeSet<u64>>::new();
    let mut led = BTreeSet::new();
    let mut commands = BTreeMap::<String, u64>::new();
    let mut snapshots = BTreeMap::new();
    // What each node last read, i.e. what its next step is about.
    let mut reading_snapshot = BTreeMap::new();
    for e in &report.trace {
        let now = match &e.what {
            TraceKind::Node(now) => now,
            TraceKind::Send { id, to, kind, .. } => {
                snapshots.insert(*id, (*to, *kind == "snapshot"));
                continue;
            }
            TraceKind::Recv { id } => {
                let (to, is_snapshot) = snapshots[id];
                reading_snapshot.insert(to, is_snapshot);
                continue;
            }
            _ => continue,
        };
        let others: Vec<NodeTrace> = machines
            .iter()
            .filter(|(id, _)| **id != now.n)
            .filter_map(|(_, m)| m.last.clone())
            .collect();
        let machine = machines.entry(now.n).or_default();
        let before = machine.last.replace(now.clone());
        let was = |role: &str| before.as_ref().is_some_and(|b| b.up && b.role == role);
        let was_up = before.as_ref().is_some_and(|b| b.up);

        if now.role == "candidate" {
            candidates.entry(now.term).or_default().insert(now.n);
        }
        if now.role == "leader" && led.insert(now.term) {
            c.add(2, "leader elected", 1);
            let rival = others.iter().any(|o| o.up && o.role == "leader");
            c.add(
                2,
                "leader elected while an older one still believes it leads",
                rival.into(),
            );
            let last = machine.log.keys().next_back().copied().unwrap_or(0);
            let inherited = last > now.commit;
            c.add(2, "leader inherits uncommitted entries", inherited.into());
        }
        if was("leader") && now.up && now.role != "leader" && !now.voters.contains(&now.n) {
            c.add(5, "leader steps down because it was removed", 1);
        }
        if was_up && !now.up {
            c.add(6, "leader crashes", was("leader").into());
            c.add(
                6,
                "three or more nodes all down at once",
                others.iter().all(|o| !o.up).into(),
            );
            let undecided = now.vote.is_some() && !led.contains(&now.term);
            c.add(
                6,
                "voter crashes before its election is decided",
                undecided.into(),
            );
        }
        if let Some(b) = before
            .as_ref()
            .filter(|b| was_up && now.up && b.applied < now.snap)
        {
            let last = machine.log.keys().next_back().copied().unwrap_or(b.snap);
            // If it held what the snapshot covers, it keeps its log and merely learns what is
            // committed.
            let received = reading_snapshot.get(&now.n) == Some(&true) && now.log.is_some();
            if received {
                c.add(4, "snapshot from the leader installed", 1);
                c.add(
                    4,
                    "snapshot from the leader installed, replacing uncommitted entries",
                    (last > b.commit).into(),
                );
                c.add(
                    4,
                    "snapshot from the leader installed, replacing a conflicting entry at its own index",
                    (last >= now.snap).into(),
                );
                c.add(
                    4,
                    "snapshot from the leader installed, by a server that just joined",
                    (b.applied == 0 && now.n > scenario.nodes.into()).into(),
                );
            }
        }
        if let Some(delta) = &now.log {
            let replaced = machine.log.split_off(&delta.from);
            let kept_term = |i: u64| delta.entries.get((i - delta.from) as usize).map(|e| e.term);
            let gone: Vec<_> = replaced
                .iter()
                .filter(|(i, old)| was_up && **i > now.snap && kept_term(**i) != Some(old.term))
                .collect();
            c.add(
                3,
                "conflicting entries truncated",
                u64::from(!gone.is_empty()),
            );
            c.add(
                3,
                "conflicting entries truncated, several at once",
                u64::from(gone.len() > 1),
            );
            let config = gone.iter().any(|(_, e)| e.label == "config");
            c.add(
                5,
                "membership change rolled back by truncation",
                config.into(),
            );
            for (i, entry) in (delta.from..).zip(&delta.entries) {
                machine.log.insert(i, entry.clone());
            }
            if now.role == "leader" {
                for entry in delta.entries.iter().filter(|e| e.term == now.term) {
                    if !matches!(entry.label.as_str(), "noop" | "config")
                        && !entry.label.starts_with("del ")
                    {
                        *commands.entry(entry.label.clone()).or_default() += 1;
                    }
                }
            }
        }
        machine.log = machine.log.split_off(&(now.snap + 1));
        if let Some(b) = before.filter(|b| was_up && now.up && b.voters != now.voters) {
            c.add(5, "membership adopted", 1);
            c.add(
                5,
                "membership adopted by a server that just joined",
                b.voters.is_empty().into(),
            );
        }
    }
    let undecided = candidates.keys().filter(|t| !led.contains(t)).count();
    c.add(2, "election without a winner", undecided as u64);
    let contested = candidates.values().filter(|c| c.len() > 1).count();
    c.add(2, "election with several candidates", contested as u64);
    let retried = commands.values().filter(|n| **n > 1).count();
    c.add(3, "command logged more than once", retried as u64);
}

fn measure_probes(report: &Report, c: &mut Counts) {
    let p = &report.probes;
    c.add(6, "crash", report.stats.crashes);
    c.add(6, "crash of the process only, page cache intact", p.kills);
    c.add(6, "power loss with unsynced writes", p.dirty_power_losses);
    c.add(
        6,
        "power loss that loses unsynced writes",
        p.lossy_power_losses,
    );
    c.add(6, "power loss that garbles the last write", p.torn_writes);
    c.add(
        6,
        "power loss with several unsynced files",
        p.multi_file_power_losses,
    );
    c.add(
        6,
        "crash while a snapshot is being written",
        p.crashes_during_snapshot,
    );
    c.add(7, "recovery cuts off a torn tail", p.torn_recoveries);
    c.add(
        7,
        "recovery finds several segments",
        p.multi_segment_recoveries,
    );
    c.add(
        7,
        "power fails again during recovery",
        p.interrupted_recoveries,
    );
    c.add(
        8,
        "read given up because leadership was lost",
        p.abandoned_reads,
    );
    c.add(
        8,
        "write given up because leadership was lost",
        p.abandoned_writes,
    );
}
