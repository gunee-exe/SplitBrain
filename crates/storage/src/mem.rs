//! A disk in memory that never loses anything.
use crate::Disk;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

/// Every operation is durable at once; `sync` does nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemDisk {
    files: BTreeMap<String, Vec<u8>>,
}

fn not_found(file: &str) -> io::Error {
    io::Error::new(ErrorKind::NotFound, format!("no such file: {file}"))
}

impl Disk for MemDisk {
    fn list(&self) -> io::Result<Vec<String>> {
        Ok(self.files.keys().cloned().collect())
    }

    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        self.files.get(file).cloned().ok_or_else(|| not_found(file))
    }

    fn append(&mut self, file: &str, bytes: &[u8]) -> io::Result<()> {
        let contents = self.files.entry(file.to_owned()).or_default();
        contents.extend_from_slice(bytes);
        Ok(())
    }

    fn truncate(&mut self, file: &str, len: u64) -> io::Result<()> {
        let contents = self.files.get_mut(file).ok_or_else(|| not_found(file))?;
        match usize::try_from(len) {
            Ok(len) if len <= contents.len() => {
                contents.truncate(len);
                Ok(())
            }
            _ => Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("{file} has only {} bytes, not {len}", contents.len()),
            )),
        }
    }

    fn delete(&mut self, file: &str) -> io::Result<()> {
        self.files
            .remove(file)
            .map(drop)
            .ok_or_else(|| not_found(file))
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}
