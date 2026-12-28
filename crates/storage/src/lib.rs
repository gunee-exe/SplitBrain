//! Write-ahead log, crash recovery and the binary codec.
pub mod codec;
pub mod crc32;
pub mod disk;

pub use disk::Disk;
