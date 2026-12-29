//! A blocking client: finds the leader, retries, and never applies a command twice.
use crate::args::Addresses;
use crate::dial::dial;
use crate::frame::{MAX_CLIENT_FRAME, MAX_PEER_FRAME};
use crate::protocol::{receive, send, Answer, Call, Hello, Request, Response, Status};
use sb_kv::{Command, Op, Reply};
use sb_raft::NodeId;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufReader, ErrorKind};
use std::net::TcpStream;
use std::ops::Bound::{Excluded, Unbounded};
use std::thread;
use std::time::{Duration, Instant};

const MIN_PAUSE: Duration = Duration::from_millis(5);
const MAX_PAUSE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// For one server to answer, before another is tried.
    pub attempt: Duration,
    /// For the whole call. No attempt starts after it, but the last one may outlast it.
    pub total: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            attempt: Duration::from_secs(1),
            total: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Time ran out. **The outcome is unknown**: the command may have taken effect, may still do
    /// so, or may never. The text says what went wrong last.
    Unanswered(String),
    /// The request was understood and turned down, and had no effect.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unanswered(last) => write!(f, "no answer, outcome unknown ({last})"),
            Error::Refused(why) => write!(f, "refused: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// One session with the cluster, executing one command at a time.
pub struct Client {
    id: u64,
    /// Of the latest command. Servers recognise a retry by its `(id, seq)`.
    seq: u64,
    servers: Addresses,
    timeouts: Timeouts,
    /// The server to try next.
    target: NodeId,
    connection: Option<Connection>,
    retries: u64,
}

impl Client {
    /// # Panics
    /// If `servers` is empty.
    pub fn new(servers: Addresses, timeouts: Timeouts) -> Client {
        let target = *servers.keys().next().expect("at least one server");
        Client {
            // Random keys straight from the operating system, so that ids do not repeat across
            // processes: a repeated id would have its commands mistaken for retries.
            id: RandomState::new().hash_one(0),
            seq: 0,
            servers,
            timeouts,
            target,
            connection: None,
            retries: 0,
        }
    }

    pub fn execute(&mut self, op: Op) -> Result<Reply, Error> {
        self.seq += 1;
        self.call_leader(&Call::Execute(Command {
            client: self.id,
            seq: self.seq,
            op,
        }))
    }

    /// Adds a server that was started with `--join`. Succeeds if it is a member already.
    pub fn add_member(&mut self, id: NodeId) -> Result<(), Error> {
        self.call_leader(&Call::AddMember(id)).map(drop)
    }

    pub fn remove_member(&mut self, id: NodeId) -> Result<(), Error> {
        self.call_leader(&Call::RemoveMember(id)).map(drop)
    }

    /// Asks one server about itself. Tries once.
    pub fn status(&self, server: NodeId) -> io::Result<Status> {
        let mut connection = self.connect(server)?;
        match connection.exchange(&Call::Status)? {
            Answer::Status(status) => Ok(status),
            other => Err(unexpected(&other)),
        }
    }

    /// Attempts beyond the first, over all calls so far.
    pub fn retries(&self) -> u64 {
        self.retries
    }

    /// Repeats `call`, unchanged, until the leader gives a definite answer.
    fn call_leader(&mut self, call: &Call) -> Result<Reply, Error> {
        let deadline = Instant::now() + self.timeouts.total;
        // The first hint is usually right and followed at once.
        let mut pause = Duration::ZERO;
        loop {
            let problem = match self.attempt(call) {
                Ok(Answer::Done(reply)) => return Ok(reply),
                Ok(Answer::Refused(why)) => return Err(Error::Refused(why)),
                Ok(Answer::Busy) => "another membership change is in progress".to_owned(),
                Ok(Answer::NotLeader { hint }) => self.follow(hint),
                Ok(other) => self.give_up_on_target(&unexpected(&other)),
                // Too large, in every attempt alike.
                Err(e) if e.kind() == ErrorKind::InvalidInput => {
                    return Err(Error::Refused(e.to_string()));
                }
                Err(e) => self.give_up_on_target(&e),
            };
            if Instant::now() + pause >= deadline {
                return Err(Error::Unanswered(problem));
            }
            thread::sleep(pause);
            pause = (pause * 2).clamp(MIN_PAUSE, MAX_PAUSE);
            self.retries += 1;
        }
    }

    fn attempt(&mut self, call: &Call) -> io::Result<Answer> {
        if self.connection.is_none() {
            // Whatever is wrong with this address, it says nothing about the command, which another
            // server may have received already. Only `exchange` can find fault with that.
            let connected = self.connect(self.target);
            self.connection =
                Some(connected.map_err(|e| io::Error::new(ErrorKind::NotConnected, e))?);
        }
        let connection = self.connection.as_mut().expect("connected above");
        connection.exchange(call)
    }

    fn connect(&self, server: NodeId) -> io::Result<Connection> {
        let address = self.servers.get(&server).ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("server {server} is not listed"),
            )
        })?;
        let stream = dial(address, &Hello::Client, server, self.timeouts.attempt)?;
        Ok(Connection {
            stream: BufReader::new(stream),
            last_req: 0,
        })
    }

    /// Goes where the hint points, or on to the next server. Returns what to tell the user should
    /// time run out now.
    fn follow(&mut self, hint: Option<NodeId>) -> String {
        match hint {
            Some(leader) if self.servers.contains_key(&leader) => {
                if leader != self.target {
                    self.connection = None;
                    self.target = leader;
                }
                format!("server {leader} was said to lead")
            }
            Some(stranger) => {
                self.try_next_server();
                format!("server {stranger} leads, but its address was not given")
            }
            None => {
                self.try_next_server();
                "there is no leader".to_owned()
            }
        }
    }

    fn give_up_on_target(&mut self, error: &io::Error) -> String {
        let problem = format!("server {}: {error}", self.target);
        self.try_next_server();
        problem
    }

    /// Drops the connection, too: an answer to this attempt may still arrive on it.
    fn try_next_server(&mut self) {
        self.connection = None;
        let mut after = self.servers.range((Excluded(self.target), Unbounded));
        let next = after.next().or(self.servers.iter().next());
        self.target = *next.expect("checked by `new`").0;
    }
}

struct Connection {
    stream: BufReader<TcpStream>,
    last_req: u64,
}

impl Connection {
    fn exchange(&mut self, call: &Call) -> io::Result<Answer> {
        self.last_req += 1;
        let request = Request {
            req: self.last_req,
            call: call.clone(),
        };
        send(self.stream.get_mut(), &request, MAX_CLIENT_FRAME)?;
        // The limit for peers, since values can grow beyond what fits into one request.
        let response: Response =
            receive(&mut self.stream, MAX_PEER_FRAME)?.ok_or(ErrorKind::ConnectionReset)?;
        if response.req != self.last_req {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "answer to another request",
            ));
        }
        Ok(response.answer)
    }
}

fn unexpected(answer: &Answer) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!("unexpected answer {answer:?}"),
    )
}
