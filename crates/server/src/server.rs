//! Putting the parts together.
use crate::args::ServerArgs;
use crate::connection::Acceptor;
use crate::disk::FileDisk;
use crate::identity::Identity;
use crate::link::Links;
use crate::log::Log;
use crate::node::{Event, Node};
use sb_raft::Bug;
use sb_replica::{Replica, ReplicaConfig};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
use std::thread;

/// In ticks of 10 ms. Followers give up on a leader after 0.3 to 0.6 s of silence, long enough to
/// sit out a slow fsync on either side.
const ELECTION_TICKS: u32 = 30;
const HEARTBEAT_TICKS: u32 = 5;
const MAX_BATCH: usize = 64;

/// Inputs waiting for the node thread. A few group commits' worth: more would only add latency.
const EVENT_QUEUE: usize = 1024;

/// A server that is recovered, connected and listening.
pub struct Server {
    node: Node,
    events: Receiver<Event>,
    address: SocketAddr,
}

impl Server {
    pub fn start(args: &ServerArgs) -> io::Result<Server> {
        let log = Log::new(args.id);
        for bug in args.bugs.iter() {
            let bug: Bug = bug;
            log.line(format_args!("DELIBERATELY BROKEN: {}", bug.name()));
        }

        let disk = FileDisk::open(&args.data)?;
        let identity = Identity {
            id: args.id,
            founding: args.founding(),
        }
        .claim(&disk)?;
        let config = ReplicaConfig {
            raft: sb_raft::Config {
                id: identity.id,
                initial_voters: identity.founding,
                election_ticks: ELECTION_TICKS,
                heartbeat_ticks: HEARTBEAT_TICKS,
                max_batch: MAX_BATCH,
                seed: RandomState::new().hash_one(args.id),
                bugs: args.bugs,
            },
            snapshot_every: args.snapshot_every,
        };
        let replica = Replica::open(config, disk)?;
        log.line(format_args!(
            "recovered: term {}, log {}..={}, snapshot at {}",
            replica.raft().term(),
            replica.raft().first_index(),
            replica.raft().last_index(),
            replica.snapshot_index()
        ));

        let listener = TcpListener::bind(&args.listen).map_err(|e| {
            io::Error::new(e.kind(), format!("cannot listen on {}: {e}", args.listen))
        })?;
        let address = listener.local_addr()?;
        if !address.ip().is_loopback() {
            log.line(format_args!(
                "WARNING: {address} is not a loopback address, and there is no authentication"
            ));
        }
        let advertise = args.advertise.clone().unwrap_or(address.to_string());
        let links = Links::new(args.id, advertise, &args.peers, log)?;

        let (sender, events) = sync_channel(EVENT_QUEUE);
        let acceptor = Arc::new(Acceptor::new(args.id, sender, log));
        thread::Builder::new()
            .name("accept".to_owned())
            .spawn(move || acceptor.run(listener))?;
        Ok(Server {
            node: Node::new(replica, links, log),
            events,
            address,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Serves on the calling thread. Returns only if it cannot go on, and then the process has
    /// to exit: other threads are still running, and only recovery can make sense of the disk.
    pub fn run(self) -> io::Result<()> {
        self.node.run(&self.events)
    }
}
