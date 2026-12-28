//! The network: loss, duplication, latency (hence reordering), cuts and slow nodes.
use crate::dice::{Dice, Purpose};
use crate::queue::Micros;
use crate::scenario::{Net, MAX_NODES};
use sb_raft::NodeId;

/// An endpoint. Nodes and clients share one address space so that all links work alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Addr {
    Node(NodeId),
    Client(u64),
}

const NODE_SLOTS: usize = MAX_NODES as usize + 1;

impl Addr {
    fn slot(self) -> usize {
        match self {
            Addr::Node(n) => n as usize,
            Addr::Client(c) => NODE_SLOTS + c as usize,
        }
    }
}

/// Latencies of the copies of one message; both `None` means it was lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fate {
    pub arrives: Option<Micros>,
    pub duplicate: Option<Micros>,
}

pub(crate) struct Network {
    cfg: Net,
    dice: Dice,
    slots: usize,
    /// Messages sent so far per directed link: the stable identity of the next one.
    sent: Vec<u64>,
    /// Number of active faults cutting each directed node link.
    cuts: [[u32; NODE_SLOTS]; NODE_SLOTS],
    extra: [Micros; NODE_SLOTS],
}

impl Network {
    pub fn new(cfg: Net, seed: u64, clients: u8) -> Self {
        let slots = NODE_SLOTS + clients as usize + 1;
        Network {
            cfg,
            dice: Dice::new(seed, Purpose::Network),
            slots,
            sent: vec![0; slots * slots],
            cuts: [[0; NODE_SLOTS]; NODE_SLOTS],
            extra: [0; NODE_SLOTS],
        }
    }

    /// Decides what happens to the next message on this link.
    pub fn send(&mut self, from: Addr, to: Addr) -> Fate {
        let sent = &mut self.sent[from.slot() * self.slots + to.slot()];
        // Both ends are hashed separately: `slots` depends on the number of clients, and
        // removing a client must not touch the links of anybody else.
        let link = self.dice.sub(from.slot() as u64).sub(to.slot() as u64);
        let dice = link.sub(*sent);
        *sent += 1;
        if dice.sub(0).chance_ppm(self.cfg.drop_ppm) {
            return Fate::default();
        }
        let extra = self.extra_latency(from) + self.extra_latency(to);
        let latency = |d: Dice| extra + d.between(self.cfg.min_us.into(), self.cfg.max_us.into());
        Fate {
            arrives: Some(latency(dice.sub(1))),
            duplicate: dice
                .sub(2)
                .chance_ppm(self.cfg.dup_ppm)
                .then(|| latency(dice.sub(3))),
        }
    }

    /// Whether faults currently block the link. Clients are never cut off: a client stuck
    /// with a deposed leader is what makes a partition interesting.
    pub fn is_cut(&self, from: Addr, to: Addr) -> bool {
        match (from, to) {
            (Addr::Node(a), Addr::Node(b)) => self.cuts[a as usize][b as usize] > 0,
            _ => false,
        }
    }

    pub fn set_cut(&mut self, from: u8, to: u8, on: bool) {
        let count = &mut self.cuts[from as usize][to as usize];
        *count = if on { *count + 1 } else { *count - 1 };
    }

    pub fn set_partition(&mut self, group: &[u8], on: bool) {
        for a in 1..=MAX_NODES {
            for b in 1..=MAX_NODES {
                if group.contains(&a) != group.contains(&b) {
                    self.set_cut(a, b, on);
                }
            }
        }
    }

    pub fn set_slow(&mut self, node: u8, extra_us: u32, on: bool) {
        let extra = &mut self.extra[node as usize];
        let delta = Micros::from(extra_us);
        *extra = if on { *extra + delta } else { *extra - delta };
    }

    /// Stops losing and duplicating messages, for the quiet period.
    pub fn calm(&mut self) {
        self.cfg.drop_ppm = 0;
        self.cfg.dup_ppm = 0;
    }

    fn extra_latency(&self, addr: Addr) -> Micros {
        match addr {
            Addr::Node(n) => self.extra[n as usize],
            Addr::Client(_) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const N1: Addr = Addr::Node(1);
    const N2: Addr = Addr::Node(2);
    const N3: Addr = Addr::Node(3);

    fn net(drop_ppm: u32, dup_ppm: u32) -> Network {
        with_clients(2, drop_ppm, dup_ppm)
    }

    fn with_clients(clients: u8, drop_ppm: u32, dup_ppm: u32) -> Network {
        let cfg = Net {
            min_us: 100,
            max_us: 200,
            drop_ppm,
            dup_ppm,
        };
        Network::new(cfg, 1, clients)
    }

    #[test]
    fn a_message_keeps_its_fate_whatever_other_links_do() {
        let (mut quiet, mut busy) = (net(300_000, 300_000), net(300_000, 300_000));
        for _ in 0..200 {
            busy.send(N1, N3);
            busy.send(N2, N1);
            busy.send(Addr::Client(1), N2);
            assert_eq!(quiet.send(N1, N2), busy.send(N1, N2));
        }
    }

    #[test]
    fn a_message_keeps_its_fate_whatever_the_number_of_clients() {
        let mut few = with_clients(1, 300_000, 300_000);
        let mut many = with_clients(5, 300_000, 300_000);
        for _ in 0..200 {
            assert_eq!(few.send(N1, N2), many.send(N1, N2));
            let client = Addr::Client(1);
            assert_eq!(few.send(client, N2), many.send(client, N2));
        }
    }

    #[test]
    fn latency_stays_in_range_and_slow_nodes_add_to_it() {
        let mut net = net(0, 0);
        net.set_slow(2, 1_000, true);
        for _ in 0..100 {
            assert!((1_100..=1_200).contains(&net.send(N1, N2).arrives.unwrap()));
            assert!((100..=200).contains(&net.send(N1, N3).arrives.unwrap()));
        }
        net.set_slow(2, 1_000, false);
        assert!(net.send(N1, N2).arrives.unwrap() <= 200);
    }

    #[test]
    fn overlapping_cuts_heal_independently() {
        let mut net = net(0, 0);
        net.set_partition(&[1], true);
        net.set_cut(1, 2, true);
        assert!(net.is_cut(N1, N2) && net.is_cut(N2, N1) && net.is_cut(N1, N3));
        assert!(!net.is_cut(N2, N3) && !net.is_cut(Addr::Client(1), N1));
        net.set_partition(&[1], false);
        assert!(net.is_cut(N1, N2) && !net.is_cut(N2, N1));
        net.set_cut(1, 2, false);
        assert!(!net.is_cut(N1, N2));
    }

    #[test]
    fn a_calm_network_loses_nothing() {
        let mut net = net(1_000_000, 1_000_000);
        assert_eq!(net.send(N1, N2), Fate::default());
        net.calm();
        let fate = net.send(N1, N2);
        assert!(fate.arrives.is_some() && fate.duplicate.is_none());
    }
}
