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

/// Which faults a seed uses and how often. Leaving some out entirely ("swarm testing") reaches
/// deeper states than always mixing everything.
struct Weather {
    loss: u64,
    duplication: u64,
    crashes: u64,
    partitions: u64,
    compactions: u64,
    reconfigs: u64,
}

impl Weather {
    fn new(rng: &mut Rng) -> Weather {
        let mut rate = |max| {
            if rng.percent(60) {
                1 + rng.below(max)
            } else {
                0
            }
        };
        Weather {
            loss: rate(20),
            duplication: rate(20),
            crashes: rate(12),
            partitions: rate(8),
            compactions: rate(12),
            reconfigs: rate(10),
        }
    }
}

const STEPS: u32 = 1500;
const SERVERS: NodeId = 6;

fn run(seed: u64, bugs: BugSet) -> Cluster {
    let mut rng = Rng(seed);
    let voters = 1 + rng.below(5);
    let max_batch = 1 + rng.below(8) as usize;
    let mut c = Cluster::from_disks((1..=SERVERS).map(|id| {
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
    // Rates are per thousand steps times ten, so that a seed sees a handful of each.
    if rng.below(1000) < weather.crashes {
        // Half of the time it is the leader: those crashes are the interesting ones.
        let victim = c
            .leader()
            .filter(|_| rng.percent(50))
            .unwrap_or_else(|| rng.pick(&c.ids()));
        if rng.percent(50) {
            c.crash(victim);
        } else {
            c.restart(victim);
        }
    }
    if !c.down.is_empty() && rng.below(1000) < 15 {
        let id = rng.pick(&Vec::from_iter(c.down.iter().copied()));
        c.restart(id);
    }
    if rng.below(1000) < weather.partitions {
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
        0..=4 => drop(c.propose(target, &format!("{ctx}"))),
        5..=8 => drop(c.read(target, u64::from(ctx))),
        9 if rng.percent(10 * weather.reconfigs) => {
            let mut voters = c.raft(target).membership().voters.clone();
            let server = 1 + rng.below(SERVERS);
            if !voters.remove(&server) {
                voters.insert(server);
            }
            drop(c.propose_config(target, voters));
        }
        10..=24 => c.tick(anyone),
        25..=26 if weather.crashes > 0 => {
            // Crash inside the Ready contract: before the fsync, or after it but before sending.
            let raft = &mut c.hosts.get_mut(&anyone).unwrap().raft;
            if raft.role() == Role::Leader {
                drop(raft.propose(b"doomed".to_vec()));
            } else {
                raft.tick();
            }
            if rng.percent(10) {
                if rng.percent(50) {
                    c.process_ready(anyone, false);
                }
                c.restart(anyone);
            } else {
                c.process_ready(anyone, true);
            }
        }
        _ => deliver(c, rng, weather),
    }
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
    assert!(entries > 10 * seeds() && reads as u64 > seeds() && terms > 5 && snapshots > 100);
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
    for bug in core {
        let bugs = BugSet::NONE.with(bug);
        let found = (0..60_000).find_map(|seed| Some((seed, run(seed, bugs).ledger.violation?)));
        let (seed, violation) = found.unwrap_or_else(|| panic!("{} never bites", bug.name()));
        println!("{:<18} seed {seed:>5}  {violation}", bug.name());
    }
}
