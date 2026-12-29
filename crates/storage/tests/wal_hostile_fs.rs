//! A file system nastier than the contract admits: after a power failure any block of what was
//! written since the last sync may read as zeros or garbage, whatever became of the blocks after
//! it, and any operation may fail halfway. Processes also die without a power failure.
mod common;

use common::gen::Rng;
use common::model::{entries, hard, snapshot, Step};
use sb_raft::{BugSet, Restored};
use sb_storage::{Disk, Wal};
use std::collections::BTreeMap;
use std::io;

type Files = BTreeMap<String, Vec<u8>>;

#[derive(Default)]
struct HostileFs {
    durable: Files,
    cached: Files,
    /// Operations until one fails.
    fuse: Option<u64>,
    failed: bool,
}

impl HostileFs {
    fn burn(&mut self) -> bool {
        self.failed |= self.fuse == Some(0);
        self.fuse = self.fuse.and_then(|left| left.checked_sub(1));
        self.failed
    }

    fn fail_if(failed: bool) -> io::Result<()> {
        if failed {
            return Err(io::Error::other("injected"));
        }
        Ok(())
    }

    fn lose_power(&mut self, rng: &mut Rng) {
        let block = [4, 16, 64, 512][rng.below(4) as usize];
        let mut names: Vec<String> = self.durable.keys().cloned().collect();
        names.extend(self.cached.keys().cloned());
        names.sort();
        names.dedup();
        for name in names {
            let old = self.durable.get(&name).cloned();
            let new = self.cached.get(&name).cloned();
            let survivor = match (&old, new) {
                (Some(old), Some(new)) if new.len() > old.len() => {
                    Some(tear(rng, old.len(), new, block))
                }
                (None, Some(new)) => Some(tear(rng, 0, new, block)),
                (_, new) => new,
            };
            let survivor = if rng.below(4) == 0 { old } else { survivor };
            match survivor {
                Some(bytes) => self.durable.insert(name, bytes),
                None => self.durable.remove(&name),
            };
        }
        self.cached = self.durable.clone();
    }
}

/// Cuts `bytes` anywhere after `synced`, and damages any blocks after it.
fn tear(rng: &mut Rng, synced: usize, mut bytes: Vec<u8>, block: usize) -> Vec<u8> {
    if rng.flip() {
        bytes.truncate(synced + rng.below((bytes.len() - synced) as u64 + 1) as usize);
    }
    if rng.flip() {
        for chunk in bytes[synced..].chunks_mut(block) {
            match rng.below(4) {
                0 => chunk.fill(0),
                1 => chunk.fill_with(|| rng.below(256) as u8),
                _ => {}
            }
        }
    }
    bytes
}

impl Disk for HostileFs {
    fn list(&self) -> io::Result<Vec<String>> {
        // No particular order, like a real directory.
        Ok(self.cached.keys().rev().cloned().collect())
    }
    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        let bytes = self.cached.get(file).cloned();
        bytes.ok_or(io::ErrorKind::NotFound.into())
    }
    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        let failed = self.burn();
        let written = if failed { bytes.len() / 2 } else { bytes.len() };
        let contents = self.cached.entry(file.to_owned()).or_default();
        contents.extend(&bytes[..written]);
        Self::fail_if(failed)
    }
    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        Self::fail_if(self.burn())?;
        self.cached.get_mut(file).unwrap().truncate(len as usize);
        Ok(())
    }
    fn delete(&mut self, file: &str) -> io::Result<()> {
        Self::fail_if(self.burn())?;
        self.cached.remove(file).unwrap();
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        Self::fail_if(self.burn())?;
        self.durable = self.cached.clone();
        Ok(())
    }
}

fn random_step(rng: &mut Rng, state: &Restored) -> Step {
    let base = state.snapshot.as_ref().map_or(0, |s| s.meta.last_index);
    let last = base + state.entries.len() as u64;
    let term = state.hard_state.term + u64::from(rng.below(4) == 0);
    let hard = hard(term, rng.flip().then(|| rng.below(3) + 1));
    if rng.below(5) == 0 {
        let at = base + rng.below(last - base + 3);
        let tail = state.entries.iter().filter(|e| e.index > at);
        return Step::Snapshot(snapshot(at, term), hard, tail.cloned().collect());
    }
    let first = base + 1 + rng.below(last - base + 1);
    let data = &"abcdefghijklmnop"[..rng.below(16) as usize];
    Step::Append(rng.flip().then_some(hard), entries(term, first, data))
}

/// Works until something fails or it is time to die. Returns the states that may be found next.
fn work(rng: &mut Rng, wal: &mut Wal, fs: &mut HostileFs, found: Restored) -> Vec<Restored> {
    let mut states = vec![found];
    let mut synced = 0;
    for _ in 0..rng.below(12) {
        if rng.below(3) == 0 {
            if fs.sync().is_err() {
                break;
            }
            synced = states.len() - 1;
            if wal.on_synced(fs).is_err() {
                break;
            }
        } else {
            let step = random_step(rng, &states[states.len() - 1]);
            states.push(step.apply(&states[states.len() - 1]));
            if step.run(wal, fs).is_err() {
                break;
            }
        }
    }
    states.split_off(synced)
}

#[test]
fn nothing_synced_is_lost_and_nothing_unwritten_is_found() {
    let mut failures = 0;
    for seed in 0..15_000 {
        let mut rng = Rng::new(seed);
        let mut fs = HostileFs::default();
        let mut allowed = vec![Restored::default()];
        for boot in 0..6 {
            fs.failed = false;
            fs.fuse = (rng.below(3) == 0).then(|| rng.below(14));
            match Wal::open(&mut fs, BugSet::NONE) {
                Ok((mut wal, found)) => {
                    assert!(
                        allowed.contains(&found),
                        "seed {seed}, boot {boot}: {found:#?} is none of {allowed:#?}"
                    );
                    allowed = work(&mut rng, &mut wal, &mut fs, found);
                }
                Err(e) => assert!(fs.failed, "seed {seed}, boot {boot}: {e}"),
            }
            failures += u32::from(fs.failed);
            if rng.below(3) > 0 {
                fs.lose_power(&mut rng);
            }
        }
    }
    assert!(failures > 5_000, "weak sample: {failures}");
}
