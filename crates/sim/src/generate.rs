//! Random scenarios, swarm style.
//!
//! Turning every fault on at once hides bugs: the cluster never makes enough progress to get
//! into trouble. So each seed first decides *which* kinds of fault exist in its world and how
//! rough the network and the disks are, and only then schedules the faults.
use crate::dice::{Dice, Purpose};
use crate::scenario::{DiskCfg, Fault, FaultKind, Net, Scenario, MAX_NODES};
use sb_raft::{Bug, BugSet};

/// How one kind of fault occurs.
#[derive(Clone, Copy, Debug)]
struct Rate {
    /// Chance that a scenario has this kind at all.
    percent: u32,
    max_count: u64,
    dur_ms: (u64, u64),
}

/// This kind of fault does not occur.
const NEVER: Rate = rate(0, 1, (0, 0));

const fn rate(percent: u32, max_count: u64, dur_ms: (u64, u64)) -> Rate {
    Rate {
        percent,
        max_count,
        dur_ms,
    }
}

/// The distribution scenarios are drawn from. Lists are drawn from uniformly, so repeating a
/// value makes it more likely.
#[derive(Clone, Debug)]
pub struct Profile {
    nodes: &'static [u8],
    clients: (u64, u64),
    ops: (u64, u64),
    keys: (u64, u64),
    horizon_ms: (u64, u64),
    net_max_us: &'static [u32],
    drop_ppm: &'static [u32],
    dup_ppm: &'static [u32],
    disk_max_us: &'static [u32],
    snapshot_every: &'static [u64],
    max_batch: &'static [u16],
    crash: Rate,
    partition: Rate,
    cut_link: Rate,
    pause: Rate,
    clock_rate: Rate,
    slow: Rate,
    add_node: Rate,
    remove_node: Rate,
    /// One random partition right after the other: leaders come and go, and sides that never
    /// talked to each other suddenly do.
    shifting_partition: Rate,
    /// All nodes go down within a few milliseconds. The duration is that of each outage.
    power_cut: Rate,
    /// For a moment everything from and to one node takes longer than an election. The network
    /// delivers it when the cluster has long moved on.
    late_burst: Rate,
}

impl Profile {
    /// Knows nothing about any bug.
    pub const GENERIC: Profile = Profile {
        nodes: &[3, 3, 3, 3, 3, 5, 5, 5, 4, 2, 1, 7],
        clients: (2, 5),
        ops: (8, 30),
        keys: (1, 3),
        horizon_ms: (800, 2_500),
        net_max_us: &[1_000, 2_000, 5_000, 20_000],
        drop_ppm: &[0, 0, 5_000, 50_000],
        dup_ppm: &[0, 0, 5_000, 50_000],
        disk_max_us: &[200, 1_000, 5_000, 20_000],
        snapshot_every: &[0, 2, 4, 10, 30],
        max_batch: &[1, 2, 4, 64, 64, 64],
        crash: rate(60, 5, (10, 500)),
        partition: rate(50, 4, (50, 700)),
        cut_link: rate(25, 4, (50, 700)),
        pause: rate(25, 3, (50, 600)),
        clock_rate: rate(20, 2, (200, 1_500)),
        slow: rate(20, 2, (100, 800)),
        add_node: rate(20, 6, (100, 800)),
        remove_node: rate(20, 6, (100, 800)),
        shifting_partition: rate(15, 12, (100, 500)),
        power_cut: rate(10, 2, (10, 300)),
        late_burst: rate(25, 6, (5, 250)),
    };

    /// No faults and no message loss: the canvas for hints that need a clear shot.
    const UNDISTURBED: Profile = Profile {
        drop_ppm: &[0],
        dup_ppm: &[0],
        snapshot_every: &[0],
        crash: NEVER,
        partition: NEVER,
        cut_link: NEVER,
        pause: NEVER,
        clock_rate: NEVER,
        slow: NEVER,
        add_node: NEVER,
        remove_node: NEVER,
        shifting_partition: NEVER,
        power_cut: NEVER,
        late_burst: NEVER,
        ..Profile::GENERIC
    };

    /// The profile for hunting `bugs`: a hinted one for a single bug that random faults rarely
    /// reach, the generic one otherwise.
    ///
    /// A hint chooses the cluster size, the speed of network and disks, and which faults occur
    /// how often. It says nothing about when, or to whom: victims and times stay random, and no
    /// hint scripts a sequence of events or knows who leads.
    pub fn for_bugs(bugs: BugSet) -> Profile {
        let mut bugs = bugs.iter();
        match (bugs.next(), bugs.next()) {
            (Some(bug), None) => Profile::hint(bug),
            _ => Profile::GENERIC,
        }
    }

    fn hint(bug: Bug) -> Profile {
        match bug {
            // Figure 8 of the Raft paper: three elections in a row, each new leader losing its
            // majority before it replicates anything of its own. Ever-changing partitions topple
            // leaders at that pace. Latency and one-entry messages keep the window open in which
            // an old entry has reached a majority and the new no-op has not.
            Bug::CommitPriorTerm => Profile {
                nodes: &[3, 3, 3, 5],
                horizon_ms: (3_000, 5_000),
                net_max_us: &[40_000],
                disk_max_us: &[1_000],
                max_batch: &[1],
                shifting_partition: rate(100, 20, (150, 500)),
                ..Profile::UNDISTURBED
            },
            // A voter has to restart while the election it voted in is still undecided: many
            // short crashes, a slow network, and partitions to cause elections.
            Bug::ForgetVote => Profile {
                nodes: &[3],
                net_max_us: &[40_000, 60_000],
                disk_max_us: &[200, 1_000],
                crash: rate(100, 30, (1, 60)),
                shifting_partition: rate(100, 20, (150, 500)),
                ..Profile::GENERIC
            },
            // The clocks of a cut-off leader and its successor have to disagree by more than
            // the safety margin while clients are still asking the old one. Fast messages make
            // for many reads in that short time.
            Bug::LeaseRead => Profile {
                nodes: &[3],
                clients: (4, 6),
                ops: (20, 60),
                keys: (1, 1),
                horizon_ms: (2_000, 4_000),
                net_max_us: &[500, 2_000],
                drop_ppm: &[50_000, 200_000],
                pause: rate(50, 4, (100, 900)),
                clock_rate: rate(100, 4, (200, 2_000)),
                shifting_partition: rate(100, 20, (150, 500)),
                ..Profile::UNDISTURBED
            },
            // Only an unsynced last write can be torn: slow disks and many crashes.
            Bug::AcceptTornWrites => Profile {
                clients: (4, 6),
                disk_max_us: &[20_000, 40_000],
                crash: rate(100, 20, (10, 200)),
                ..Profile::GENERIC
            },
            // Two leaders in a row must each start a different change without having committed
            // anything, and the two halves of the cluster must then decide separately. Changes
            // from four servers offer disjoint majorities, changes from three do not. Partitions
            // last just long enough for one election; slow fsyncs delay the no-op.
            Bug::EarlyReconfig => Profile {
                nodes: &[4],
                clients: (1, 3),
                horizon_ms: (2_000, 4_000),
                net_max_us: &[40_000],
                disk_max_us: &[60_000],
                remove_node: rate(100, 11, (300, 1_500)),
                shifting_partition: rate(100, 20, (400, 450)),
                ..Profile::UNDISTURBED
            },
            _ => Profile::GENERIC,
        }
    }
}

impl Scenario {
    /// Draws the scenario of `seed`, from the profile that suits `bugs`.
    pub fn generate(seed: u64, bugs: BugSet) -> Scenario {
        Scenario::generate_from(seed, bugs, &Profile::for_bugs(bugs))
    }

    pub fn generate_from(seed: u64, bugs: BugSet, profile: &Profile) -> Scenario {
        let dice = Dice::new(seed, Purpose::Generate);
        let within = |id, (lo, hi): (u64, u64)| dice.sub(id).between(lo, hi);
        let nodes = dice.sub(1).pick(profile.nodes);
        let horizon_ms = within(5, profile.horizon_ms);
        let net_max_us = dice.sub(6).pick(profile.net_max_us);
        let disk_max_us = dice.sub(9).pick(profile.disk_max_us);
        Scenario {
            seed,
            nodes,
            clients: within(2, profile.clients) as u8,
            ops_per_client: within(3, profile.ops) as u16,
            keys: within(4, profile.keys) as u8,
            horizon_ms: horizon_ms as u32,
            net: Net {
                min_us: net_max_us / 10,
                max_us: net_max_us,
                drop_ppm: dice.sub(7).pick(profile.drop_ppm),
                dup_ppm: dice.sub(8).pick(profile.dup_ppm),
            },
            disk: DiskCfg {
                min_us: disk_max_us / 10,
                max_us: disk_max_us,
            },
            snapshot_every: dice.sub(10).pick(profile.snapshot_every),
            max_batch: dice.sub(12).pick(profile.max_batch),
            bugs: bugs.iter().map(|b| b.name().to_owned()).collect(),
            faults: draw_faults(dice.sub(11), profile, nodes, horizon_ms * 1_000),
        }
    }
}

/// Draws the targets and parameters of one fault.
type Draw = fn(Dice, u8) -> FaultKind;

fn draw_faults(dice: Dice, profile: &Profile, nodes: u8, horizon_us: u64) -> Vec<Fault> {
    let kinds: [(Rate, Draw); 8] = [
        (profile.crash, |d, n| FaultKind::Crash { node: node(d, n) }),
        (profile.partition, |d, n| FaultKind::Partition {
            group: minority(d, n),
        }),
        (profile.cut_link, |d, n| {
            let from = node(d.sub(0), n);
            // Any node but `from`.
            let to = (from + d.sub(1).between(0, u64::from(n).saturating_sub(2)) as u8) % n + 1;
            FaultKind::CutLink { from, to }
        }),
        (profile.pause, |d, n| FaultKind::Pause { node: node(d, n) }),
        (profile.clock_rate, |d, n| FaultKind::ClockRate {
            node: node(d.sub(0), n),
            permille: d.sub(1).pick(&[200, 500, 800, 1_250, 2_000, 4_000]),
        }),
        (profile.slow, |d, n| FaultKind::Slow {
            node: node(d.sub(0), n),
            extra_us: d.sub(1).between(2_000, 60_000) as u32,
        }),
        (profile.add_node, |d, n| FaultKind::AddNode {
            // Mostly a spare, sometimes a node that may have been removed before.
            node: d.between(1, u64::from(n) + 2).min(MAX_NODES.into()) as u8,
        }),
        (profile.remove_node, |d, n| FaultKind::RemoveNode {
            node: node(d, n),
        }),
    ];
    let mut faults = Vec::new();
    for (which, (rate, draw)) in (0..).zip(&kinds) {
        let dice = dice.sub(which);
        if !dice.sub(0).percent(rate.percent) {
            continue;
        }
        for i in 0..dice.sub(1).between(1, rate.max_count) {
            let dice = dice.sub(2 + i);
            let (lo, hi) = rate.dur_ms;
            faults.push(Fault {
                at_us: dice.sub(0).between(0, horizon_us * 9 / 10),
                dur_us: dice.sub(1).between(lo * 1_000, hi * 1_000),
                kind: draw(dice.sub(2), nodes),
            });
        }
    }
    let shifting = dice.sub(kinds.len() as u64);
    if shifting.sub(0).percent(profile.shifting_partition.percent) {
        faults.extend(shift_partitions(
            shifting,
            profile.shifting_partition,
            nodes,
        ));
    }
    let cuts = dice.sub(kinds.len() as u64 + 1);
    if cuts.sub(0).percent(profile.power_cut.percent) {
        faults.extend(cut_power(cuts, profile.power_cut, nodes, horizon_us));
    }
    let bursts = dice.sub(kinds.len() as u64 + 2);
    if bursts.sub(0).percent(profile.late_burst.percent) {
        faults.extend(delay_bursts(bursts, profile.late_burst, nodes, horizon_us));
    }
    faults.sort_by_key(|f| f.at_us);
    faults
}

fn shift_partitions(dice: Dice, rate: Rate, nodes: u8) -> impl Iterator<Item = Fault> {
    let (lo, hi) = (rate.dur_ms.0 * 1_000, rate.dur_ms.1 * 1_000);
    let mut at_us = dice.sub(1).between(0, hi);
    (0..rate.max_count).map(move |i| {
        let dice = dice.sub(2 + i);
        let fault = Fault {
            at_us,
            dur_us: dice.sub(0).between(lo, hi),
            kind: FaultKind::Partition {
                group: minority(dice.sub(1), nodes),
            },
        };
        at_us += fault.dur_us;
        fault
    })
}

fn cut_power(dice: Dice, rate: Rate, nodes: u8, horizon_us: u64) -> impl Iterator<Item = Fault> {
    let (lo, hi) = (rate.dur_ms.0 * 1_000, rate.dur_ms.1 * 1_000);
    let count = dice.sub(1).between(1, rate.max_count);
    (0..count).flat_map(move |i| {
        let dice = dice.sub(2 + i);
        let at_us = dice.sub(0).between(0, horizon_us * 9 / 10);
        (1..=nodes).map(move |node| {
            let dice = dice.sub(node.into());
            Fault {
                at_us: at_us + dice.sub(0).between(0, 5_000),
                dur_us: dice.sub(1).between(lo, hi),
                kind: FaultKind::Crash { node },
            }
        })
    })
}

fn delay_bursts(dice: Dice, rate: Rate, nodes: u8, horizon_us: u64) -> impl Iterator<Item = Fault> {
    let (lo, hi) = (rate.dur_ms.0 * 1_000, rate.dur_ms.1 * 1_000);
    let count = dice.sub(1).between(1, rate.max_count);
    (0..count).map(move |i| {
        let dice = dice.sub(2 + i);
        Fault {
            at_us: dice.sub(0).between(0, horizon_us * 9 / 10),
            dur_us: dice.sub(1).between(lo, hi),
            kind: FaultKind::Slow {
                node: node(dice.sub(2), nodes),
                extra_us: dice.sub(3).between(60_000, 500_000) as u32,
            },
        }
    })
}

fn node(dice: Dice, nodes: u8) -> u8 {
    dice.between(1, nodes.into()) as u8
}

/// A random group of at most half the nodes, but at least one.
fn minority(dice: Dice, nodes: u8) -> Vec<u8> {
    let size = dice.sub(0).between(1, (u64::from(nodes) / 2).max(1)) as usize;
    let mut ids: Vec<u8> = (1..=nodes).collect();
    ids.sort_by_key(|&id| dice.sub(id.into()).value());
    ids.truncate(size);
    ids.sort_unstable();
    ids
}
