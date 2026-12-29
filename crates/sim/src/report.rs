//! The outcome of a run.
use crate::queue::Micros;
use crate::scenario::Scenario;
use crate::trace::TraceEvent;
use sb_kv::{Op, Reply};
use sb_raft::NodeId;
use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Serialize, Serializer};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The first violation, if any.
    pub violation: Option<Violation>,
    /// Fingerprint of the full event stream; independent of whether it was traced.
    #[serde(serialize_with = "hex")]
    pub hash: u64,
    pub stats: Stats,
    pub history: Vec<HistoryOp>,
    pub trace: Vec<TraceEvent>,
    /// Not part of the JSON.
    #[serde(skip)]
    pub probes: Probes,
}

/// How often the machines got into situations that neither the statistics nor the trace show.
/// They tell whether the simulator is harsh enough, see `examples/coverage.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probes {
    /// Crashes that only killed the process: what it wrote stays, but still is not durable.
    pub kills: u64,
    /// Power losses with unsynced writes, and those of them that lost some.
    pub dirty_power_losses: u64,
    pub lossy_power_losses: u64,
    /// ... that damaged what was left of the unsynced writes.
    pub torn_writes: u64,
    /// ... with more than one unsynced file.
    pub multi_file_power_losses: u64,
    /// Crashes while the segment of a new snapshot was not yet durable.
    pub crashes_during_snapshot: u64,
    /// Boots that had to cut off a torn tail.
    pub torn_recoveries: u64,
    /// Boots that found more than one log segment.
    pub multi_segment_recoveries: u64,
    /// Boots during which the power failed again.
    pub interrupted_recoveries: u64,
    /// Requests accepted by a leader that later could not vouch for them.
    pub abandoned_reads: u64,
    pub abandoned_writes: u64,
}

impl Report {
    /// The JSON the web UI consumes: this report plus the scenario it came from.
    pub fn to_json(&self, scenario: &Scenario) -> String {
        #[derive(Serialize)]
        struct WithScenario<'a> {
            scenario: &'a Scenario,
            #[serde(flatten)]
            report: &'a Report,
        }
        let whole = WithScenario {
            scenario,
            report: self,
        };
        serde_json::to_string(&whole).expect("a report has no unserialisable parts")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    /// At most one leader per term.
    ElectionSafety,
    /// Two logs that agree on an entry's index and term agree on everything before it.
    LogMatching,
    /// A committed entry is in the log of every leader of a later term.
    LeaderCompleteness,
    /// Every node applies the same command at the same index.
    StateMachineSafety,
    /// Clients cannot tell the cluster from a single correct machine.
    Linearizability,
    /// A node panicked, or could not recover from its own disk.
    NodePanic,
    /// The cluster did not converge after everything healed. Checked with no bugs enabled only.
    Liveness,
}

impl Rule {
    pub fn name(self) -> &'static str {
        match self {
            Rule::ElectionSafety => "election-safety",
            Rule::LogMatching => "log-matching",
            Rule::LeaderCompleteness => "leader-completeness",
            Rule::StateMachineSafety => "state-machine-safety",
            Rule::Linearizability => "linearizability",
            Rule::NodePanic => "node-panic",
            Rule::Liveness => "liveness",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Violation {
    pub rule: Rule,
    /// When it became observable.
    pub t: Micros,
    pub detail: String,
    pub nodes: Vec<NodeId>,
    /// Ids of the history operations involved.
    pub ops: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    pub events: u64,
    /// Raft messages sent.
    pub messages: u64,
    pub dropped: u64,
    /// Leaders elected.
    pub elections: u64,
    pub crashes: u64,
    pub fsyncs: u64,
    pub ops_ok: u64,
    pub ops_total: u64,
    pub end_us: Micros,
    /// 1 if the linearizability checker ran out of budget: the history was *not* verified.
    pub lin_unknown: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryOp {
    pub id: u64,
    pub client: u64,
    pub op: Op,
    pub call: Micros,
    /// `None`: never answered. It may still have taken effect.
    pub done: Option<Micros>,
    pub ret: Option<Reply>,
    /// The node whose answer the client accepted. Not part of the JSON.
    pub answered_by: Option<NodeId>,
}

impl Serialize for HistoryOp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let (name, arg, expect) = match &self.op {
            Op::Get { .. } => ("get", None, None),
            Op::Put { value, .. } => ("put", Some(value), None),
            Op::Append { value, .. } => ("append", Some(value), None),
            Op::Cas { expect, value, .. } => ("cas", Some(value), expect.as_ref()),
            Op::Delete { .. } => ("delete", None, None),
        };
        let mut out = s.serialize_struct("HistoryOp", 9)?;
        out.serialize_field("id", &self.id)?;
        out.serialize_field("client", &self.client)?;
        out.serialize_field("op", name)?;
        out.serialize_field("key", self.op.key())?;
        out.serialize_field("arg", &arg)?;
        out.serialize_field("expect", &expect)?;
        out.serialize_field("call", &self.call)?;
        out.serialize_field("done", &self.done)?;
        out.serialize_field("ret", &self.ret.as_ref().map(JsonReply))?;
        out.end()
    }
}

/// `"done"`, `{"value": …}` or `{"swapped": …}`.
struct JsonReply<'a>(&'a Reply);

impl Serialize for JsonReply<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Reply::Done => s.serialize_str("done"),
            Reply::Value(value) => {
                let mut map = s.serialize_map(Some(1))?;
                map.serialize_entry("value", value)?;
                map.end()
            }
            Reply::Swapped(swapped) => {
                let mut map = s.serialize_map(Some(1))?;
                map.serialize_entry("swapped", swapped)?;
                map.end()
            }
        }
    }
}

fn hex<S: Serializer>(value: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(&format_args!("{value:016x}"))
}
