//! Seeded generators, so every property test replays exactly from its seed.
use sb_kv::{Command, Op, Reply};
use sb_raft::{Entry, HardState, Membership, Message, Payload, Snapshot, SnapshotMeta};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// SplitMix64.
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn flip(&mut self) -> bool {
        self.below(2) == 0
    }

    /// Small and extreme values are equally likely; codecs break at the extremes.
    pub fn int(&mut self) -> u64 {
        match self.below(4) {
            0 => self.below(4),
            1 => u64::MAX - self.below(2),
            _ => self.next(),
        }
    }

    pub fn bytes(&mut self) -> Vec<u8> {
        (0..self.below(12)).map(|_| self.next() as u8).collect()
    }

    fn text(&mut self) -> String {
        const ALPHABET: [char; 5] = ['a', 'b', '\0', 'é', '🦀'];
        (0..self.below(6))
            .map(|_| ALPHABET[self.below(5) as usize])
            .collect()
    }

    fn membership(&mut self) -> Membership {
        Membership {
            voters: (0..self.below(5)).map(|_| self.int()).collect(),
        }
    }

    pub fn entry(&mut self) -> Entry {
        Entry {
            term: self.int(),
            index: self.int(),
            payload: match self.below(3) {
                0 => Payload::Noop,
                1 => Payload::Command(self.bytes()),
                _ => Payload::Config(self.membership()),
            },
        }
    }

    pub fn snapshot(&mut self) -> Snapshot {
        Snapshot {
            meta: SnapshotMeta {
                last_index: self.int(),
                last_term: self.int(),
                membership: self.membership(),
            },
            data: self.bytes(),
        }
    }

    pub fn hard_state(&mut self) -> HardState {
        HardState {
            term: self.int(),
            vote: self.flip().then(|| self.int()),
        }
    }

    pub fn message(&mut self) -> Message {
        let term = self.int();
        match self.below(5) {
            0 => Message::Vote {
                term,
                last_index: self.int(),
                last_term: self.int(),
                pre: self.flip(),
            },
            1 => Message::VoteReply {
                term,
                granted: self.flip(),
                pre: self.flip(),
            },
            2 => Message::Append {
                term,
                prev_index: self.int(),
                prev_term: self.int(),
                entries: (0..self.below(4)).map(|_| self.entry()).collect(),
                commit: self.int(),
                seq: self.int(),
            },
            3 => Message::AppendReply {
                term,
                success: self.flip(),
                match_index: self.int(),
                seq: self.int(),
            },
            _ => Message::InstallSnapshot {
                term,
                snapshot: self.snapshot(),
                seq: self.int(),
            },
        }
    }

    pub fn command(&mut self) -> Command {
        let key = self.text();
        Command {
            client: self.int(),
            seq: self.int(),
            op: match self.below(5) {
                0 => Op::Get { key },
                1 => Op::Put {
                    key,
                    value: self.text(),
                },
                2 => Op::Append {
                    key,
                    value: self.text(),
                },
                3 => Op::Cas {
                    key,
                    expect: self.flip().then(|| self.text()),
                    value: self.text(),
                },
                _ => Op::Delete { key },
            },
        }
    }

    pub fn reply(&mut self) -> Reply {
        match self.below(3) {
            0 => Reply::Value(self.flip().then(|| self.text())),
            1 => Reply::Done,
            _ => Reply::Swapped(self.flip()),
        }
    }
}
