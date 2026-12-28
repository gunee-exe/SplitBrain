//! What "simpler" means.
use crate::account::count;
use sb_sim::{Fault, FaultKind, Scenario, DEFAULT_MAX_BATCH};
use serde::Serialize;
use std::fmt;

/// The numbers a reader has to keep in mind. Shrinking never increases any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Size {
    pub faults: usize,
    pub nodes: u8,
    pub clients: u8,
    pub ops: u32,
    pub horizon_ms: u32,
}

impl Size {
    pub fn of(s: &Scenario) -> Size {
        Size {
            faults: s.faults.len(),
            nodes: s.nodes,
            clients: s.clients,
            ops: u32::from(s.clients) * u32::from(s.ops_per_client),
            horizon_ms: s.horizon_ms,
        }
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = [
            count(self.faults as u64, "fault"),
            count(self.nodes.into(), "node"),
            count(self.clients.into(), "client"),
            count(self.ops.into(), "op"),
            format!("{} ms", self.horizon_ms),
        ];
        f.write_str(&parts.join(", "))
    }
}

/// Compared lexicographically: what costs a reader most comes first.
pub(super) type Cost = [u64; 10];

pub(super) fn cost(s: &Scenario) -> Cost {
    let size = Size::of(s);
    [
        noise(s),
        size.faults as u64,
        size.nodes.into(),
        size.ops.into(),
        size.clients.into(),
        u64::from(s.keys) + features(s),
        s.faults.iter().map(|f| strangeness(&f.kind)).sum(),
        size.horizon_ms.into(),
        numbers(s).map(significant_digits).sum(),
        numbers(s).sum(),
    ]
}

/// Random loss and duplication come before everything else: a fault is one visible event at a
/// known time, whereas noise makes a reader suspect every message.
fn noise(s: &Scenario) -> u64 {
    u64::from(s.net.drop_ppm > 0) + u64::from(s.net.dup_ppm > 0)
}

/// Optional behaviour that is switched on.
fn features(s: &Scenario) -> u64 {
    [
        s.snapshot_every > 0,
        s.max_batch != DEFAULT_MAX_BATCH,
        s.net.min_us != s.net.max_us,
        s.disk.min_us != s.disk.max_us,
    ]
    .into_iter()
    .map(u64::from)
    .sum()
}

/// How much explaining a kind of fault takes.
fn strangeness(kind: &FaultKind) -> u64 {
    match kind {
        FaultKind::Crash { .. } => 1,
        FaultKind::Partition { group } => group.len() as u64,
        FaultKind::Pause { .. } => 3,
        FaultKind::RemoveNode { .. } | FaultKind::AddNode { .. } => 4,
        FaultKind::CutLink { .. } => 5,
        FaultKind::Slow { .. } => 6,
        FaultKind::ClockRate { .. } => 7,
    }
}

/// Every quantity whose exact value a reader may wonder about.
fn numbers(s: &Scenario) -> impl Iterator<Item = u64> + '_ {
    let small = [
        s.net.min_us,
        s.net.max_us,
        s.net.drop_ppm,
        s.net.dup_ppm,
        s.disk.min_us,
        s.disk.max_us,
    ];
    let fault = |f: &Fault| {
        let extra = match f.kind {
            FaultKind::Slow { extra_us, .. } => extra_us,
            FaultKind::ClockRate { permille, .. } => permille,
            _ => 0,
        };
        [f.at_us, f.dur_us, extra.into()]
    };
    small
        .into_iter()
        .map(u64::from)
        .chain([s.snapshot_every])
        .chain(s.faults.iter().flat_map(fault))
}

/// 120000 has two, 123456 has six.
fn significant_digits(n: u64) -> u64 {
    n.to_string().trim_end_matches('0').len() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_numbers_have_few_digits() {
        let digits = [0, 7, 120_000, 123_456, 100_000].map(significant_digits);
        assert_eq!(digits, [0, 1, 2, 6, 1]);
    }
}
