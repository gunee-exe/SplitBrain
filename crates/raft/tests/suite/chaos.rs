//! Seeded random schedules: loss, duplication, reordering, crashes at every point of the `Ready`
//! contract, partitions, uneven clocks, compaction and reconfiguration.
use crate::support::*;
use sb_raft::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn percent(&mut self, p: u64) -> bool {
        self.below(100) < p
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
}

/// Which faults a seed uses and how often: percent of messages for loss and duplication, events
/// per thousand steps for the rest. Leaving some out entirely ("swarm testing") reaches deeper
/// states than always mixing everything.
struct Weather {
    loss: u64,
    /// Messages delivered at a time: the fewer, the longer a round trip takes in ticks.
    bandwidth: u64,
    duplication: u64,
    crashes: u64,
    partitions: u64,
    compactions: u64,
    reconfigs: u64,
}

impl Weather {
    fn new(rng: &mut Rng) -> Weather {
        let bandwidth = 1 + rng.below(3);
        let mut rate = |max| {
            if rng.percent(60) {
                1 + rng.below(max)
            } else {
                0
            }
        };
        Weather {
            loss: rate(20),
            bandwidth,
            duplication: rate(20),
            crashes: rate(20),
            partitions: rate(8),
            compactions: rate(12),
            reconfigs: rate(10),
        }
    }
}

const STEPS: u32 = 2500;

fn run(seed: u64, bugs: BugSet) -> Cluster {
    let mut rng = Rng(seed);
    let voters = 1 + rng.below(5);
    let servers = voters + rng.below(3);
    let max_batch = 1 + rng.below(8) as usize;
    let mut c = Cluster::from_disks((1..=servers).map(|id| {
        let initial = if id <= voters {
            members(1..=voters)
        } else {
            Membership::default()
        };
        (
            Config {
                max_batch,
                seed,
                bugs,
                ..config(id, initial)
            },
            Restored::default(),
        )
    }));
    let weather = Weather::new(&mut rng);
    if bugs.is_empty() {
        c.batching_seed = seed;
        c.batching = [0, 20, 60, 85][seed as usize % 4];
    }
    for ctx in 0..STEPS {
        disturb(&mut c, &mut rng, &weather);
        work(&mut c, &mut rng, &weather, ctx);
        if c.ledger.violation.is_some() {
            return c;
        }
    }
    recover(&mut c);
    c
}

fn up(c: &Cluster) -> Vec<NodeId> {
    c.ids()
        .into_iter()
        .filter(|id| !c.down.contains(id))
        .collect()
}

fn disturb(c: &mut Cluster, rng: &mut Rng, weather: &Weather) {
    // Trouble likes the moments when a leader has not committed in its term yet, or has a
    // membership change under way.
    let leader = c.leader();
    let fresh = leader.filter(|id| {
        let raft = c.raft(*id);
        raft.term_at(raft.commit_index()) != Some(raft.term())
    });
    let changing = leader.is_some_and(|id| {
        let raft = c.raft(id);
        raft.membership_at(raft.commit_index()) != *raft.membership()
    });
    let stress = if fresh.is_some() || changing { 5 } else { 1 };
    if rng.below(1000) < stress * weather.crashes {
        let victim = leader
            .filter(|_| rng.percent(50))
            .unwrap_or_else(|| rng.pick(&c.ids()));
        if rng.percent(50) {
            // Its connections die with it, and what was in their buffers.
            c.wire.retain(|packet| packet.from != victim);
        }
        if rng.percent(50) {
            c.crash(victim);
        } else {
            c.restart(victim);
        }
    }
    if let Some(id) = fresh.filter(|_| rng.below(1000) < 10 * weather.reconfigs) {
        reconfigure(c, rng, id);
    }
    if !c.down.is_empty() && rng.below(1000) < 10 {
        let id = rng.pick(&Vec::from_iter(c.down.iter().copied()));
        if rng.percent(50) {
            c.restart(id);
        } else {
            // It was only paused, and carries on without knowing that time has passed.
            c.down.remove(&id);
        }
    }
    if rng.below(1000) < stress * weather.partitions {
        let side = rng.next();
        for a in c.ids() {
            for b in c.ids() {
                if side >> a & 1 != side >> b & 1 {
                    c.cut.insert((a, b));
                }
            }
        }
    }
    if rng.below(1000) < 10 {
        c.heal();
    }
    if rng.below(1000) < weather.compactions {
        let id = rng.pick(&c.ids());
        if !c.down.contains(&id) && c.hosts[&id].applied > 0 {
            c.compact(id);
        }
    }
}

fn work(c: &mut Cluster, rng: &mut Rng, weather: &Weather, ctx: u32) {
    let alive = up(c);
    if alive.is_empty() {
        return;
    }
    let anyone = rng.pick(&alive);
    let target = c.leader().filter(|_| rng.percent(70)).unwrap_or(anyone);
    match rng.below(100) {
        0..=4 => _ = c.propose(target, &format!("{ctx}")),
        5..=8 => _ = c.read(target, u64::from(ctx)),
        9 if rng.percent(10 * weather.reconfigs) => {
            reconfigure(c, rng, target);
        }
        10..=39 => c.tick(anyone),
        40..=41 if weather.crashes > 0 => {
            // Crash inside the Ready contract: before the fsync, or after it but before sending.
            let raft = &mut c.hosts.get_mut(&anyone).unwrap().raft;
            if raft.role() == Role::Leader {
                _ = raft.propose(b"doomed".to_vec());
            } else {
                raft.tick();
            }
            if rng.percent(25) {
                if rng.percent(50) {
                    c.process_ready(anyone, false);
                }
                c.restart(anyone);
            } else {
                c.process_ready(anyone, true);
            }
        }
        _ => (0..weather.bandwidth).for_each(|_| deliver(c, rng, weather)),
    }
}

fn reconfigure(c: &mut Cluster, rng: &mut Rng, id: NodeId) {
    let mut voters = c.raft(id).membership().voters.clone();
    let server = rng.pick(&c.ids());
    if !voters.remove(&server) {
        voters.insert(server);
    }
    _ = c.propose_config(id, voters);
}

fn deliver(c: &mut Cluster, rng: &mut Rng, weather: &Weather) {
    if c.wire.is_empty() {
        return;
    }
    // Mostly oldest first, with some overtaking.
    let reach = if rng.percent(75) {
        1
    } else {
        c.wire.len() as u64
    };
    let packet = c.wire.remove(rng.below(reach) as usize);
    if rng.percent(weather.duplication) {
        let position = rng.below(c.wire.len() as u64 + 1) as usize;
        c.wire.insert(position, packet.clone());
    }
    if !rng.percent(weather.loss) && c.passes(&packet) {
        c.step(packet);
    }
}

/// Once the faults stop, the cluster must elect a leader and bring every voter up to date.
fn recover(c: &mut Cluster) {
    c.batching = 0;
    c.heal();
    for id in c.down.clone() {
        c.restart(id);
    }
    c.run(300);
    if c.ledger.violation.is_some() || !c.hosts.values().all(|h| h.cfg.bugs.is_empty()) {
        return;
    }
    let leader = c
        .leader()
        .expect("liveness: no leader after the faults stopped");
    c.propose(leader, "last").unwrap();
    c.run(5);
    for id in &c.raft(leader).membership().voters {
        assert_eq!(
            c.hosts[id].applied,
            c.ledger.len(),
            "liveness: {id} lags behind"
        );
        assert_eq!(c.hosts[id].digest, c.hosts[&leader].digest);
    }
}

/// Lets more seeds be tried without recompiling: `CHAOS_SEEDS=200000 cargo test --release`.
fn seeds() -> u64 {
    std::env::var("CHAOS_SEEDS").map_or(4000, |s| s.parse().expect("CHAOS_SEEDS is a number"))
}

#[test]
fn correct_mode_survives_every_seed() {
    let (mut entries, mut reads, mut terms, mut snapshots) = (0, 0, 0, 0);
    for seed in 0..seeds() {
        let c = run(seed, BugSet::NONE);
        assert_eq!(c.ledger.violation, None, "seed {seed}");
        entries += c.ledger.len();
        for host in c.hosts.values() {
            reads += host.reads.len();
            terms = terms.max(host.raft.term());
            snapshots += u64::from(host.disk.snapshot.is_some());
        }
    }
    // Guard against a harness that is safe because nothing happens.
    println!("{entries} entries, {reads} reads, up to term {terms}, {snapshots} snapshots");
    assert!(entries > 10 * seeds() && reads as u64 > seeds() && terms > 10 && snapshots > 100);
}

/// The faults need not all go away: with a minority dead, or one link broken for good in one or
/// both directions, there must still be progress, and a leader that stays.
#[test]
fn lasting_minor_faults_neither_stop_nor_unsettle_the_cluster() {
    for seed in 0..seeds() / 4 {
        let mut rng = Rng(seed);
        let n = 3 + rng.below(3);
        let mut c = Cluster::with(n, |cfg| cfg.seed = seed);
        let mut weather = Weather::new(&mut rng);
        weather.reconfigs = 0;
        for ctx in 0..600 {
            disturb(&mut c, &mut rng, &weather);
            work(&mut c, &mut rng, &weather, ctx);
        }
        c.heal();
        for id in c.down.clone() {
            c.restart(id);
        }
        let a = 1 + rng.below(n);
        let b = 1 + (a + rng.below(n - 1)) % n;
        match rng.below(3) {
            0 => (0..(n - 1) / 2).for_each(|k| c.crash(1 + (a + k) % n)),
            1 => c.cut_between(a, b),
            _ => _ = c.cut.insert((a, b)),
        }
        c.run(150);
        let leader = c.leader().expect("no leader");
        let (term, before) = (c.raft(leader).term(), c.ledger.len());
        c.propose(leader, "more").unwrap();
        c.run(300);
        assert!(c.ledger.len() > before, "seed {seed}: no progress");
        assert_eq!(
            (c.leader(), c.raft(leader).term()),
            (Some(leader), term),
            "seed {seed}: leadership churns"
        );
        c.assert_safe();
    }
}

#[test]
fn runs_are_reproducible() {
    for seed in 0..50 {
        let [a, b] = [(); 2].map(|()| run(seed, BugSet::NONE));
        for id in a.ids() {
            assert_eq!(a.hosts[&id].disk, b.hosts[&id].disk);
            assert_eq!(a.hosts[&id].digest, b.hosts[&id].digest);
        }
    }
}

#[test]
fn random_schedules_expose_every_bug_of_the_core() {
    let core = [
        Bug::CommitPriorTerm,
        Bug::ForgetVote,
        Bug::VoteStaleLog,
        Bug::TruncateAlways,
        Bug::QuorumOffByOne,
        Bug::OptimisticMatch,
        Bug::StaleRead,
        Bug::LeaseRead,
        Bug::ReadBeforeNoop,
        Bug::EarlyReconfig,
    ];
    let mut missed = Vec::new();
    for bug in core {
        let bugs = BugSet::NONE.with(bug);
        let found = (0..200_000).find_map(|seed| Some((seed, run(seed, bugs).ledger.violation?)));
        match found {
            Some((seed, violation)) => println!("{:<18} seed {seed:>5}  {violation}", bug.name()),
            None => missed.push(bug.name()),
        }
    }
    assert!(missed.is_empty(), "never bit: {missed:?}");
}
