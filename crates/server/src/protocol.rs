//! What travels inside the frames.
//!
//! Every connection starts with a [`Hello`] from the side that opened it and a [`Greeting`] in
//! return. After that a client sends [`Request`]s and gets [`Response`]s, in any order. A
//! connection between servers carries raft messages from the one that opened it to the other,
//! nothing else, so a pair of servers keeps two of them.
use crate::frame::{read_frame, write_frame};
use sb_kv::wire::{Reader, Result, Writer};
use sb_kv::{CodecError, Command, Reply};
use sb_raft::{Index, Message, NodeId, Role, Term};
use sb_storage::codec;
use std::io::{self, ErrorKind, Read, Write};

const MAGIC: &[u8; 4] = b"SPBR";
const VERSION: u8 = 1;

/// A type that fills a frame of its own.
pub trait Wire: Sized {
    fn encode(&self) -> Vec<u8>;
    /// Accepts exactly what `encode` produces.
    fn decode(bytes: &[u8]) -> Result<Self>;
}

pub fn send<T: Wire>(w: &mut impl Write, value: &T, limit: usize) -> io::Result<()> {
    write_frame(w, &value.encode(), limit)
}

/// `None` if the other side closed the connection.
pub fn receive<T: Wire>(r: &mut impl Read, limit: usize) -> io::Result<Option<T>> {
    read_frame(r, limit)?
        .map(|bytes| T::decode(&bytes))
        .transpose()
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hello {
    Client,
    Peer {
        from: NodeId,
        /// Whom the sender believes to have reached: a mix-up of addresses must not go unnoticed.
        to: NodeId,
        /// Where the sender can be reached. This is how a cluster learns the address of a server
        /// that joins it.
        advertise: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Greeting {
    Welcome { id: NodeId },
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Chosen by the client, comes back in the response.
    pub req: u64,
    pub call: Call,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Execute(Command),
    /// Answered by any server about itself, without asking the others.
    Status,
    AddMember(NodeId),
    RemoveMember(NodeId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub req: u64,
    pub answer: Answer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Done(Reply),
    /// The request may still take effect: repeat it with the same `(client, seq)`.
    NotLeader {
        hint: Option<NodeId>,
    },
    /// A membership change has to wait for another one.
    Busy,
    Status(Status),
    /// Repeating the request will not help.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub id: NodeId,
    pub role: Role,
    pub term: Term,
    pub leader: Option<NodeId>,
    pub commit: Index,
    pub applied: Index,
    /// The last log entry covered by the newest snapshot.
    pub snapshot: Index,
    pub members: Vec<NodeId>,
}

impl Wire for Message {
    fn encode(&self) -> Vec<u8> {
        codec::encode_message(self)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        codec::decode_message(bytes)
    }
}

impl Wire for Hello {
    fn encode(&self) -> Vec<u8> {
        encode(|w| {
            w.raw(MAGIC);
            w.u8(VERSION);
            match self {
                Hello::Client => w.u8(0),
                Hello::Peer {
                    from,
                    to,
                    advertise,
                } => {
                    w.u8(1);
                    w.u64(*from);
                    w.u64(*to);
                    w.str(advertise);
                }
            }
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        Reader::decode_all(bytes, |r| {
            if r.raw(MAGIC.len())? != MAGIC {
                return Err(CodecError::BadMagic);
            }
            match r.u8()? {
                VERSION => {}
                other => return Err(CodecError::UnsupportedVersion(other)),
            }
            match r.u8()? {
                0 => Ok(Hello::Client),
                1 => Ok(Hello::Peer {
                    from: r.u64()?,
                    to: r.u64()?,
                    advertise: r.string()?,
                }),
                tag => Err(invalid("hello", tag)),
            }
        })
    }
}

impl Wire for Greeting {
    fn encode(&self) -> Vec<u8> {
        encode(|w| match self {
            Greeting::Welcome { id } => {
                w.u8(0);
                w.u64(*id);
            }
            Greeting::Refused(why) => {
                w.u8(1);
                w.str(why);
            }
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        Reader::decode_all(bytes, |r| match r.u8()? {
            0 => Ok(Greeting::Welcome { id: r.u64()? }),
            1 => Ok(Greeting::Refused(r.string()?)),
            tag => Err(invalid("greeting", tag)),
        })
    }
}

impl Wire for Request {
    fn encode(&self) -> Vec<u8> {
        encode(|w| {
            w.u64(self.req);
            match &self.call {
                Call::Execute(cmd) => {
                    w.u8(0);
                    w.bytes(&codec::encode_command(cmd));
                }
                Call::Status => w.u8(1),
                Call::AddMember(id) => {
                    w.u8(2);
                    w.u64(*id);
                }
                Call::RemoveMember(id) => {
                    w.u8(3);
                    w.u64(*id);
                }
            }
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        Reader::decode_all(bytes, |r| {
            Ok(Request {
                req: r.u64()?,
                call: match r.u8()? {
                    0 => Call::Execute(codec::decode_command(r.bytes()?)?),
                    1 => Call::Status,
                    2 => Call::AddMember(r.u64()?),
                    3 => Call::RemoveMember(r.u64()?),
                    tag => return Err(invalid("call", tag)),
                },
            })
        })
    }
}

impl Wire for Response {
    fn encode(&self) -> Vec<u8> {
        encode(|w| {
            w.u64(self.req);
            match &self.answer {
                Answer::Done(reply) => {
                    w.u8(0);
                    w.reply(reply);
                }
                Answer::NotLeader { hint } => {
                    w.u8(1);
                    w.option(*hint, Writer::u64);
                }
                Answer::Busy => w.u8(2),
                Answer::Status(status) => {
                    w.u8(3);
                    put_status(w, status);
                }
                Answer::Refused(why) => {
                    w.u8(4);
                    w.str(why);
                }
            }
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        Reader::decode_all(bytes, |r| {
            Ok(Response {
                req: r.u64()?,
                answer: match r.u8()? {
                    0 => Answer::Done(r.reply()?),
                    1 => Answer::NotLeader {
                        hint: r.option(Reader::u64)?,
                    },
                    2 => Answer::Busy,
                    3 => Answer::Status(status(r)?),
                    4 => Answer::Refused(r.string()?),
                    tag => return Err(invalid("answer", tag)),
                },
            })
        })
    }
}

fn put_status(w: &mut Writer, status: &Status) {
    w.u64(status.id);
    w.u8(match status.role {
        Role::Follower => 0,
        Role::PreCandidate => 1,
        Role::Candidate => 2,
        Role::Leader => 3,
    });
    w.u64(status.term);
    w.option(status.leader, Writer::u64);
    w.u64(status.commit);
    w.u64(status.applied);
    w.u64(status.snapshot);
    w.count(status.members.len());
    for id in &status.members {
        w.u64(*id);
    }
}

fn status(r: &mut Reader) -> Result<Status> {
    Ok(Status {
        id: r.u64()?,
        role: match r.u8()? {
            0 => Role::Follower,
            1 => Role::PreCandidate,
            2 => Role::Candidate,
            3 => Role::Leader,
            tag => return Err(invalid("role", tag)),
        },
        term: r.u64()?,
        leader: r.option(Reader::u64)?,
        commit: r.u64()?,
        applied: r.u64()?,
        snapshot: r.u64()?,
        members: (0..r.count(8)?).map(|_| r.u64()).collect::<Result<_>>()?,
    })
}

fn encode(put: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::default();
    put(&mut w);
    w.into_bytes()
}

fn invalid(what: &'static str, tag: u8) -> CodecError {
    CodecError::InvalidTag { what, tag }
}
