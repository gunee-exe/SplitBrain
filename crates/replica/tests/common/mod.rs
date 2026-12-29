//! A cluster in lockstep: messages are delivered in order, unless a link is cut.
#![allow(dead_code)] // each test binary uses a part of this
use sb_kv::{Command, Op, Reply};
use sb_raft::{BugSet, Config, Membership, Message, NodeId, Role};
use sb_replica::{ClientResult, Input, Output, Replica, ReplicaConfig};
use sb_storage::{Disk, MemDisk};
use std::collections::{BTreeSet, VecDeque};

pub fn config(id: NodeId, nodes: u64, bugs: BugSet, snapshot_every: u64) -> ReplicaConfig {
    ReplicaConfig {
        raft: Config {
            id,
            initial_voters: Membership {
                voters: (1..=nodes).collect(),
            },
            election_ticks: 10,
            heartbeat_ticks: 2,
            max_batch: 64,
            seed: 7 + id,
            bugs,
        },
        snapshot_every,
    }
}

pub fn append(client: u64, seq: u64, value: &str) -> Command {
    let (key, value) = ("k".to_owned(), value.to_owned());
    Command {
        client,
        seq,
        op: Op::Append { key, value },
    }
}

pub fn get() -> Command {
    Command {
        client: 99,
        seq: 1,
        op: Op::Get { key: "k".into() },
    }
}

/// Feeds one input to a replica the way a host must.
pub fn drive<D: Disk>(replica: &mut Replica<D>, input: Input) -> Output {
    let out = replica.handle(input).unwrap();
    if out.needs_sync {
        replica.disk_mut().sync().unwrap();
        replica.synced().unwrap();
    }
    out
}

pub struct Cluster {
    pub replicas: Vec<Replica<MemDisk>>,
    pub replies: Vec<(u64, ClientResult)>,
    pub isolated: BTreeSet<NodeId>,
    in_transit: VecDeque<(NodeId, NodeId, Message)>,
}

impl Cluster {
    pub fn new(nodes: u64, bugs: BugSet, snapshot_every: u64) -> Self {
        let open = |id| {
            Replica::open(config(id, nodes, bugs, snapshot_every), MemDisk::default()).unwrap()
        };
        Cluster {
            replicas: (1..=nodes).map(open).collect(),
            replies: Vec::new(),
            isolated: BTreeSet::new(),
            in_transit: VecDeque::new(),
        }
    }

    pub fn replica(&mut self, id: NodeId) -> &mut Replica<MemDisk> {
        &mut self.replicas[id as usize - 1]
    }

    /// Hands `input` to `id` without delivering the messages it causes.
    pub fn input(&mut self, id: NodeId, input: Input) {
        let out = drive(self.replica(id), input);
        self.replies.extend(out.replies);
        self.in_transit
            .extend(out.messages.into_iter().map(|(to, m)| (id, to, m)));
    }

    pub fn settle(&mut self) {
        while let Some((from, to, msg)) = self.in_transit.pop_front() {
            if !self.isolated.contains(&from) && !self.isolated.contains(&to) {
                self.input(to, Input::Peer { from, msg });
            }
        }
    }

    pub fn tick(&mut self) {
        for id in 1..=self.replicas.len() as u64 {
            self.input(id, Input::Tick);
            self.settle();
        }
    }

    pub fn leader(&self) -> Option<NodeId> {
        let leaders = self.replicas.iter().map(|r| r.raft());
        leaders
            .filter(|r| r.role() == Role::Leader)
            .max_by_key(|r| r.term())
            .map(|r| r.id())
    }

    /// Ticks until somebody other than the isolated nodes leads.
    pub fn elect(&mut self) -> NodeId {
        for _ in 0..200 {
            self.tick();
            if let Some(id) = self.leader().filter(|id| !self.isolated.contains(id)) {
                return id;
            }
        }
        panic!("no leader after 200 ticks");
    }

    /// Sends a request to `id` and returns the answers it caused so far.
    pub fn request(&mut self, id: NodeId, req: u64, cmd: Command) -> Vec<ClientResult> {
        self.input(id, Input::Client { req, cmd });
        self.settle();
        self.answers(req)
    }

    pub fn answers(&self, req: u64) -> Vec<ClientResult> {
        let mine = self.replies.iter().filter(|(r, _)| *r == req);
        mine.map(|(_, result)| result.clone()).collect()
    }
}

pub fn value(v: &str) -> Vec<ClientResult> {
    vec![ClientResult::Ok(Reply::Value(Some(v.to_owned())))]
}

pub fn done() -> Vec<ClientResult> {
    vec![ClientResult::Ok(Reply::Done)]
}
