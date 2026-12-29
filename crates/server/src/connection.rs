//! Incoming connections: a reader thread for each, and a writer thread for clients.
use crate::dial::MAX_HANDSHAKE_FRAME;
use crate::frame::{MAX_CLIENT_FRAME, MAX_PEER_FRAME};
use crate::log::Log;
use crate::node::Event;
use crate::protocol::{receive, send, Answer, Greeting, Hello, Request, Response};
use sb_raft::NodeId;
use std::collections::BTreeMap;
use std::io::{self, BufReader, BufWriter, ErrorKind, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;
use std::time::Duration;

/// Beyond this many connections clients are turned away. Peers never are, or a crowd of clients
/// could keep the cluster from healing. Well below the 1024 files that a process may commonly have
/// open, because a server that cannot open the next log segment has to stop.
const MAX_CONNECTIONS: usize = 512;
/// For the handshake, and for a client to take the next piece of a response.
const TIMEOUT: Duration = Duration::from_secs(5);
/// A client that leaves this many responses unread is disconnected.
const UNREAD_RESPONSES: usize = 1024;

/// Where the answer to a request goes.
pub struct ReplyTo {
    req: u64,
    client: ClientHandle,
}

/// Kept with every request, for as long as that takes, which can be longer than the client waits.
/// So it must not keep the connection open.
#[derive(Clone)]
struct ClientHandle {
    /// `None` is the last thing that is sent.
    responses: SyncSender<Option<Response>>,
    stream: Weak<TcpStream>,
}

impl ReplyTo {
    /// Never waits.
    pub fn send(self, answer: Answer) {
        let req = self.req;
        let sent = self
            .client
            .responses
            .try_send(Some(Response { req, answer }));
        if let (Err(TrySendError::Full(_)), Some(stream)) = (sent, self.client.stream.upgrade()) {
            // Leaving out one response would keep the client waiting; this it will notice.
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

pub struct Acceptor {
    id: NodeId,
    events: SyncSender<Event>,
    log: Log,
    connections: AtomicUsize,
    /// The newest connection from each peer.
    peers: Mutex<BTreeMap<NodeId, Arc<TcpStream>>>,
}

impl Acceptor {
    pub fn new(id: NodeId, events: SyncSender<Event>, log: Log) -> Acceptor {
        Acceptor {
            id,
            events,
            log,
            connections: AtomicUsize::new(0),
            peers: Mutex::default(),
        }
    }

    pub fn run(self: Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming() {
            let accepted = stream.and_then(|stream| {
                let acceptor = Arc::clone(&self);
                thread::Builder::new()
                    .name("connection".to_owned())
                    .spawn(move || acceptor.serve(stream))
            });
            if let Err(e) = accepted {
                self.log
                    .line(format_args!("cannot accept a connection: {e}"));
                // Out of descriptors or threads: trying again at once would only burn CPU.
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    fn serve(&self, stream: TcpStream) {
        let stream = Arc::new(stream);
        self.connections.fetch_add(1, Ordering::Relaxed);
        let result = self.converse(&stream);
        self.connections.fetch_sub(1, Ordering::Relaxed);
        // Also ends the writer thread, if it is busy with this socket.
        let _ = stream.shutdown(Shutdown::Both);

        match result {
            Err(e) if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::Other) => {
                self.log.line(format_args!("dropped a connection: {e}"));
            }
            // The other end left, one way or another. That is how connections end.
            _ => {}
        }
    }

    fn converse(&self, stream: &Arc<TcpStream>) -> io::Result<()> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let mut reader = BufReader::new(&**stream);
        let Some(hello) = receive(&mut reader, MAX_HANDSHAKE_FRAME)? else {
            return Ok(());
        };
        if let Err(why) = self.check(&hello) {
            let refusal = Greeting::Refused(why.clone());
            send(&mut &**stream, &refusal, MAX_HANDSHAKE_FRAME)?;
            return Err(io::Error::other(why));
        }
        send(
            &mut &**stream,
            &Greeting::Welcome { id: self.id },
            MAX_HANDSHAKE_FRAME,
        )?;
        // From here on silence is normal.
        stream.set_read_timeout(None)?;
        match hello {
            Hello::Client => self.serve_client(reader, stream),
            Hello::Peer {
                from, advertise, ..
            } => {
                self.replace_older(from, stream);
                self.submit(Event::Introduce {
                    id: from,
                    address: advertise,
                })?;
                self.serve_peer(reader, from)
            }
        }
    }

    fn check(&self, hello: &Hello) -> Result<(), String> {
        match hello {
            Hello::Peer { from, to, .. } if *to != self.id => Err(format!(
                "server {from} was looking for server {to}, but this is server {}",
                self.id
            )),
            Hello::Peer { from, .. } if *from == self.id => {
                Err(format!("another server claims to be server {from}"))
            }
            Hello::Client if self.connections.load(Ordering::Relaxed) > MAX_CONNECTIONS => {
                Err("too many connections".to_owned())
            }
            _ => Ok(()),
        }
    }

    /// A peer opens a new connection only after giving up on the previous one. We may not have
    /// noticed that it is dead, and would keep a thread on it forever.
    fn replace_older(&self, peer: NodeId, stream: &Arc<TcpStream>) {
        let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(older) = peers.insert(peer, Arc::clone(stream)) {
            let _ = older.shutdown(Shutdown::Both);
        }
    }

    fn serve_peer(&self, mut reader: BufReader<&TcpStream>, from: NodeId) -> io::Result<()> {
        while let Some(msg) = receive(&mut reader, MAX_PEER_FRAME)? {
            self.submit(Event::Peer { from, msg })?;
        }
        Ok(())
    }

    fn serve_client(
        &self,
        mut reader: BufReader<&TcpStream>,
        stream: &Arc<TcpStream>,
    ) -> io::Result<()> {
        let (responses, queue) = sync_channel(UNREAD_RESPONSES);
        let client = ClientHandle {
            responses,
            stream: Arc::downgrade(stream),
        };
        let stream = Arc::clone(stream);
        thread::Builder::new()
            .name("responses".to_owned())
            .spawn(move || {
                // Either way there is nothing left to say, and the reader has to find out.
                let _ = write_responses(&stream, &queue);
                let _ = stream.shutdown(Shutdown::Both);
            })?;
        let result = self.take_requests(&mut reader, &client);
        // If there is no room for this, the writer has something to write, and that will fail as
        // the connection is about to be shut down.
        let _ = client.responses.try_send(None);
        result
    }

    fn take_requests(
        &self,
        reader: &mut BufReader<&TcpStream>,
        client: &ClientHandle,
    ) -> io::Result<()> {
        while let Some(Request { req, call }) = receive(reader, MAX_CLIENT_FRAME)? {
            let client = client.clone();
            self.submit(Event::Call {
                call,
                reply_to: ReplyTo { req, client },
            })?;
        }
        Ok(())
    }

    /// Waits while the node is busy. Then the socket fills up too, and the sender has to wait
    /// (a client) or drop (a peer).
    fn submit(&self, event: Event) -> io::Result<()> {
        self.events
            .send(event)
            .map_err(|_| ErrorKind::BrokenPipe.into())
    }
}

/// Writes responses until a `None` or until the connection fails.
fn write_responses(stream: &TcpStream, queue: &Receiver<Option<Response>>) -> io::Result<()> {
    let mut writer = BufWriter::new(stream);
    while let Ok(Some(first)) = queue.recv() {
        send(&mut writer, &first, MAX_PEER_FRAME)?;
        for response in queue.try_iter() {
            let Some(response) = response else {
                return writer.flush();
            };
            send(&mut writer, &response, MAX_PEER_FRAME)?;
        }
        writer.flush()?;
    }
    Ok(())
}
