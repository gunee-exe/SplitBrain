//! The disk contract on a real directory.
use sb_storage::Disk;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

const LOCK_FILE: &str = "lock";

/// A directory of append-only files, owned exclusively for as long as this value lives.
///
/// The first error is final: every later call fails too. After a failed fsync the kernel marks
/// the lost pages clean, so a repeated fsync would report success for data that is gone
/// (Rebello et al., "Can Applications Recover from fsync Failures?", 2020).
#[derive(Debug)]
pub struct FileDisk {
    dir: PathBuf,
    /// For fsync: a file's name lives in its directory, not in the file.
    dir_handle: File,
    /// Files written to since the start. Keeping them open matters beyond speed: only a
    /// descriptor that was open when write-back failed is certain to have the error reported.
    open: BTreeMap<String, File>,
    unsynced: BTreeSet<String>,
    names_unsynced: bool,
    failed: bool,
    /// Held, not used. The kernel releases it however the process ends.
    _lock: File,
}

impl FileDisk {
    /// Creates the directory if needed. `WouldBlock` if another process or `FileDisk` owns it.
    pub fn open(dir: &Path) -> io::Result<FileDisk> {
        create_dir(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => io::Error::new(
                ErrorKind::WouldBlock,
                format!("{} is in use by another server", dir.display()),
            ),
            TryLockError::Error(error) => error,
        })?;

        let mut disk = FileDisk {
            dir: dir.to_owned(),
            dir_handle: File::open(dir)?,
            open: BTreeMap::new(),
            unsynced: BTreeSet::new(),
            names_unsynced: true,
            failed: false,
            _lock: lock,
        };
        // What an earlier process wrote before it was killed may be in the page cache only.
        for name in disk.list()? {
            disk.open_file(&name, false)?;
            disk.unsynced.insert(name);
        }
        Ok(disk)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn open_file(&mut self, name: &str, create: bool) -> io::Result<&mut File> {
        if !self.open.contains_key(name) {
            let path = self.dir.join(name);
            self.names_unsynced |= create && !path.exists();
            let file = OpenOptions::new().append(true).create(create).open(path)?;
            self.open.insert(name.to_owned(), file);
        }
        Ok(self.open.get_mut(name).expect("opened above"))
    }

    /// Runs a write operation unless an earlier one failed, and remembers if this one does.
    fn attempt(&mut self, write: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("an earlier disk operation failed"));
        }
        let result = write(self);
        self.failed = result.is_err();
        result
    }
}

impl Disk for FileDisk {
    fn list(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            // Names that are not UTF-8 are not ours.
            if let (true, Ok(name)) = (
                entry.file_type()?.is_file(),
                entry.file_name().into_string(),
            ) {
                if name != LOCK_FILE {
                    names.push(name);
                }
            }
        }
        Ok(names)
    }

    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        fs::read(self.dir.join(file))
    }

    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        self.attempt(|disk| {
            disk.open_file(file, true)?.write_all(bytes)?;
            disk.unsynced.insert(file.to_owned());
            Ok(())
        })
    }

    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        let size = fs::metadata(self.dir.join(file))?.len();
        if len > size {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("{file} has only {size} bytes, not {len}"),
            ));
        }
        self.attempt(|disk| {
            disk.open_file(file, false)?.set_len(len)?;
            disk.unsynced.insert(file.to_owned());
            Ok(())
        })
    }

    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.attempt(|disk| {
            fs::remove_file(disk.dir.join(file))?;
            disk.open.remove(file);
            disk.unsynced.remove(file);
            disk.names_unsynced = true;
            Ok(())
        })
    }

    fn sync(&mut self) -> io::Result<()> {
        self.attempt(|disk| {
            for name in &disk.unsynced {
                // Not `sync_data`: every append changes the size, which it has to write as well,
                // so there is nothing to save.
                disk.open[name].sync_all()?;
            }
            disk.unsynced.clear();
            if disk.names_unsynced {
                disk.dir_handle.sync_all()?;
                disk.names_unsynced = false;
            }
            Ok(())
        })
    }
}

/// `create_dir_all`, except that the new directories survive a power loss.
fn create_dir(dir: &Path) -> io::Result<()> {
    let parent = match dir.parent() {
        None => return Ok(()),
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
    };
    if !dir.is_dir() {
        create_dir(parent)?;
        match fs::create_dir(dir) {
            // Another server, started at the same moment, needed the same parent.
            Err(error) if error.kind() == ErrorKind::AlreadyExists && dir.is_dir() => {}
            created => created?,
        }
    }
    // Even if it exists: whoever created it may have been killed right after.
    File::open(parent)?.sync_all()
}
