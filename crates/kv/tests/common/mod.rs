//! A tiny seeded generator, so property tests replay exactly from their seed.
use sb_kv::{Command, Op};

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

    fn text(&mut self) -> String {
        const ALPHABET: [char; 5] = ['a', 'b', '\0', 'é', '🦀'];
        (0..self.below(5))
            .map(|_| ALPHABET[self.below(5) as usize])
            .collect()
    }

    pub fn op(&mut self) -> Op {
        let key = format!("k{}", self.below(4));
        match self.below(5) {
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
                expect: (self.below(2) == 0).then(|| self.text()),
                value: self.text(),
            },
            _ => Op::Delete { key },
        }
    }

    /// Sequence numbers deliberately collide and go backwards, as retries do.
    pub fn command(&mut self) -> Command {
        Command {
            client: self.below(3),
            seq: self.below(30),
            op: self.op(),
        }
    }
}
