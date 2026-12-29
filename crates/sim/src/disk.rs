//! A disk that forgets.
//!
//! Each file has a durable image and a live one. `sync` copies live to durable; a crash
//! replaces live by something *between* the two, chosen independently for every file, which
//! is all POSIX promises.
use crate::dice::Dice;
use sb_storage::Disk;
use std::collections::BTreeMap;
use std::io;

/// Torn writes happen within one sector: this many trailing bytes may be garbage.
const SECTOR: usize = 512;

#[derive(Clone, Debug, Default)]
struct File {
    /// `None` while the file's creation is not durable.
    durable: Option<Vec<u8>>,
    /// `None` once deleted.
    live: Option<Vec<u8>>,
    /// Bytes of `durable` that `live` still starts with. Shorter than `durable` only if the
    /// file was truncated (or deleted and recreated) since the last sync.
    shared: usize,
}

impl File {
    fn is_clean(&self) -> bool {
        match (&self.durable, &self.live) {
            (Some(durable), Some(live)) => {
                durable.len() == self.shared && live.len() == self.shared
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn sync(&mut self) {
        match &self.live {
            Some(live) => {
                let durable = self.durable.get_or_insert_with(Vec::new);
                durable.truncate(self.shared);
                durable.extend_from_slice(&live[self.shared..]);
                self.shared = live.len();
            }
            None => self.durable = None,
        }
    }

    /// What a machine finds here after losing power; `None` if the file is gone.
    fn survive(self, dice: Dice) -> Option<Vec<u8>> {
        if self.is_clean() {
            return self.durable;
        }
        let durable_len = self.durable.as_ref().map_or(0, Vec::len);
        // A creation, deletion or truncation is a metadata change: it made it to disk or not.
        // (Appends to an existing file have no such step.)
        let metadata_changed =
            self.durable.is_none() || self.live.is_none() || self.shared < durable_len;
        if metadata_changed && dice.sub(0).percent(35) {
            return self.durable;
        }
        let mut data = self.live?;
        let unsynced = data.len() - self.shared;
        let kept = match dice.sub(1).between(0, 3) {
            0 => 0,
            1 => unsynced,
            _ => dice.sub(2).between(0, unsynced as u64) as usize,
        };
        data.truncate(self.shared + kept);
        if kept > 0 && dice.sub(3).percent(40) {
            tear(&mut data, kept.min(SECTOR), dice.sub(4));
        }
        Some(data)
    }
}

/// Garbles the last `span` bytes: either the sector was only partly written, or the file grew
/// but some of its new contents did not arrive and read as zeros.
fn tear(data: &mut [u8], span: usize, dice: Dice) {
    let start = data.len() - span;
    if dice.sub(100).percent(30) {
        let from = start + dice.sub(101).between(0, span as u64 - 1) as usize;
        return data[from..].fill(0);
    }
    for i in 0..dice.sub(0).between(1, 3) {
        let at = start + dice.sub(3 * i + 1).between(0, span as u64 - 1) as usize;
        data[at] ^= 1 << dice.sub(3 * i + 2).between(0, 7);
    }
}

/// What a power loss did to data that was written but not synced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerLoss {
    /// Files with such data.
    pub dirty_files: u32,
    /// Some of it is gone.
    pub lossy: bool,
    /// Some of it is garbled.
    pub torn: bool,
}

/// In-memory [`Disk`] with crash semantics. `sync` is instantaneous here; the simulator
/// models its latency by delaying the call.
#[derive(Clone, Debug, Default)]
pub struct SimDisk {
    files: BTreeMap<String, File>,
    /// Operations that still succeed before the power fails.
    fuse: Option<u32>,
}

impl SimDisk {
    pub fn new() -> Self {
        Self::default()
    }

    /// Power loss. Synced data survives intact; for the rest, each file keeps a prefix chosen
    /// by `dice`, possibly with a torn end.
    pub fn crash(&mut self, dice: Dice) -> PowerLoss {
        let mut loss = PowerLoss::default();
        self.files = std::mem::take(&mut self.files)
            .into_iter()
            .filter_map(|(name, file)| {
                let written = file.live.clone().filter(|live| live.len() > file.shared);
                let data = file.survive(dice.sub_str(&name));
                if let Some(written) = written {
                    let kept = data.as_deref().unwrap_or(&[]);
                    loss.dirty_files += 1;
                    loss.lossy |= kept.len() < written.len();
                    loss.torn |= !kept.is_empty() && !written.starts_with(kept);
                }
                let data = data?;
                let shared = data.len();
                let file = File {
                    durable: Some(data.clone()),
                    live: Some(data),
                    shared,
                };
                Some((name, file))
            })
            .collect();
        loss
    }

    /// The power will fail right after `writes` more modifications (or syncs).
    pub(crate) fn fail_after(&mut self, writes: u32) {
        self.fuse = Some(writes);
    }

    /// Repairs what [`SimDisk::fail_after`] did. Returns whether the power did fail.
    pub(crate) fn restore_power(&mut self) -> bool {
        self.fuse.take() == Some(0)
    }

    /// Counts a modification that has just been made.
    fn use_power(&mut self) -> io::Result<()> {
        match &mut self.fuse {
            None => Ok(()),
            Some(0) => Err(io::Error::other("the power is off")),
            Some(left) => {
                *left -= 1;
                match left {
                    0 => Err(io::Error::other("the power failed")),
                    _ => Ok(()),
                }
            }
        }
    }

    /// Current size of every file.
    pub(crate) fn sizes(&self) -> BTreeMap<String, usize> {
        let size = |(name, file): (&String, &File)| Some((name.clone(), file.live.as_ref()?.len()));
        self.files.iter().filter_map(size).collect()
    }

    fn live_mut(&mut self, name: &str) -> io::Result<&mut File> {
        self.files
            .get_mut(name)
            .filter(|f| f.live.is_some())
            .ok_or_else(|| not_found(name))
    }
}

fn not_found(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("no such file: {name}"))
}

impl Disk for SimDisk {
    fn list(&self) -> io::Result<Vec<String>> {
        let live = self.files.iter().filter(|(_, f)| f.live.is_some());
        Ok(live.map(|(name, _)| name.clone()).collect())
    }

    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let file = self.files.get(name).and_then(|f| f.live.clone());
        file.ok_or_else(|| not_found(name))
    }

    fn append(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // Looked up first because almost every append hits an existing file.
        if !self.files.contains_key(name) {
            self.files.insert(name.to_owned(), File::default());
        }
        let file = self.files.get_mut(name).expect("inserted above");
        file.live
            .get_or_insert_with(Vec::new)
            .extend_from_slice(bytes);
        self.use_power()
    }

    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        let file = self.live_mut(name)?;
        let live = file.live.as_mut().expect("live_mut checked");
        match usize::try_from(len) {
            Ok(len) if len <= live.len() => live.truncate(len),
            _ => {
                let what = format!("{name} has only {} bytes, not {len}", live.len());
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
        }
        file.shared = file.shared.min(live.len());
        self.use_power()
    }

    fn delete(&mut self, name: &str) -> io::Result<()> {
        let file = self.live_mut(name)?;
        file.live = None;
        file.shared = 0;
        self.use_power()
    }

    fn sync(&mut self) -> io::Result<()> {
        // Fails before anything has become durable; how far it got is up to `crash`.
        self.use_power()?;
        self.files.retain(|_, file| {
            file.sync();
            file.durable.is_some()
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dice::Purpose;

    fn dice(n: u64) -> Dice {
        Dice::new(n, Purpose::Crash)
    }

    /// Outcomes of crashing `disk` in many different ways.
    fn crashes(disk: &SimDisk, name: &str) -> Vec<Option<Vec<u8>>> {
        let crash = |n| {
            let mut d = disk.clone();
            d.crash(dice(n));
            d.read(name).ok()
        };
        (0..400).map(crash).collect()
    }

    #[test]
    fn synced_bytes_always_survive() {
        let mut d = SimDisk::new();
        d.append("a", b"durable").unwrap();
        d.sync().unwrap();
        d.append("a", b"volatile").unwrap();
        for survivor in crashes(&d, "a") {
            assert!(survivor.unwrap().starts_with(b"durable"));
        }
    }

    #[test]
    fn unsynced_bytes_survive_as_any_prefix_sometimes_torn() {
        let mut d = SimDisk::new();
        d.append("a", b"xx").unwrap();
        d.sync().unwrap();
        d.append("a", b"0123456789").unwrap();
        let survivors = crashes(&d, "a");
        let clean = |s: &Option<Vec<u8>>| b"xx0123456789".starts_with(s.as_ref().unwrap());
        for len in 2..=12 {
            assert!(survivors
                .iter()
                .any(|s| clean(s) && s.as_ref().unwrap().len() == len));
        }
        assert!(survivors.iter().any(|s| !clean(s)), "no torn write in 400");
        assert!(survivors.iter().all(|s| s.as_ref().unwrap().len() <= 12));
    }

    #[test]
    fn some_torn_writes_end_in_zeros() {
        let mut d = SimDisk::new();
        d.append("a", b"0123456789").unwrap();
        let ends_in_zeros = |s: &Option<Vec<u8>>| s.as_ref().is_some_and(|s| s.ends_with(&[0, 0]));
        assert!(crashes(&d, "a").iter().any(ends_in_zeros));
    }

    #[test]
    fn the_power_fails_after_the_given_number_of_writes() {
        let mut d = SimDisk::new();
        d.fail_after(2);
        d.append("a", b"1").unwrap();
        assert!(d.append("a", b"2").is_err());
        assert_eq!(d.read("a").unwrap(), b"12", "written, but nobody was told");
        assert!(d.sync().is_err());
        assert!(d.restore_power());
        assert!(crashes(&d, "a").iter().any(Option::is_none), "not synced");
        d.fail_after(2);
        d.sync().unwrap();
        assert!(!d.restore_power());
        d.sync().unwrap();
    }

    #[test]
    fn creation_and_deletion_are_volatile_until_synced() {
        let mut d = SimDisk::new();
        d.append("new", b"n").unwrap();
        let outcomes = crashes(&d, "new");
        assert!(outcomes.iter().any(Option::is_none));
        assert!(outcomes.iter().any(Option::is_some));

        d.sync().unwrap();
        d.delete("new").unwrap();
        assert!(d.read("new").is_err());
        assert!(d.list().unwrap().is_empty());
        let outcomes = crashes(&d, "new");
        assert!(outcomes.iter().any(Option::is_none));
        assert!(outcomes.iter().any(|o| o.as_deref() == Some(b"n")));

        d.sync().unwrap();
        assert!(crashes(&d, "new").iter().all(Option::is_none));
    }

    #[test]
    fn truncation_is_volatile_until_synced() {
        let mut d = SimDisk::new();
        d.append("a", b"abcdef").unwrap();
        d.sync().unwrap();
        d.truncate("a", 2).unwrap();
        d.append("a", b"XY").unwrap();
        assert_eq!(d.read("a").unwrap(), b"abXY");
        let outcomes = crashes(&d, "a");
        assert!(outcomes.iter().any(|o| o.as_deref() == Some(b"abcdef")));
        assert!(outcomes.iter().any(|o| o.as_deref() == Some(b"abXY")));
        assert!(outcomes.iter().any(|o| o.as_deref() == Some(b"ab")));
        d.sync().unwrap();
        d.crash(dice(1));
        assert_eq!(d.read("a").unwrap(), b"abXY");
    }

    #[test]
    fn a_recreated_file_does_not_inherit_old_bytes() {
        let mut d = SimDisk::new();
        d.append("a", b"old").unwrap();
        d.sync().unwrap();
        d.delete("a").unwrap();
        d.append("a", b"brand new").unwrap();
        d.sync().unwrap();
        d.crash(dice(9));
        assert_eq!(d.read("a").unwrap(), b"brand new");
    }

    #[test]
    fn files_fail_independently() {
        let mut d = SimDisk::new();
        d.append("a", b"1").unwrap();
        d.append("b", b"2").unwrap();
        let split = (0..200).any(|n| {
            let mut c = d.clone();
            c.crash(dice(n));
            c.read("a").is_ok() != c.read("b").is_ok()
        });
        assert!(split);
    }

    #[test]
    fn what_a_crash_left_behind_is_durable() {
        let mut d = SimDisk::new();
        d.append("a", b"0123456789").unwrap();
        d.crash(dice(3));
        let after = d.read("a").ok();
        d.crash(dice(4));
        assert_eq!(d.read("a").ok(), after);
    }

    #[test]
    fn missing_files_are_errors() {
        let mut d = SimDisk::new();
        assert!(d.read("x").is_err());
        assert!(d.truncate("x", 0).is_err());
        assert!(d.delete("x").is_err());
        d.append("x", b"ab").unwrap();
        assert!(d.truncate("x", 3).is_err(), "truncate never extends");
    }
}
