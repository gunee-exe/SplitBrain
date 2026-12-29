//! Fresh draws of a smaller shape.
//!
//! What a client asks and how elections go is a function of the seed, so local edits cannot
//! bring the interesting operation to the front, nor make the first election the fateful one.
//! Another seed can. Each proposal fixes a shape strictly smaller than the current scenario
//! (one fault less, fewer nodes, fewer operations, …) and looks for a seed, and for times at
//! which the remaining faults strike, that break the same rule within it. This is a hunt, but
//! in a space so small that a few hundred tries go a long way.
use super::simplify::{
    fewer_features, fewer_nodes, set_fsync, set_latency, with, FSYNCS, LATENCIES,
};
use super::{Candidates, Size};
use sb_sim::{Fault, Scenario};

/// Tries per shape. Shapes with next to no load are cheap to run and the most rewarding to hit,
/// but offer few chances per run, so they get more of them.
fn draws(shape: &Scenario) -> u64 {
    match Size::of(shape).ops {
        0..=2 => 3_000,
        3..=4 => 1_500,
        _ => 400,
    }
}

const GRID_US: u64 = 50_000;
const DURATIONS_US: [u64; 4] = [50_000, 100_000, 200_000, 400_000];

pub(super) fn redraw(s: &Scenario) -> Candidates {
    let shapes = fewer_features(s)
        .take(2)
        .chain(one_fault_less(s))
        .chain(fewer_nodes(s))
        .chain(fewer_operations(s))
        .chain(sooner_over(s));
    Box::new(shapes.flat_map(|shape| (0..draws(&shape)).map(move |seed| draw(&shape, seed))))
}

fn one_fault_less(s: &Scenario) -> impl Iterator<Item = Scenario> {
    let s = s.clone();
    (0..s.faults.len()).map(move |i| {
        with(&s, |s| {
            s.faults.remove(i);
        })
    })
}

/// Half as long, or three quarters.
fn sooner_over(s: &Scenario) -> impl Iterator<Item = Scenario> {
    const STEP_MS: u32 = 50;
    // Below this there is no time to elect a leader and do something to it.
    const WORTHWHILE_MS: u32 = 400;
    let s = s.clone();
    let quarter = s.horizon_ms / 4;
    [2, 3]
        .into_iter()
        .filter(move |_| quarter * 4 > WORTHWHILE_MS)
        .map(move |n| {
            with(&s, |s| {
                s.horizon_ms = (n * quarter).next_multiple_of(STEP_MS)
            })
        })
}

/// Fewer operations, split among a few clients or as many as now; fewest operations first.
fn fewer_operations(s: &Scenario) -> impl Iterator<Item = Scenario> {
    const PER_CLIENT: [u16; 7] = [1, 2, 3, 4, 6, 8, 16];
    let total = |clients: u8, ops: u16| u32::from(clients) * u32::from(ops);
    let s = s.clone();
    let mut loads: Vec<(u8, u16)> = (1..=s.clients)
        .filter(|&clients| clients <= 3 || clients == s.clients)
        .flat_map(|clients| PER_CLIENT.map(|ops| (clients, ops)))
        .filter(|&(clients, ops)| {
            ops <= s.ops_per_client && total(clients, ops) < total(s.clients, s.ops_per_client)
        })
        .collect();
    loads.sort_by_key(|&(clients, ops)| (total(clients, ops), clients));
    if s.clients > 0 {
        loads.insert(0, (0, 0));
    }
    loads.into_iter().map(move |(clients, ops)| {
        with(&s, |s| {
            s.clients = clients;
            s.ops_per_client = ops;
        })
    })
}

fn draw(shape: &Scenario, seed: u64) -> Scenario {
    with(shape, |s| {
        s.seed = seed;
        let mut dice = (0..).map(|i| hash(seed, i));
        let mut roll = || dice.next().expect("endless");
        // The slower the network and the disks, the wider the window in which a fault does
        // damage. Earlier passes may have narrowed it to suit the previous seed.
        if roll() % 2 == 0 {
            set_latency(s, pick(&LATENCIES, roll()));
            set_fsync(s, pick(&FSYNCS, roll()));
        }
        let horizon_us = u64::from(s.horizon_ms) * 1_000;
        match roll() % 4 {
            // The times may be what matters, so try them with other seeds,
            0 => {}
            // or everything may have to stay in place for one fault to become superfluous,
            // except another that takes over its part.
            1 if !s.faults.is_empty() => {
                s.seed = shape.seed;
                let which = (roll() % s.faults.len() as u64) as usize;
                move_somewhere(&mut s.faults[which], horizon_us, roll());
            }
            _ => {
                for fault in &mut s.faults {
                    move_somewhere(fault, horizon_us, roll());
                }
            }
        }
        s.faults.sort_by_key(|f| f.at_us);
    })
}

fn move_somewhere(fault: &mut Fault, horizon_us: u64, dice: u64) {
    let slots = (horizon_us / GRID_US).max(1);
    fault.at_us = (dice >> 32) % slots * GRID_US;
    fault.dur_us = pick(&DURATIONS_US, dice & 0xffff_ffff).min(horizon_us - fault.at_us);
}

/// Reduces before narrowing: `dice as usize` would differ between 32 and 64-bit targets.
fn pick<T: Copy>(items: &[T], dice: u64) -> T {
    items[(dice % items.len() as u64) as usize]
}

/// Splitmix64 finalizer over both inputs.
fn hash(seed: u64, i: u64) -> u64 {
    let mut x = (seed << 16 | i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
