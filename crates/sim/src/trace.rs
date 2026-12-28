//! What the web UI replays. Field names are a contract; see docs/DESIGN.md.
use crate::queue::Micros;
use sb_kv::Op;
use sb_raft::{Entry, Index, Message, NodeId, Payload, Role, Term};
use sb_storage::codec;
use serde::ser::SerializeTuple;
use serde::{Serialize, Serializer};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceEvent {
    pub t: Micros,
    #[serde(flatten)]
    pub what: TraceKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "k", rename_all = "kebab-case")]
pub enum TraceKind {
    /// Emitted when anything in it changed.
    Node(NodeTrace),
    Send {
        id: u64,
        from: NodeId,
        to: NodeId,
        #[serde(rename = "type")]
        kind: &'static str,
        term: Term,
        info: String,
        /// `None`: lost on the way. A message that is due to arrive can still be dropped then,
        /// because the receiver is down or a partition has started; a `drop` event says so.
        arrive: Option<Micros>,
    },
    Recv {
        id: u64,
    },
    Drop {
        id: u64,
        why: DropReason,
    },
    Fault {
        i: usize,
        on: bool,
    },
    /// One per attempt: a retried operation is invoked again, usually at another node.
    Invoke {
        op: u64,
        client: u64,
        to: NodeId,
    },
    Return {
        op: u64,
    },
    Violation {
        rule: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NodeTrace {
    pub n: NodeId,
    pub up: bool,
    pub role: &'static str,
    pub term: Term,
    pub vote: Option<NodeId>,
    pub commit: Index,
    pub applied: Index,
    pub snap: Index,
    pub voters: Vec<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<LogDelta>,
}

/// Replaces the log from index `from` on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogDelta {
    pub from: Index,
    pub entries: Vec<EntryLabel>,
}

/// Serialised as `[term, "label"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryLabel {
    pub term: Term,
    pub label: String,
}

impl Serialize for EntryLabel {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut pair = s.serialize_tuple(2)?;
        pair.serialize_element(&self.term)?;
        pair.serialize_element(&self.label)?;
        pair.end()
    }
}

impl From<&Entry> for EntryLabel {
    fn from(entry: &Entry) -> Self {
        let label = match &entry.payload {
            Payload::Noop => "noop".to_owned(),
            Payload::Config(_) => "config".to_owned(),
            Payload::Command(bytes) => match codec::decode_command(bytes) {
                Ok(cmd) => op_label(&cmd.op),
                Err(_) => "corrupt".to_owned(),
            },
        };
        EntryLabel {
            term: entry.term,
            label,
        }
    }
}

fn op_label(op: &Op) -> String {
    match op {
        Op::Get { key } => format!("get {key}"),
        Op::Put { key, value } => format!("{key}={value}"),
        Op::Append { key, value } => format!("{key}+={value}"),
        Op::Cas { key, value, .. } => format!("{key}?={value}"),
        Op::Delete { key } => format!("del {key}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DropReason {
    Loss,
    Partition,
    /// The receiver is down, or lost power with the message still unread.
    Down,
    /// The receive buffer of a paused (or long-stalled) process overflowed.
    Paused,
}

pub(crate) fn role_name(role: Role) -> &'static str {
    match role {
        Role::Follower => "follower",
        Role::PreCandidate => "pre-candidate",
        Role::Candidate => "candidate",
        Role::Leader => "leader",
    }
}

/// `(type, term, info)` of a `send` event.
pub(crate) fn describe(msg: &Message) -> (&'static str, Term, String) {
    let pre_label = |pre: &bool| if *pre { "pre " } else { "" };
    match msg {
        Message::Vote {
            term,
            last_index,
            last_term,
            pre,
        } => {
            let info = format!("{}log ends at {last_index}@{last_term}", pre_label(pre));
            ("vote", *term, info)
        }
        Message::VoteReply { term, granted, pre } => {
            let answer = if *granted { "granted" } else { "refused" };
            ("vote-reply", *term, format!("{}{answer}", pre_label(pre)))
        }
        Message::Append {
            term,
            prev_index,
            prev_term,
            entries,
            commit,
            ..
        } => {
            let what = match entries.as_slice() {
                [] => "heartbeat".to_owned(),
                [only] => format!("entry {}", only.index),
                [first, .., last] => format!("entries {}-{}", first.index, last.index),
            };
            let info = format!("{what} after {prev_index}@{prev_term}, commit {commit}");
            ("append", *term, info)
        }
        Message::AppendReply {
            term,
            success,
            match_index,
            ..
        } => {
            let info = if *success {
                format!("matches up to {match_index}")
            } else {
                format!("rejected, retry after {match_index}")
            };
            ("append-reply", *term, info)
        }
        Message::InstallSnapshot { term, snapshot, .. } => {
            let meta = &snapshot.meta;
            let info = format!("up to {}@{}", meta.last_index, meta.last_term);
            ("snapshot", *term, info)
        }
    }
}
