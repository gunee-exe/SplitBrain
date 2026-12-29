//! Local edits. Within a pass the most drastic edit comes first, so one lucky run can save many.
use super::Candidates;
use sb_sim::{DiskCfg, Fault, FaultKind, Scenario, DEFAULT_MAX_BATCH};

/// `s` after `edit`.
pub(super) fn with(s: &Scenario, edit: impl FnOnce(&mut Scenario)) -> Scenario {
    let mut edited = s.clone();
    edit(&mut edited);
    edited
}

/// Without a run of consecutive faults: all of them, each half, each quarter, … each one.
pub(super) fn drop_faults(s: &Scenario) -> Candidates {
    let s = s.clone();
    let count = s.faults.len();
    let sizes = std::iter::successors(Some(count), |&n| (n > 1).then_some(n / 2));
    let chunks = sizes
        .take_while(|&n| n > 0)
        .flat_map(move |n| (0..count).step_by(n).map(move |at| at..(at + n).min(count)));
    Box::new(chunks.map(move |chunk| with(&s, |s| drop(s.faults.drain(chunk)))))
}

/// One long fault instead of two of the same kind.
pub(super) fn merge_faults(s: &Scenario) -> Candidates {
    let s = s.clone();
    let count = s.faults.len();
    let pairs: Vec<(usize, usize)> = (0..count)
        .flat_map(|i| (i + 1..count).map(move |j| (i, j)))
        .filter(|&(i, j)| s.faults[i].kind == s.faults[j].kind)
        .collect();
    Box::new(pairs.into_iter().map(move |(i, j)| {
        with(&s, |s| {
            let second = s.faults.remove(j);
            let first = &mut s.faults[i];
            let start = first.at_us.min(second.at_us);
            first.dur_us = end(first).max(end(&second)) - start;
            first.at_us = start;
        })
    }))
}

fn end(fault: &Fault) -> u64 {
    fault.at_us.saturating_add(fault.dur_us)
}

/// A pair of nodes is never proposed. It is smaller than a trio, but it has no majority once
/// either node is gone, so what breaks in it is rarely the story the textbooks tell.
pub(super) fn fewer_nodes(s: &Scenario) -> Candidates {
    let s = s.clone();
    let counts = (1..s.nodes).filter(|&n| n != 2);
    Box::new(counts.map(move |nodes| {
        with(&s, |s| {
            s.nodes = nodes;
            forget_missing_nodes(s);
        })
    }))
}

/// Removes faults, or parts of them, that name nodes which no longer exist.
fn forget_missing_nodes(s: &mut Scenario) {
    let spares: Vec<u8> = s.faults.iter().filter_map(added_node).collect();
    let nodes = s.nodes;
    let exists = |n: u8| n <= nodes || spares.contains(&n);
    s.faults.retain_mut(|fault| match &mut fault.kind {
        FaultKind::Partition { group } => {
            group.retain(|&n| exists(n));
            !group.is_empty() && group.len() < nodes.into()
        }
        FaultKind::CutLink { from, to } => exists(*from) && exists(*to),
        FaultKind::Crash { node }
        | FaultKind::Pause { node }
        | FaultKind::ClockRate { node, .. }
        | FaultKind::Slow { node, .. }
        | FaultKind::AddNode { node }
        | FaultKind::RemoveNode { node } => exists(*node),
    });
}

fn added_node(fault: &Fault) -> Option<u8> {
    match fault.kind {
        FaultKind::AddNode { node } => Some(node),
        _ => None,
    }
}

/// Fewer clients, operations and keys.
pub(super) fn less_load(s: &Scenario) -> Candidates {
    let (a, b, c) = (s.clone(), s.clone(), s.clone());
    let clients = (0..s.clients).map(move |n| {
        with(&a, |s| {
            s.clients = n;
            if n == 0 {
                s.ops_per_client = 0;
            }
        })
    });
    let ops = ascending(s.ops_per_client).map(move |n| with(&b, |s| s.ops_per_client = n));
    let keys = (1..s.keys).map(move |n| with(&c, |s| s.keys = n));
    Box::new(clients.chain(ops).chain(keys))
}

/// Values below `limit`, dense where small and ever sparser, but always including `limit - 1`.
fn ascending(limit: u16) -> impl Iterator<Item = u16> {
    std::iter::successors(Some(0), |&n: &u16| Some(n + (n / 4).max(1)))
        .take_while(move |&n| n + 1 < limit)
        .chain(limit.checked_sub(1))
}

const MS: u32 = 1_000;
/// Fixed latency beats a range, but reordering needs one.
pub(super) const LATENCIES: [(u32, u32); 7] = [
    (MS, MS),
    (5 * MS, 5 * MS),
    (10 * MS, 10 * MS),
    (20 * MS, 20 * MS),
    (MS, 5 * MS),
    (MS, 10 * MS),
    (MS, 20 * MS),
];
pub(super) const FSYNCS: [u32; 4] = [100, MS, 5 * MS, 10 * MS];

pub(super) fn set_latency(s: &mut Scenario, (min_us, max_us): (u32, u32)) {
    s.net.min_us = min_us;
    s.net.max_us = max_us;
}

pub(super) fn set_fsync(s: &mut Scenario, us: u32) {
    s.disk = DiskCfg {
        min_us: us,
        max_us: us,
    };
}

/// Switches off what makes the environment noisy, at once if possible.
pub(super) fn fewer_features(s: &Scenario) -> Candidates {
    let quiet = |s: &mut Scenario| {
        s.net.drop_ppm = 0;
        s.net.dup_ppm = 0;
    };
    let plain = |s: &mut Scenario| {
        s.snapshot_every = 0;
        s.max_batch = DEFAULT_MAX_BATCH;
    };
    let mut all = vec![
        with(s, |s| {
            quiet(s);
            plain(s);
            set_latency(s, LATENCIES[0]);
            set_fsync(s, FSYNCS[0]);
        }),
        with(s, |s| {
            quiet(s);
            plain(s);
        }),
        with(s, |s| s.net.drop_ppm = 0),
        with(s, |s| s.net.dup_ppm = 0),
        with(s, |s| s.snapshot_every = 0),
        with(s, |s| s.max_batch = DEFAULT_MAX_BATCH),
    ];
    all.extend(LATENCIES.map(|range| with(s, |s| set_latency(s, range))));
    all.extend(FSYNCS.map(|us| with(s, |s| set_fsync(s, us))));
    Box::new(all.into_iter())
}

/// Replaces a fault by one that is easier to picture and hits the same node.
pub(super) fn plainer_faults(s: &Scenario) -> Candidates {
    let s = s.clone();
    let edits: Vec<(usize, FaultKind)> = s
        .faults
        .iter()
        .enumerate()
        .flat_map(|(i, fault)| {
            alternatives(&fault.kind, s.nodes)
                .into_iter()
                .map(move |k| (i, k))
        })
        .collect();
    Box::new(
        edits
            .into_iter()
            .map(move |(i, kind)| with(&s, |s| s.faults[i].kind = kind)),
    )
}

fn alternatives(kind: &FaultKind, nodes: u8) -> Vec<FaultKind> {
    let isolate = |node| FaultKind::Partition { group: vec![node] };
    let harm = |node| [isolate(node), FaultKind::Crash { node }];
    match kind {
        FaultKind::Crash { .. } => Vec::new(),
        FaultKind::Partition { group } => {
            let others = (1..=nodes).filter(|n| !group.contains(n)).collect();
            let mut all: Vec<_> = group.iter().copied().map(isolate).collect();
            // The same cut, named after its smaller side.
            all.push(FaultKind::Partition { group: others });
            all
        }
        FaultKind::CutLink { from, to } => [*from, *to].into_iter().flat_map(harm).collect(),
        FaultKind::Pause { node }
        | FaultKind::ClockRate { node, .. }
        | FaultKind::Slow { node, .. }
        | FaultKind::AddNode { node }
        | FaultKind::RemoveNode { node } => {
            let mut all = harm(*node).to_vec();
            all.push(FaultKind::Pause { node: *node });
            all
        }
    }
}

/// An earlier end. Faults after it go, faults across it are cut short.
pub(super) fn shorter(s: &Scenario) -> Candidates {
    const STEP: u32 = 50;
    let s = s.clone();
    let ends = std::iter::successors(Some(STEP), |&ms| Some(ms + (ms / 8).max(STEP)))
        .map(|ms| ms.next_multiple_of(STEP))
        .take_while({
            let limit = s.horizon_ms;
            move |&ms| ms < limit
        });
    Box::new(ends.map(move |ms| {
        with(&s, |s| {
            s.horizon_ms = ms;
            let end_us = u64::from(ms) * 1_000;
            s.faults.retain(|f| f.at_us < end_us);
            for fault in &mut s.faults {
                fault.dur_us = fault.dur_us.min(end_us - fault.at_us);
            }
        })
    }))
}

/// Faults that start or end on a round number, or last until the end.
pub(super) fn rounder_times(s: &Scenario) -> Candidates {
    let s = s.clone();
    let horizon_us = u64::from(s.horizon_ms) * 1_000;
    let edits: Vec<(usize, u64, u64)> = s
        .faults
        .iter()
        .enumerate()
        .flat_map(|(i, fault)| {
            let durations = round(fault.dur_us);
            round(fault.at_us)
                .into_iter()
                .filter(move |&at| at < horizon_us)
                .flat_map(move |at| {
                    let to_the_end = horizon_us - at;
                    let mut fitting: Vec<u64> =
                        durations.iter().map(|&d| d.min(to_the_end)).collect();
                    fitting.push(to_the_end);
                    fitting.into_iter().map(move |dur| (i, at, dur))
                })
        })
        .collect();
    Box::new(edits.into_iter().map(move |(i, at_us, dur_us)| {
        with(&s, |s| {
            s.faults[i].at_us = at_us;
            s.faults[i].dur_us = dur_us;
            s.faults.sort_by_key(|f| f.at_us);
        })
    }))
}

/// Neighbours of `us` on ever finer grids, and `us` itself. Zero is left out: a fault that
/// lasts no time, or strikes before anything started, is round but puzzling.
fn round(us: u64) -> Vec<u64> {
    let grids = [100_000, 50_000, 20_000, 10_000, 5_000, 1_000];
    let mut all: Vec<u64> = grids
        .into_iter()
        .flat_map(|grid| [us / grid * grid, (us / grid + 1) * grid])
        .filter(|&t| t > 0)
        .collect();
    all.push(us);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_are_tried_from_nothing_up_to_one_less() {
        let all = |limit| ascending(limit).collect::<Vec<_>>();
        assert!(all(0).is_empty());
        assert_eq!(all(1), [0]);
        assert_eq!(all(3), [0, 1, 2]);
        assert_eq!(all(14), [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 13]);
    }

    #[test]
    fn times_are_rounded_both_ways() {
        let near = round(123_456);
        assert!(near.starts_with(&[100_000, 200_000, 100_000, 150_000]));
        assert!(near.ends_with(&[123_000, 124_000, 123_456]));
        assert!(!round(400).contains(&0));
    }
}
