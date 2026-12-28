//! Opening a connection, as a client or as a peer.
use crate::protocol::{receive, send, Greeting, Hello};
use sb_raft::NodeId;
use std::io::{self, ErrorKind};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Far more than a handshake needs. It is what a stranger may send before we know who it is.
pub const MAX_HANDSHAKE_FRAME: usize = 4096;

/// Connects, introduces us and returns the connection if `expected` answers. `timeout` stays in
/// force for every single read and write on it.
pub fn dial(
    address: &str,
    hello: &Hello,
    expected: NodeId,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let mut stream = connect(address, timeout)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    send(&mut stream, hello, MAX_HANDSHAKE_FRAME)?;
    match receive(&mut stream, MAX_HANDSHAKE_FRAME)? {
        Some(Greeting::Welcome { id }) if id == expected => Ok(stream),
        Some(Greeting::Welcome { id }) => Err(io::Error::other(format!(
            "{address} is server {id}, not {expected}"
        ))),
        Some(Greeting::Refused(why)) => Err(io::Error::other(format!("refused: {why}"))),
        None => Err(ErrorKind::ConnectionReset.into()),
    }
}

fn connect(address: &str, timeout: Duration) -> io::Result<TcpStream> {
    let mut last = io::Error::new(ErrorKind::NotFound, format!("{address} has no address"));
    for resolved in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&resolved, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}
