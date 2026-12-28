//! Outgoing connections to the other servers, one thread each.
//!
//! Raft expects messages to get lost, so a link never makes the node thread wait and never
//! stores anything for later: what cannot be sent now is dropped.
use crate::args::Addresses;
use crate::dial::dial;
use crate::frame::MAX_PEER_FRAME;
use crate::log::Log;
use crate::protocol::{send, Hello};
use sb_raft::{Message, NodeId};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::{self, ErrorKind, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

/// A leader has at most 8 batches of 64 entries under way to a follower. In the worst case, one
/// entry per message, they fit with room for heartbeats.
const QUEUE: usize = 1024;
/// How long a peer may refuse to take any bytes before the connection is given up.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How often an idle link checks that its connection still exists.
const IDLE_CHECK: Duration = Duration::from_millis(100);
const MIN_PAUSE: Duration = Duration::from_millis(20);
const MAX_PAUSE: Duration = Duration::from_millis(500);
/// Messages are gathered up to this size before they are written.
const WRITE_SIZE: usize = 64 << 10;

/// Links to every server whose address is known, member or not.
pub struct Links {
    id: NodeId,
    advertise: String,
    log: Log,
    links: BTreeMap<NodeId, Link>,
}

struct Link {
    queue: SyncSender<Message>,
    shared: Arc<Shared>,
    /// The address is from the peer itself rather than from the command line.
    learned: bool,
}

struct Shared {
    address: Mutex<String>,
    connected: AtomicBool,
}

impl Links {
    pub fn new(id: NodeId, advertise: String, peers: &Addresses, log: Log) -> io::Result<Links> {
        let mut links = Links {
            id,
            advertise,
            log,
            links: BTreeMap::new(),
        };
        for (&peer, address) in peers.iter().filter(|(peer, _)| **peer != id) {
            links.open(peer, address.clone(), false)?;
        }
        Ok(links)
    }

    /// A peer said where it can be reached. The command line knows better if it says anything.
    pub fn introduce(&mut self, peer: NodeId, address: String) -> io::Result<()> {
        match self.links.get(&peer) {
            None => self.open(peer, address, true),
            Some(link) => {
                if link.learned {
                    *lock(&link.shared.address) = address;
                }
                Ok(())
            }
        }
    }

    pub fn knows(&self, peer: NodeId) -> bool {
        self.links.contains_key(&peer)
    }

    pub fn send(&self, to: NodeId, msg: Message) {
        if let Some(link) = self.links.get(&to) {
            // Without a connection even queueing would do harm: the peer would be greeted with
            // news from long ago, and a queue full of snapshots takes a lot of memory.
            if link.shared.connected.load(Ordering::Relaxed) {
                // Full: the peer is slow, and dropping is the point.
                let _ = link.queue.try_send(msg);
            }
        }
    }

    fn open(&mut self, peer: NodeId, address: String, learned: bool) -> io::Result<()> {
        let (queue, messages) = sync_channel(QUEUE);
        let shared = Arc::new(Shared {
            address: Mutex::new(address),
            connected: AtomicBool::new(false),
        });
        let worker = Worker {
            peer,
            hello: Hello::Peer {
                from: self.id,
                to: peer,
                advertise: self.advertise.clone(),
            },
            messages,
            shared: Arc::clone(&shared),
            log: self.log,
        };
        thread::Builder::new()
            .name(format!("link-{peer}"))
            .spawn(move || worker.run())?;
        let link = Link {
            queue,
            shared,
            learned,
        };
        self.links.insert(peer, link);
        Ok(())
    }
}

struct Worker {
    peer: NodeId,
    hello: Hello,
    messages: Receiver<Message>,
    shared: Arc<Shared>,
    log: Log,
}

impl Worker {
    fn run(self) {
        let peer = self.peer;
        let mut pause = MIN_PAUSE;
        let mut reported = false;
        loop {
            let address = lock(&self.shared.address).clone();
            match dial(&address, &self.hello, peer, TIMEOUT) {
                Ok(stream) => {
                    self.log
                        .line(format_args!("connected to server {peer} at {address}"));
                    (pause, reported) = (MIN_PAUSE, false);
                    // Left over from the previous connection.
                    while self.messages.try_recv().is_ok() {}
                    self.shared.connected.store(true, Ordering::Relaxed);
                    let Err(why) = self.forward(&stream);
                    self.shared.connected.store(false, Ordering::Relaxed);
                    self.log.line(format_args!("lost server {peer}: {why}"));
                }
                // Once is enough for a server that stays away.
                Err(why) if !reported => {
                    self.log.line(format_args!(
                        "cannot reach server {peer} at {address}, will keep trying: {why}"
                    ));
                    reported = true;
                }
                Err(_) => {}
            }
            thread::sleep(pause);
            pause = (pause * 2).min(MAX_PAUSE);
        }
    }

    /// Sends messages until the connection fails.
    fn forward(&self, mut stream: &TcpStream) -> io::Result<Infallible> {
        loop {
            let first = match self.messages.recv_timeout(IDLE_CHECK) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("the node thread is gone"))
                }
            };
            check_open(stream)?;
            let mut buffer = Vec::new();
            for msg in first
                .into_iter()
                .chain(self.messages.try_iter().take(QUEUE))
            {
                if let Err(e) = send(&mut buffer, &msg, MAX_PEER_FRAME) {
                    let peer = self.peer;
                    self.log
                        .line(format_args!("cannot send to server {peer}: {e}"));
                }
                if buffer.len() >= WRITE_SIZE {
                    stream.write_all(&buffer)?;
                    buffer.clear();
                }
            }
            stream.write_all(&buffer)?;
        }
    }
}

/// The first write to a connection closed by the other end succeeds, and its data is lost. After
/// a restart of the peer that would be a vote request, costing a whole election timeout.
fn check_open(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let peeked = stream.peek(&mut [0]);
    stream.set_nonblocking(false)?;
    match peeked {
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
        Ok(0) => Err(io::Error::other("closed by the other end")),
        Ok(_) => Err(io::Error::other("unexpected data")),
    }
}

/// The address is replaced as a whole, so it is intact even if a holder panicked.
fn lock(address: &Mutex<String>) -> std::sync::MutexGuard<'_, String> {
    address.lock().unwrap_or_else(PoisonError::into_inner)
}
