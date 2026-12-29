use sb_storage::{Disk, MemDisk};
use std::io::ErrorKind;

#[test]
fn behaves_like_a_flat_directory() {
    let mut disk = MemDisk::default();
    disk.append("b", b"hello").unwrap();
    disk.append("a", b"").unwrap();
    disk.append("b", b" world").unwrap();
    assert_eq!(disk.list().unwrap(), ["a", "b"]);
    assert_eq!(disk.read("b").unwrap(), b"hello world");
    disk.truncate("b", 4).unwrap();
    disk.sync().unwrap();
    assert_eq!(disk.read("b").unwrap(), b"hell");
    disk.delete("b").unwrap();
    assert_eq!(disk.list().unwrap(), ["a"]);
}

#[test]
fn reports_misuse() {
    let mut disk = MemDisk::default();
    assert_eq!(disk.read("x").unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(disk.delete("x").unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(
        disk.truncate("x", 0).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    disk.append("x", b"ab").unwrap();
    assert_eq!(
        disk.truncate("x", 3).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}
