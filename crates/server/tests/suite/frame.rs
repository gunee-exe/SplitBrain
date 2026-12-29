use sb_server::frame::{read_frame, write_frame};
use std::io::{ErrorKind, Read};

/// Hands out one byte per call, as a socket may.
struct Trickle<'a>(&'a [u8]);

impl Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(1);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn frames_come_out_as_they_went_in() {
    let big = vec![7; 100_000];
    let frames: [&[u8]; 4] = [b"one", b"", &big, b"last"];
    let mut wire = Vec::new();
    for frame in frames {
        write_frame(&mut wire, frame, big.len()).unwrap();
    }
    let mut reader = Trickle(&wire);
    for frame in frames {
        assert_eq!(
            read_frame(&mut reader, big.len()).unwrap().as_deref(),
            Some(frame)
        );
    }
    assert_eq!(read_frame(&mut reader, big.len()).unwrap(), None);
}

#[test]
fn a_stream_that_ends_inside_a_frame_is_an_error() {
    let mut wire = Vec::new();
    write_frame(&mut wire, b"payload", 100).unwrap();
    for cut in 1..wire.len() {
        let error = read_frame(&mut &wire[..cut], 100).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnexpectedEof, "cut at {cut}");
    }
}

#[test]
fn the_limit_applies_to_both_ends() {
    let mut wire = Vec::new();
    let error = write_frame(&mut wire, &[0; 11], 10).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(wire.is_empty(), "nothing may be sent of a refused frame");

    write_frame(&mut wire, &[0; 11], 11).unwrap();
    let error = read_frame(&mut wire.as_slice(), 10).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
}

/// The length is a claim by a stranger. Memory follows the bytes that arrive, not the claim.
#[test]
fn a_huge_claim_does_not_reserve_memory() {
    let mut wire = u32::MAX.to_le_bytes().to_vec();
    wire.extend(b"abc");
    let error = read_frame(&mut wire.as_slice(), usize::MAX).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
}
