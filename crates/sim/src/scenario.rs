//! A scenario is plain data that fully determines a run.
use sb_raft::{Bug, BugSet, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// Node ids run from 1 to at most this, spares introduced by [`FaultKind::AddNode`] included.
pub const MAX_NODES: u8 = 7;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Unchecked")]
pub struct Scenario {
    #[serde(with = "decimal_string")]
    pub seed: u64,
    /// Initial voters, with ids `1..=nodes`.
    pub nodes: u8,
    pub clients: u8,
    pub ops_per_client: u16,
    pub keys: u8,
    /// Faults and client load stop here; the cluster then gets a quiet period to converge.
    pub horizon_ms: u32,
    pub net: Net,
    pub disk: DiskCfg,
    /// Applied entries between snapshots; 0 = never.
    pub snapshot_every: u64,
    /// Most log entries the leader puts into one message.
    #[serde(
        default = "default_max_batch",
        skip_serializing_if = "is_default_max_batch"
    )]
    pub max_batch: u16,
    /// Names from [`Bug::name`].
    pub bugs: Vec<String>,
    pub faults: Vec<Fault>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Net {
    pub min_us: u32,
    pub max_us: u32,
    pub drop_ppm: u32,
    pub dup_ppm: u32,
}

/// Fsync latency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskCfg {
    pub min_us: u32,
    pub max_us: u32,
}

/// Something bad that starts at `at_us` and heals by itself `dur_us` later (at the horizon at
/// the latest).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    pub at_us: u64,
    pub dur_us: u64,
    #[serde(flatten)]
    pub kind: FaultKind,
}

/// Faults naming a node that does not exist are inert, so shrinking the cluster is safe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FaultKind {
    /// Power loss, or just the death of the process; the node restarts from its disk when the
    /// fault heals. The power may then fail once more in the middle of recovery.
    Crash { node: u8 },
    /// `group` and the rest cannot talk to each other. Clients reach both sides.
    Partition { group: Vec<u8> },
    /// One-way: messages from `from` to `to` are lost.
    CutLink { from: u8, to: u8 },
    /// The process stops being scheduled; the kernel keeps queueing its messages.
    Pause { node: u8 },
    /// The node's clock runs at `permille / 1000` of real time.
    ClockRate { node: u8, permille: u32 },
    /// Extra latency on every message from or to the node.
    Slow { node: u8, extra_us: u32 },
    /// An operator tries to add the node to the cluster until it works or `dur_us` is over.
    /// An id above `nodes` is a spare that first boots now, with an empty disk.
    AddNode { node: u8 },
    /// An operator tries to remove the node until it works or `dur_us` is over.
    RemoveNode { node: u8 },
}

/// Left out of the JSON when unremarkable, which keeps permalinks short.
pub const DEFAULT_MAX_BATCH: u16 = 64;

fn default_max_batch() -> u16 {
    DEFAULT_MAX_BATCH
}

fn is_default_max_batch(value: &u16) -> bool {
    *value == DEFAULT_MAX_BATCH
}

/// Why a scenario cannot be run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidScenario(String);

impl fmt::Display for InvalidScenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid scenario: {}", self.0)
    }
}

impl std::error::Error for InvalidScenario {}

impl Scenario {
    pub fn from_json(json: &str) -> Result<Self, InvalidScenario> {
        serde_json::from_str(json).map_err(|e| InvalidScenario(e.to_string()))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a scenario has no unserialisable parts")
    }

    /// Rejects unknown bugs and sizes that would hang a browser tab: scenarios arrive in URLs.
    pub fn validate(&self) -> Result<(), InvalidScenario> {
        let limit = |what: &str, value: u64, lo: u64, hi: u64| {
            if (lo..=hi).contains(&value) {
                Ok(())
            } else {
                Err(InvalidScenario(format!(
                    "{what} must be within {lo}..={hi}, got {value}"
                )))
            }
        };
        limit("nodes", self.nodes.into(), 1, MAX_NODES.into())?;
        limit("clients", self.clients.into(), 0, 32)?;
        limit("ops_per_client", self.ops_per_client.into(), 0, 1_000)?;
        limit("keys", self.keys.into(), 1, 64)?;
        limit("max_batch", self.max_batch.into(), 1, 1_024)?;
        limit("horizon_ms", self.horizon_ms.into(), 1, 120_000)?;
        limit("faults", self.faults.len() as u64, 0, 1_000)?;
        limit("net.max_us", self.net.max_us.into(), 1, 10_000_000)?;
        limit("disk.max_us", self.disk.max_us.into(), 0, 10_000_000)?;
        for fault in &self.faults {
            if let FaultKind::ClockRate { permille, .. } = fault.kind {
                limit("clock rate", permille.into(), 10, 100_000)?;
            }
        }
        self.bug_set().map(|_| ())
    }

    pub fn bug_set(&self) -> Result<BugSet, InvalidScenario> {
        let parse = |name: &String| {
            Bug::from_name(name).ok_or_else(|| InvalidScenario(format!("unknown bug {name:?}")))
        };
        self.bugs.iter().map(parse).collect()
    }

    /// Ids of nodes that exist from the start.
    pub(crate) fn initial_voters(&self) -> BTreeSet<NodeId> {
        (1..=NodeId::from(self.nodes)).collect()
    }

    /// Whether the fault can do anything in a cluster of this size.
    pub(crate) fn is_effective(&self, fault: &Fault) -> bool {
        let exists = |n: u8| {
            let spare = |f: &Fault| f.kind == FaultKind::AddNode { node: n };
            (1..=self.nodes).contains(&n) || (n <= MAX_NODES && self.faults.iter().any(spare))
        };
        fault.at_us < self.horizon_us()
            && match &fault.kind {
                FaultKind::Partition { group } => group.iter().any(|&n| exists(n)),
                FaultKind::CutLink { from, to } => exists(*from) && exists(*to),
                FaultKind::AddNode { node } => (1..=MAX_NODES).contains(node),
                FaultKind::Crash { node }
                | FaultKind::Pause { node }
                | FaultKind::ClockRate { node, .. }
                | FaultKind::Slow { node, .. }
                | FaultKind::RemoveNode { node } => exists(*node),
            }
    }

    pub(crate) fn horizon_us(&self) -> u64 {
        u64::from(self.horizon_ms) * 1_000
    }
}

/// Mirror of [`Scenario`] through which all JSON passes, so that whatever was parsed is valid.
#[derive(Deserialize)]
struct Unchecked {
    #[serde(with = "decimal_string")]
    seed: u64,
    nodes: u8,
    clients: u8,
    ops_per_client: u16,
    keys: u8,
    horizon_ms: u32,
    net: Net,
    disk: DiskCfg,
    snapshot_every: u64,
    #[serde(default = "default_max_batch")]
    max_batch: u16,
    bugs: Vec<String>,
    faults: Vec<Fault>,
}

impl TryFrom<Unchecked> for Scenario {
    type Error = InvalidScenario;

    fn try_from(raw: Unchecked) -> Result<Self, Self::Error> {
        let scenario = Scenario {
            seed: raw.seed,
            nodes: raw.nodes,
            clients: raw.clients,
            ops_per_client: raw.ops_per_client,
            keys: raw.keys,
            horizon_ms: raw.horizon_ms,
            net: raw.net,
            disk: raw.disk,
            snapshot_every: raw.snapshot_every,
            max_batch: raw.max_batch,
            bugs: raw.bugs,
            faults: raw.faults,
        };
        scenario.validate()?;
        Ok(scenario)
    }
}

/// JavaScript numbers lose precision above 2^53, so u64 seeds travel as strings.
mod decimal_string {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let text = String::deserialize(d)?;
        text.parse()
            .map_err(|_| D::Error::custom(format!("not a u64: {text:?}")))
    }
}
