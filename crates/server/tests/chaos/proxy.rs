//! One direction of the network: a fixed address whose traffic can be interrupted.
//!
//! It also hides that a restarted server listens on a new port. Reusing ports would be a race
//! against everything else on the machine.
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Open,
    /// Holds back all bytes and delivers them later, like a network that is down for a while.
    /// Neither end is told.
    Stalled,
    /// Resets connections and refuses new ones.
    Severed,
    /// For good.
    Closed,
}

pub struct Proxy {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
}

struct State {
    mode: Mode,
    backend: Option<SocketAddr>,
    /// Both ends of every connection since the last cut.
    streams: Vec<TcpStream>,
}

impl Proxy {
    pub fn new() -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            mode: Mode::Open,
            backend: None,
            streams: Vec::new(),
        }));
        let shared = Arc::clone(&state);
        thread::spawn(move || accept(&listener, &shared));
        Proxy { address, state }
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn set_backend(&self, backend: Option<SocketAddr>) {
        lock(&self.state).backend = backend;
    }

    pub fn set_mode(&self, mode: Mode) {
        let mut state = lock(&self.state);
        state.mode = mode;
        if matches!(mode, Mode::Severed | Mode::Closed) {
            for stream in state.streams.drain(..) {
                // Fails if it is closed already.
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.set_mode(Mode::Closed);
        // Wakes the accepting thread up, so that it sees the mode.
        let _ = TcpStream::connect(self.address);
    }
}

fn accept(listener: &TcpListener, state: &Arc<Mutex<State>>) {
    for client in listener.incoming() {
        let (mode, backend) = {
            let state = lock(state);
            (state.mode, state.backend)
        };
        match (mode, backend, client) {
            (Mode::Closed, ..) => return,
            (Mode::Open | Mode::Stalled, Some(backend), Ok(client)) => {
                // The server may have been killed a moment ago. Then the client is dropped.
                if let Ok(server) = TcpStream::connect(backend) {
                    forward(client, server, state);
                }
            }
            _ => {}
        }
    }
}

fn forward(client: TcpStream, server: TcpStream, state: &Arc<Mutex<State>>) {
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    {
        let mut state = lock(state);
        if matches!(state.mode, Mode::Severed | Mode::Closed) {
            return;
        }
        let ends = [&client, &server].map(|stream| stream.try_clone().unwrap());
        state.streams.extend(ends);
    }
    for (mut from, mut to) in [
        (client.try_clone().unwrap(), server.try_clone().unwrap()),
        (server, client),
    ] {
        let state = Arc::clone(state);
        thread::spawn(move || {
            let mut buffer = [0; 16 << 10];
            while let Ok(n @ 1..) = from.read(&mut buffer) {
                while lock(&state).mode == Mode::Stalled {
                    thread::sleep(Duration::from_millis(2));
                }
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            // One side is gone, so the other should know.
            let _ = from.shutdown(Shutdown::Both);
            let _ = to.shutdown(Shutdown::Both);
        });
    }
}

/// A panicking test still has to be able to clean up.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}
