//! The disk as the WAL sees it. This file is a cross-crate contract.
use std::io;

/// A flat directory of append-only files. Everything except `read`/`list` is volatile
/// until `sync` returns; a crash may lose it, or keep any prefix of appended bytes.
/// Files are independent: a crash can keep unsynced data of one and lose another's.
pub trait Disk {
    fn list(&self) -> io::Result<Vec<String>>;
    fn read(&self, file: &str) -> io::Result<Vec<u8>>;
    /// Creates the file if it does not exist.
    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()>;
    /// Cuts a file down to `len` bytes.
    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()>;
    fn delete(&mut self, file: &str) -> io::Result<()>;
    /// Makes all prior operations durable, directory entries included.
    fn sync(&mut self) -> io::Result<()>;
}
