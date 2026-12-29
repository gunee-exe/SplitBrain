//! Breaks things, one after the other, and puts them back together.
use crate::cluster::Cluster;
use crate::proxy::Mode;
use crate::rng::Rng;
use sb_raft::NodeId;
use sb_server::client::Error;
use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Fault {
    KillLeader,
    KillAny,
    /// Every server at once. Only the disks remember anything.
    KillAll,
    /// The leader hears nobody and nobody hears it, but clients still talk to it.
    IsolateLeader,
    /// One direction between two servers. Its messages arrive late.
    StallLink,
    /// Clients lose their connections, and with them the answers to what they just asked.
    CutClients,
}

const FAULTS: [Fault; 6] = [
    Fault::KillLeader,
    Fault::KillAny,
    Fault::KillAll,
    Fault::IsolateLeader,
    Fault::StallLink,
    Fault::CutClients,
];

#[derive(Clone, Copy)]
pub enum Change {
    /// Launches the server first if it is not running.
    Add(NodeId),
    Remove(NodeId),
    RemoveLeader,
}

pub struct Nemesis {
    rng: Rng,
    pub kills: u32,
    pub leader_kills: u32,
    pub cuts: u32,
    pub changes: u32,
}

impl Nemesis {
    pub fn new(rng: Rng) -> Nemesis {
        Nemesis {
            rng,
            kills: 0,
            leader_kills: 0,
            cuts: 0,
            changes: 0,
        }
    }

    /// Goes on for `duration`, with the membership changes spread evenly over it. In the end
    /// everything runs and all links are open.
    pub fn rampage(&mut self, cluster: &mut Cluster, duration: Duration, changes: &[Change]) {
        let began = Instant::now();
        let mut changes = changes.iter().enumerate();
        let mut next_change = changes.next();
        let mut deck: Vec<Fault> = Vec::new();
        while began.elapsed() < duration || next_change.is_some() {
            if let Some((n, change)) = next_change {
                let parts = changes.len() as u32 + n as u32 + 2;
                if began.elapsed() >= duration * (n as u32 + 1) / parts {
                    self.reconfigure(cluster, *change);
                    next_change = changes.next();
                }
            }
            // Dealing from a deck rather than rolling dice: every kind gets its turn even in a
            // short run.
            if deck.is_empty() {
                deck = FAULTS.to_vec();
                self.rng.shuffle(&mut deck);
            }
            let fault = deck.pop().expect("refilled above");
            self.inflict(cluster, fault);
            self.pause(200, 600);
        }
    }

    fn inflict(&mut self, cluster: &mut Cluster, fault: Fault) {
        let servers = cluster.running();
        match fault {
            Fault::KillLeader => {
                let leader = cluster.wait_for_leader().id;
                self.leader_kills += 1;
                self.kill(cluster, &[leader], 200, 1000);
            }
            Fault::KillAny => {
                let victim = self.rng.pick(&servers);
                self.kill(cluster, &[victim], 0, 500);
            }
            Fault::KillAll => self.kill(cluster, &servers, 0, 100),
            Fault::IsolateLeader => {
                let leader = cluster.wait_for_leader().id;
                let mode = self.rng.pick(&[Mode::Stalled, Mode::Severed]);
                for &other in servers.iter().filter(|id| **id != leader) {
                    cluster.set_link(leader, other, mode);
                    cluster.set_link(other, leader, mode);
                }
                self.cuts += 1;
                self.pause(500, 1200);
                cluster.open_all_links();
            }
            Fault::StallLink => {
                let from = self.rng.pick(&servers);
                let others: Vec<_> = servers.into_iter().filter(|id| *id != from).collect();
                cluster.set_link(from, self.rng.pick(&others), Mode::Stalled);
                self.cuts += 1;
                self.pause(300, 1000);
                cluster.open_all_links();
            }
            Fault::CutClients => {
                for _ in 0..5 {
                    for &id in &servers {
                        cluster.set_front(id, Mode::Severed);
                        cluster.set_front(id, Mode::Open);
                    }
                    self.cuts += 1;
                    self.pause(20, 80);
                }
            }
        }
    }

    fn kill(&mut self, cluster: &mut Cluster, victims: &[NodeId], min_ms: u64, max_ms: u64) {
        for &id in victims {
            cluster.kill(id);
            self.kills += 1;
        }
        self.pause(min_ms, max_ms);
        for &id in victims {
            cluster.launch(id);
        }
    }

    fn reconfigure(&mut self, cluster: &mut Cluster, change: Change) {
        if let Change::Add(id) = change {
            if !cluster.running().contains(&id) {
                cluster.launch(id);
            }
        }
        let mut client = cluster.client();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let result = match change {
                Change::Add(id) => client.add_member(id),
                Change::Remove(id) => client.remove_member(id),
                Change::RemoveLeader => {
                    let leader = cluster.wait_for_leader().id;
                    client.remove_member(leader)
                }
            };
            match result {
                Ok(()) => break,
                // The new server may not have found the present leader yet.
                Err(Error::Refused(_)) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("cannot change the membership: {e}"),
            }
        }
        self.changes += 1;
    }

    fn pause(&mut self, min_ms: u64, max_ms: u64) {
        let ms = min_ms + self.rng.below(max_ms - min_ms + 1);
        thread::sleep(Duration::from_millis(ms));
    }
}

impl fmt::Display for Nemesis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} kills ({} aimed at the leader), {} cuts, {} membership changes",
            self.kills, self.leader_kills, self.cuts, self.changes
        )
    }
}
