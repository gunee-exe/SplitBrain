//! A disk that keeps volatile operations apart from durable ones, and can enumerate what a
//! power failure may leave behind: per file and independently, any prefix of the operations
//! since the last sync, the last append possibly cut at any byte and possibly corrupted.
use super::gen::Rng;
use sb_storage::Disk;
use std::collections::BTreeMap;
use std::io;

/// File contents after a crash, when nothing is volatile any more.
pub type Image = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Debug)]
enum Op {
    Append(Vec<u8>),
    Truncate(usize),
    Delete,
}

#[derive(Clone, Debug, Default)]
pub struct CrashDisk {
    durable: Image,
    volatile: BTreeMap<String, Vec<Op>>,
}

/// One file's possible fate: its contents, and where the bytes that were at risk begin.
#[derive(Clone, Debug)]
struct Fate {
    contents: Option<Vec<u8>>,
    at_risk: usize,
}

impl From<Image> for CrashDisk {
    fn from(durable: Image) -> Self {
        CrashDisk {
            durable,
            volatile: BTreeMap::new(),
        }
    }
}

impl CrashDisk {
    /// Power failure that loses everything volatile.
    pub fn lose_everything(&self) -> Image {
        self.durable.clone()
    }

    /// Every image a power failure can leave. Clean cuts are enumerated as a full cross
    /// product over files. Corruption is enumerated at every cut of one file while the others
    /// are at an extreme.
    pub fn crash_images(&self) -> Vec<Image> {
        let fates: Vec<(&String, Vec<Fate>)> = self
            .volatile
            .iter()
            .map(|(name, ops)| (name, self.fates(name, ops)))
            .collect();

        let mut images = vec![self.durable.clone()];
        for (name, options) in &fates {
            images = product(&images, name, options);
        }
        for (dirty, options) in &fates {
            let corrupted: Vec<Fate> = options.iter().flat_map(corruptions).collect();
            let mut some = product(std::slice::from_ref(&self.durable), dirty, &corrupted);
            for (other, options) in fates.iter().filter(|(name, _)| name != dirty) {
                let (first, last) = (&options[0], &options[options.len() - 1]);
                let mut corners = vec![first.clone(), last.clone()];
                corners.extend(corruptions(last));
                some = product(&some, other, &corners);
            }
            images.extend(some);
        }
        images
    }

    /// One random image out of a space that also includes a flipped bit anywhere at risk.
    pub fn random_crash(&self, rng: &mut Rng) -> Image {
        let mut image = self.durable.clone();
        for (name, ops) in &self.volatile {
            let fates = self.fates(name, ops);
            let mut fate = fates[rng.below(fates.len() as u64) as usize].clone();
            if let Some(bytes) = &mut fate.contents {
                let at_risk = bytes.len() - fate.at_risk;
                if at_risk > 0 && rng.flip() {
                    let at = fate.at_risk + rng.below(at_risk as u64) as usize;
                    bytes[at] ^= 1 << rng.below(8);
                }
            }
            put(&mut image, name, &fate);
        }
        image
    }

    fn fates(&self, name: &str, ops: &[Op]) -> Vec<Fate> {
        let mut now = Fate {
            contents: self.durable.get(name).cloned(),
            at_risk: self.durable.get(name).map_or(0, Vec::len),
        };
        let mut fates = vec![now.clone()];
        for op in ops {
            match op {
                Op::Append(bytes) => {
                    let base = now.contents.take().unwrap_or_default();
                    for len in 0..=bytes.len() {
                        now.contents = Some([&base, &bytes[..len]].concat());
                        fates.push(now.clone());
                    }
                }
                Op::Truncate(len) => {
                    now.contents.as_mut().expect("file exists").truncate(*len);
                    now.at_risk = now.at_risk.min(*len);
                    fates.push(now.clone());
                }
                Op::Delete => {
                    now = Fate {
                        contents: None,
                        at_risk: 0,
                    };
                    fates.push(now.clone());
                }
            }
        }
        fates
    }
}

fn product(images: &[Image], name: &str, options: &[Fate]) -> Vec<Image> {
    let mut out = Vec::with_capacity(images.len() * options.len());
    for image in images {
        for fate in options {
            let mut image = image.clone();
            put(&mut image, name, fate);
            out.push(image);
        }
    }
    out
}

fn put(image: &mut Image, name: &str, fate: &Fate) {
    match &fate.contents {
        Some(bytes) => image.insert(name.to_owned(), bytes.clone()),
        None => image.remove(name),
    };
}

/// Ways the last chunk of a torn write can come out wrong.
fn corruptions(fate: &Fate) -> Vec<Fate> {
    const CHUNK: usize = 16;
    let Some(bytes) = &fate.contents else {
        return vec![];
    };
    if bytes.len() == fate.at_risk {
        return vec![];
    }
    let edit = |change: &dyn Fn(&mut [u8])| {
        let mut bytes = bytes.clone();
        let chunk = fate.at_risk.max(bytes.len().saturating_sub(CHUNK));
        change(&mut bytes[chunk..]);
        Fate {
            contents: Some(bytes),
            at_risk: fate.at_risk,
        }
    };
    vec![
        // One bad byte in an otherwise good chunk: later records may look perfectly fine.
        edit(&|chunk| chunk[0] ^= 0x01),
        edit(&|chunk| chunk[chunk.len() - 1] ^= 0x80),
        // The file system extended the file but never wrote the data.
        edit(&|chunk| chunk.fill(0)),
    ]
}

fn not_found(file: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, file.to_owned())
}

impl Disk for CrashDisk {
    fn list(&self) -> io::Result<Vec<String>> {
        let mut names: Vec<&String> = self.durable.keys().chain(self.volatile.keys()).collect();
        names.sort();
        names.dedup();
        names.retain(|name| self.read(name).is_ok());
        Ok(names.into_iter().cloned().collect())
    }

    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        let mut now = self.durable.get(file).cloned();
        for op in self.volatile.get(file).into_iter().flatten() {
            match op {
                Op::Append(bytes) => now.get_or_insert_with(Vec::new).extend(bytes),
                Op::Truncate(len) => now.as_mut().expect("file exists").truncate(*len),
                Op::Delete => now = None,
            }
        }
        now.ok_or_else(|| not_found(file))
    }

    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        let ops = self.volatile.entry(file.to_owned()).or_default();
        assert!(
            ops.iter().all(|op| matches!(op, Op::Append(_))),
            "{file}: the contract does not order an append after an unsynced cut or deletion"
        );
        ops.push(Op::Append(bytes.to_vec()));
        Ok(())
    }

    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        assert!(self.read(file)?.len() as u64 >= len, "truncate extends");
        let ops = self.volatile.entry(file.to_owned()).or_default();
        ops.push(Op::Truncate(len as usize));
        Ok(())
    }

    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.read(file)?;
        let ops = self.volatile.entry(file.to_owned()).or_default();
        ops.push(Op::Delete);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        for name in self.volatile.keys() {
            match self.read(name) {
                Ok(bytes) => self.durable.insert(name.clone(), bytes),
                Err(_) => self.durable.remove(name),
            };
        }
        self.volatile.clear();
        Ok(())
    }
}

/// Remembers the disk as it was before the first and after every operation: all the places
/// where a crash is different.
pub struct Recorder {
    pub disk: CrashDisk,
    moments: Vec<CrashDisk>,
}

impl Recorder {
    pub fn new(disk: CrashDisk) -> Self {
        Recorder {
            moments: vec![disk.clone()],
            disk,
        }
    }

    pub fn take_moments(&mut self) -> Vec<CrashDisk> {
        std::mem::take(&mut self.moments)
    }

    fn mutate(&mut self, op: impl FnOnce(&mut CrashDisk) -> io::Result<()>) -> io::Result<()> {
        op(&mut self.disk)?;
        self.moments.push(self.disk.clone());
        Ok(())
    }
}

impl Disk for Recorder {
    fn list(&self) -> io::Result<Vec<String>> {
        self.disk.list()
    }
    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        self.disk.read(file)
    }
    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        self.mutate(|d| d.append(file, bytes))
    }
    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        self.mutate(|d| d.truncate(file, len))
    }
    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.mutate(|d| d.delete(file))
    }
    fn sync(&mut self) -> io::Result<()> {
        self.mutate(Disk::sync)
    }
}
