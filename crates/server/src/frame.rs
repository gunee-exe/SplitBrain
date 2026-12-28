//! Length-prefixed frames: `[len u32 little-endian][payload]`.
//!
//! No checksum. TCP has one, and what the disk must be protected against does not happen to
//! bytes in flight.
use std::io::{self, ErrorKind, Read, Write};

/// For everything clients send, and so also the limit for a key and its new value.
pub const MAX_CLIENT_FRAME: usize = 1 << 20;

/// For everything servers send. It must hold a full batch of the largest commands, or
/// replication would stall for good on one it cannot send; and a whole snapshot.
pub const MAX_PEER_FRAME: usize = 256 << 20;

/// Writes nothing at all if the payload is larger than `limit`.
pub fn write_frame(w: &mut impl Write, payload: &[u8], limit: usize) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|_| payload.len() <= limit)
        .ok_or_else(|| too_large(ErrorKind::InvalidInput, payload.len(), limit))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(payload)
}

/// `None` if the stream ended between frames.
pub fn read_frame(r: &mut impl Read, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut len = Vec::with_capacity(4);
    if r.by_ref().take(4).read_to_end(&mut len)? == 0 {
        return Ok(None);
    }
    let len: [u8; 4] = len.try_into().map_err(|_| cut_off())?;
    let len = u32::from_le_bytes(len) as usize;
    if len > limit {
        return Err(too_large(ErrorKind::InvalidData, len, limit));
    }
    // `read_to_end` grows the buffer as bytes arrive, whatever `len` claims.
    let mut payload = Vec::new();
    if r.by_ref().take(len as u64).read_to_end(&mut payload)? < len {
        return Err(cut_off());
    }
    Ok(Some(payload))
}

fn cut_off() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "connection ended inside a frame")
}

fn too_large(kind: ErrorKind, len: usize, limit: usize) -> io::Error {
    io::Error::new(
        kind,
        format!("frame of {len} bytes exceeds the limit of {limit}"),
    )
}
