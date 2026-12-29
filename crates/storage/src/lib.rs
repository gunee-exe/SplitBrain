//! Write-ahead log, crash recovery and the binary codec.
pub mod codec;
pub mod crc32;
pub mod disk;
mod mem;
mod wal;

pub use disk::Disk;
pub use mem::MemDisk;
pub use wal::Wal;
