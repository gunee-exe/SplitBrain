//! A run told in words: what was done to the cluster, what it did, and what was wrong with it.
//!
//! The trace holds everything. An account keeps what somebody needs to follow the argument:
//! faults, elections and restarts always; votes if the rule is about elections; logs and
//! commits if it is about logs; the contradicting operations if it is about clients.
use sb_kv::{Op, Reply};
use sb_sim::{
    run, DropReason, EntryLabel, Fault, FaultKind, HistoryOp, LogDelta, NodeTrace, Report, Rule,
    RunOpts, Scenario, TraceKind, Violation,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Longer timelines lose their middle: how it started and how it ended matter most.
const HEAD: usize = 12;
const TAIL: usize = 36;

/// Runs the scenario with tracing. The account covers the run up to its first violation.
pub fn investigate(scenario: &Scenario) -> Report {
    let opts = RunOpts {
        trace: true,
        stop_on_violation: true,
    };
    run(scenario, &opts)
}

/// What a line of a story is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Something bad starts.
    Fault,
    /// It is over.
    Heal,
    /// An operator starts or ends a request to change the cluster.
    Operator,
    /// A message that mattered got lost.
    Lost,
    Leader,
    StepDown,
    Candidate,
    Vote,
    Restart,
    Membership,
    /// Entries disappear from a log.
    Erase,
    Log,
    Snapshot,
    Commit,
    Ask,
    Answer,
    Violation,
}

/// How much a line matters to somebody who skims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Weight {
    Note,
    /// Without it the rest does not follow.
    Turn,
    /// A rule is broken.
    Broken,
}

impl Kind {
    fn weight(self) -> Weight {
        match self {
            Kind::Violation => Weight::Broken,
            Kind::Fault | Kind::Leader | Kind::Membership | Kind::Erase | Kind::Answer => {
                Weight::Turn
            }
            _ => Weight::Note,
        }
    }

    /// The sign in front of the line in text.
    fn sign(self) -> &'static str {
        match self {
            Kind::Fault | Kind::Heal => "⚡ ",
            Kind::Operator => "⚙ ",
            Kind::Violation => "✗ ",
            _ => "",
        }
    }
}

/// One line of a story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Beat {
    /// Virtual microseconds.
    pub t: u64,
    pub text: String,
    pub kind: Kind,
    pub weight: Weight,
    /// The nodes it is about.
    pub nodes: Vec<u64>,
    /// The operation it is about, as in [`Report::history`].
    pub op: Option<u64>,
}

/// A run retold, up to its first violation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Story {
    /// The initial situation in one line.
    pub setting: String,
    pub beats: Vec<Beat>,
}

/// `report` must be traced and stem from `scenario`.
pub fn story(scenario: &Scenario, report: &Report) -> Story {
    let mut timeline = Timeline::new(scenario, report);
    // Whatever happened after the violation cannot have caused it. A linearizability violation
    // is only established in hindsight, so there usually is an "after".
    let end = report.violation.as_ref().map_or(u64::MAX, |v| v.t);
    for event in report.trace.iter().take_while(|e| e.t <= end) {
        timeline.observe(event.t, &event.what);
    }
    let mut beats: Vec<Beat> = timeline.lines.into_iter().map(Line::finish).collect();
    if let Some(v) = &report.violation {
        beats.push(Beat {
            t: v.t,
            text: format!("{} violated", v.rule.name()),
            kind: Kind::Violation,
            weight: Weight::Broken,
            nodes: v.nodes.clone(),
            op: None,
        });
    }
    Story {
        setting: setting(scenario),
        beats,
    }
}

/// The story as text. Long ones are abridged.
pub fn account(scenario: &Scenario, report: &Report) -> String {
    let Story { setting, beats } = story(scenario, report);
    let mut text = format!("{setting}\n");
    let omitted = beats.len().saturating_sub(HEAD + TAIL);
    for (i, beat) in beats.iter().enumerate() {
        if omitted > 0 && i == HEAD {
            let _ = writeln!(text, "{:>12}  … {omitted} more events …", "");
        }
        if omitted == 0 || i < HEAD || i >= HEAD + omitted {
            let _ = writeln!(
                text,
                "{:>12}  {}{}",
                ms(beat.t),
                beat.kind.sign(),
                beat.text
            );
        }
    }
    text
}

/// The verdict in one or two lines.
pub fn verdict(report: &Report) -> String {
    match &report.violation {
        Some(v) => format!("{} violated at {}\n{}", v.rule.name(), ms(v.t), v.detail),
        None if report.stats.lin_unknown > 0 => {
            "no rule violated, but the client history was too tangled to verify".to_owned()
        }
        None => "no rule violated".to_owned(),
    }
}

/// The initial situation in one line.
fn setting(s: &Scenario) -> String {
    let mut parts = vec![count(s.nodes.into(), "node")];
    if u32::from(s.clients) * u32::from(s.ops_per_client) > 0 {
        parts.push(format!(
            "{} with {}{}",
            count(s.clients.into(), "client"),
            count(s.ops_per_client.into(), "operation"),
            if s.clients > 1 { " each" } else { "" },
        ));
    }
    parts.push(count(s.faults.len() as u64, "fault"));
    parts.push(format!("latency {}", range(s.net.min_us, s.net.max_us)));
    parts.push(format!("fsync {}", range(s.disk.min_us, s.disk.max_us)));
    for (ppm, what) in [(s.net.drop_ppm, "lost"), (s.net.dup_ppm, "duplicated")] {
        if ppm > 0 {
            parts.push(format!("{}% of messages {what}", f64::from(ppm) / 10_000.0));
        }
    }
    if s.snapshot_every > 0 {
        parts.push(format!("snapshot every {} entries", s.snapshot_every));
    }
    parts.push(format!("seed {}", s.seed));
    parts.join(", ")
}

/// `1 node`, `3 nodes`.
pub(crate) fn count(n: u64, what: &str) -> String {
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {what}{plural}")
}

fn ms(us: u64) -> String {
    format!("{}.{:03} ms", us / 1_000, us % 1_000)
}

fn range(min_us: u32, max_us: u32) -> String {
    let ms = |us: u32| f64::from(us) / 1_000.0;
    if min_us == max_us {
        format!("{} ms", ms(min_us))
    } else {
        format!("{}-{} ms", ms(min_us), ms(max_us))
    }
}

/// What a node looked like when last seen.
#[derive(Default)]
struct Seen {
    up: bool,
    role: &'static str,
    term: u64,
    vote: Option<u64>,
    commit: u64,
    snap: u64,
    voters: Vec<u64>,
    log: BTreeMap<u64, EntryLabel>,
}

struct Line {
    t: u64,
    kind: Kind,
    op: Option<u64>,
    what: Happening,
}

/// Repetitive things are gathered in one line, dated to the first of them.
enum Happening {
    One {
        text: String,
        nodes: Vec<u64>,
    },
    /// Nodes that received the same entries one after the other.
    Reach {
        entries: String,
        nodes: Vec<u64>,
    },
    /// Nodes a client turned to for the same operation while nothing else happened.
    Retry {
        client: u64,
        nodes: Vec<u64>,
    },
}

impl Line {
    fn finish(self) -> Beat {
        let (text, mut nodes) = match self.what {
            Happening::One { text, nodes } => (text, nodes),
            Happening::Reach { entries, nodes } => (format!("{entries} → {}", list(&nodes)), nodes),
            Happening::Retry { client, nodes } => {
                let text = if nodes.len() > 4 {
                    format!(
                        "client {client} retries {} times, last with n{}",
                        nodes.len(),
                        nodes[nodes.len() - 1]
                    )
                } else {
                    format!("client {client} retries with {}", list(&nodes))
                };
                (text, nodes)
            }
        };
        nodes.sort_unstable();
        nodes.dedup();
        Beat {
            t: self.t,
            text,
            kind: self.kind,
            weight: self.kind.weight(),
            nodes,
            op: self.op,
        }
    }
}

struct Timeline<'a> {
    scenario: &'a Scenario,
    history: &'a [HistoryOp],
    violation: Option<&'a Violation>,
    nodes: BTreeMap<u64, Seen>,
    /// Operations sent at least once.
    invoked: BTreeSet<u64>,
    /// Consequential messages under way, by id: what to say should they get lost, and the
    /// nodes at both ends.
    at_risk: BTreeMap<u64, (String, Vec<u64>)>,
    lines: Vec<Line>,
}

impl<'a> Timeline<'a> {
    fn new(scenario: &'a Scenario, report: &'a Report) -> Self {
        Timeline {
            scenario,
            history: &report.history,
            violation: report.violation.as_ref(),
            nodes: BTreeMap::new(),
            invoked: BTreeSet::new(),
            at_risk: BTreeMap::new(),
            lines: Vec::new(),
        }
    }

    fn observe(&mut self, t: u64, what: &TraceKind) {
        match what {
            TraceKind::Fault { i, on } => {
                let fault = &self.scenario.faults[*i];
                let kind = match &fault.kind {
                    FaultKind::AddNode { .. } | FaultKind::RemoveNode { .. } => Kind::Operator,
                    _ if *on => Kind::Fault,
                    _ => Kind::Heal,
                };
                self.push(t, kind, describe_fault(fault, *on), affected(fault));
            }
            TraceKind::Node(node) => self.observe_node(t, node),
            TraceKind::Invoke { op, to, .. } => self.observe_invoke(t, *op, *to),
            TraceKind::Return { op } => self.observe_return(t, *op),
            TraceKind::Send {
                id,
                from,
                to,
                kind,
                info,
                ..
            } => {
                // Heartbeats, polls and replies get lost all the time and are soon repeated.
                let matters = match *kind {
                    "vote" => !info.starts_with("pre"),
                    "append" => info.starts_with("entr"),
                    kind => kind == "snapshot",
                };
                if matters {
                    let text = format!("n{from}'s {kind} to n{to} gets lost ({info})");
                    self.at_risk.insert(*id, (text, vec![*from, *to]));
                }
            }
            TraceKind::Recv { id } => {
                self.at_risk.remove(id);
            }
            TraceKind::Drop { id, why } => {
                // Faults explain the other reasons; bad luck needs to be pointed out.
                if let (Some((text, nodes)), DropReason::Loss) = (self.at_risk.remove(id), why) {
                    self.push(t, Kind::Lost, text, nodes);
                }
            }
            TraceKind::Violation { .. } => {}
        }
    }

    fn push(&mut self, t: u64, kind: Kind, text: String, nodes: Vec<u64>) {
        let what = Happening::One { text, nodes };
        let op = None;
        self.lines.push(Line { t, kind, op, what });
    }

    fn is_about(&self, rules: &[Rule]) -> bool {
        self.violation.is_some_and(|v| rules.contains(&v.rule))
    }

    fn observe_node(&mut self, t: u64, now: &NodeTrace) {
        let about_votes = self.is_about(&[Rule::ElectionSafety]);
        let about_logs = self.is_about(&[
            Rule::LogMatching,
            Rule::LeaderCompleteness,
            Rule::StateMachineSafety,
        ]);
        let first = !self.nodes.contains_key(&now.n);
        let was = self.nodes.entry(now.n).or_default();
        let mut news = Vec::new();
        let mut received = None;

        if now.up && !was.up && !first {
            news.push((Kind::Restart, format!("restarts in term {}", now.term)));
        }
        if now.up && now.role != was.role {
            match (was.role, now.role) {
                (_, "leader") => {
                    news.push((Kind::Leader, format!("becomes leader of term {}", now.term)))
                }
                ("leader", _) if was.up && now.term > was.term => {
                    news.push((
                        Kind::StepDown,
                        format!("steps down, having seen term {}", now.term),
                    ));
                }
                ("leader", _) if was.up => {
                    news.push((
                        Kind::StepDown,
                        "steps down, having lost touch with the majority".to_owned(),
                    ));
                }
                (_, "candidate") if about_votes => {
                    news.push((
                        Kind::Candidate,
                        format!("stands for election in term {}", now.term),
                    ));
                }
                _ => {}
            }
        }
        let voted = now.vote.filter(|&v| v != now.n && now.up);
        if let (true, Some(vote)) = (about_votes, voted) {
            if (was.term, was.vote) != (now.term, now.vote) {
                news.push((
                    Kind::Vote,
                    format!("votes for n{vote} in term {}", now.term),
                ));
            }
        }
        if now.voters != was.voters && !first && now.role == "leader" {
            news.push((
                Kind::Membership,
                format!("switches to the cluster {}", ids(&now.voters)),
            ));
        }
        if let Some(delta) = &now.log {
            let (lost, added) = replace_log(&mut was.log, delta);
            if about_logs && now.up {
                news.extend(lost.map(|entries| (Kind::Erase, format!("loses {entries}"))));
                if now.role == "leader" {
                    news.extend(added.map(|entries| (Kind::Log, format!("logs {entries}"))));
                } else {
                    received = added;
                }
            }
        }
        if now.snap > was.snap {
            // Whoever has the entry summarises its own log; whoever lacks it is being helped.
            let own = was.log.contains_key(&now.snap);
            was.log.retain(|&i, _| i > now.snap);
            if about_logs {
                let verb = if own {
                    "takes a"
                } else {
                    "installs the leader's"
                };
                news.push((
                    Kind::Snapshot,
                    format!("{verb} snapshot up to entry {}", now.snap),
                ));
            }
        }
        if about_logs && now.up && now.commit > was.commit && now.role == "leader" {
            news.push((Kind::Commit, format!("commits up to entry {}", now.commit)));
        }

        // A node that is down keeps its disk, not its role.
        was.up = now.up;
        was.role = if now.up { now.role } else { "" };
        was.term = now.term;
        was.vote = now.vote;
        was.commit = now.commit;
        was.snap = now.snap;
        was.voters.clone_from(&now.voters);
        // The weightiest piece of news names the line, the earliest of equals.
        let named = news.iter().rev().max_by_key(|(kind, _)| kind.weight());
        if let Some(&(kind, _)) = named {
            let told: Vec<String> = news.into_iter().map(|(_, text)| text).collect();
            let text = format!("n{} {}", now.n, told.join(", "));
            self.push(t, kind, text, vec![now.n]);
        }
        if let Some(entries) = received {
            self.receive(t, now.n, entries);
        }
    }

    fn receive(&mut self, t: u64, node: u64, what: String) {
        if let Some(Line {
            what: Happening::Reach { entries, nodes },
            ..
        }) = self.lines.last_mut()
        {
            if *entries == what {
                return nodes.push(node);
            }
        }
        let what = Happening::Reach {
            entries: what,
            nodes: vec![node],
        };
        self.lines.push(Line {
            t,
            kind: Kind::Log,
            op: None,
            what,
        });
    }

    /// The operation, if the account is about it.
    fn culprit(&self, id: u64) -> Option<&'a HistoryOp> {
        let involved = self.violation.is_some_and(|v| v.ops.contains(&id));
        self.history.iter().find(|op| involved && op.id == id)
    }

    fn observe_invoke(&mut self, t: u64, id: u64, to: u64) {
        let Some(op) = self.culprit(id) else { return };
        let asker = op.client;
        let first = self.invoked.insert(id);
        if !first {
            if let Some(Line {
                what: Happening::Retry { client, nodes },
                ..
            }) = self.lines.last_mut()
            {
                if *client == asker {
                    return nodes.push(to);
                }
            }
        }
        let what = if first {
            Happening::One {
                text: format!("client {asker} asks n{to} to {}", describe_op(&op.op)),
                nodes: vec![to],
            }
        } else {
            Happening::Retry {
                client: asker,
                nodes: vec![to],
            }
        };
        self.lines.push(Line {
            t,
            kind: Kind::Ask,
            op: Some(id),
            what,
        });
    }

    fn observe_return(&mut self, t: u64, id: u64) {
        let Some(op) = self.culprit(id) else { return };
        let node = op.answered_by.map_or("?".to_owned(), |n| n.to_string());
        let answer = op.ret.as_ref().map_or("nothing".to_owned(), describe_reply);
        let what = verb(&op.op);
        self.lines.push(Line {
            t,
            kind: Kind::Answer,
            op: Some(id),
            what: Happening::One {
                text: format!("n{node} answers client {}'s {what}: {answer}", op.client),
                nodes: op.answered_by.into_iter().collect(),
            },
        });
    }
}

/// Applies the change and describes the entries that went and those that came.
fn replace_log(
    log: &mut BTreeMap<u64, EntryLabel>,
    delta: &LogDelta,
) -> (Option<String>, Option<String>) {
    let old = log.split_off(&delta.from);
    log.extend((delta.from..).zip(delta.entries.iter().cloned()));
    let kept = (delta.from..)
        .zip(&delta.entries)
        .take_while(|(i, entry)| old.get(i) == Some(entry))
        .count();
    let lost: Vec<u64> = old.into_keys().skip(kept).collect();
    let lost = lost.first().zip(lost.last());
    let start = delta.from + kept as u64;
    let added = match &delta.entries[kept..] {
        [] => None,
        [EntryLabel { term, label }] => Some(format!("entry {start} of term {term} ({label})")),
        many => Some(span(start, start + many.len() as u64 - 1)),
    };
    (lost.map(|(&first, &last)| span(first, last)), added)
}

fn span(first: u64, last: u64) -> String {
    if first == last {
        format!("entry {first}")
    } else {
        format!("entries {first}-{last}")
    }
}

fn list<T: std::fmt::Display>(nodes: &[T]) -> String {
    let names: Vec<String> = nodes.iter().map(|n| format!("n{n}")).collect();
    names.join(", ")
}

fn ids<T: std::fmt::Display>(nodes: &[T]) -> String {
    format!("{{{}}}", list(nodes))
}

/// The nodes a fault acts on.
fn affected(fault: &Fault) -> Vec<u64> {
    match &fault.kind {
        FaultKind::Partition { group } => group.iter().map(|&n| n.into()).collect(),
        FaultKind::CutLink { from, to } => vec![(*from).into(), (*to).into()],
        FaultKind::Crash { node }
        | FaultKind::Pause { node }
        | FaultKind::ClockRate { node, .. }
        | FaultKind::Slow { node, .. }
        | FaultKind::AddNode { node }
        | FaultKind::RemoveNode { node } => vec![(*node).into()],
    }
}

/// A fault as a sentence, for its start or its end.
fn describe_fault(fault: &Fault, on: bool) -> String {
    let (starts, ends) = match &fault.kind {
        FaultKind::Crash { node } => (
            format!("n{node} loses power"),
            format!("n{node} gets its power back"),
        ),
        FaultKind::Partition { group } => (
            format!("{} is cut off from the others", ids(group)),
            format!("{} is reconnected", ids(group)),
        ),
        FaultKind::CutLink { from, to } => (
            format!("messages from n{from} to n{to} are lost from now on"),
            format!("messages from n{from} to n{to} get through again"),
        ),
        FaultKind::Pause { node } => (format!("n{node} freezes"), format!("n{node} runs again")),
        FaultKind::ClockRate { node, permille } => (
            format!(
                "n{node}'s clock runs at {}x speed",
                f64::from(*permille) / 1_000.0
            ),
            format!("n{node}'s clock runs normally again"),
        ),
        FaultKind::Slow { node, extra_us } => (
            format!(
                "n{node}'s messages take {} ms longer",
                f64::from(*extra_us) / 1_000.0
            ),
            format!("n{node}'s messages take no longer than others' again"),
        ),
        FaultKind::AddNode { node } => (
            format!("an operator asks for n{node} to be added"),
            format!("the request to add n{node} is over"),
        ),
        FaultKind::RemoveNode { node } => (
            format!("an operator asks for n{node} to be removed"),
            format!("the request to remove n{node} is over"),
        ),
    };
    if on {
        starts
    } else {
        ends
    }
}

fn describe_op(op: &Op) -> String {
    match op {
        Op::Get { key } => format!("read {key}"),
        Op::Put { key, value } => format!("set {key} to {value:?}"),
        Op::Append { key, value } => format!("append {value:?} to {key}"),
        Op::Cas { key, expect, value } => {
            format!("change {key} from {} to {value:?}", quoted(expect.as_ref()))
        }
        Op::Delete { key } => format!("delete {key}"),
    }
}

fn verb(op: &Op) -> &'static str {
    match op {
        Op::Get { .. } => "read",
        Op::Put { .. } => "put",
        Op::Append { .. } => "append",
        Op::Cas { .. } => "compare-and-swap",
        Op::Delete { .. } => "delete",
    }
}

fn describe_reply(reply: &Reply) -> String {
    match reply {
        Reply::Done => "done".to_owned(),
        Reply::Swapped(true) => "changed".to_owned(),
        Reply::Swapped(false) => "refused, it holds something else".to_owned(),
        Reply::Value(value) => quoted(value.as_ref()),
    }
}

fn quoted(value: Option<&String>) -> String {
    value.map_or("absent".to_owned(), |v| format!("{v:?}"))
}
