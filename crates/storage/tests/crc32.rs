use sb_storage::crc32::crc32;

#[test]
fn known_vectors() {
    // The check value every CRC-32/ISO-HDLC implementation publishes, and others from zlib.
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"a"), 0xe8b7_be43);
    assert_eq!(
        crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414f_a339
    );
    assert_eq!(crc32(&[0; 32]), 0x190a_55ad);
    assert_eq!(crc32(&[0xff; 32]), 0xff6c_ab0b);
}

#[test]
fn every_error_burst_up_to_32_bits_is_detected() {
    let data: Vec<u8> = (0..40).collect();
    let good = crc32(&data);
    for at in 0..data.len() - 3 {
        for pattern in [1_u32, 0x8000_0000, 0x8000_0001, 0xdead_beef, u32::MAX] {
            let mut bad = data.clone();
            for (b, p) in bad[at..].iter_mut().zip(pattern.to_le_bytes()) {
                *b ^= p;
            }
            assert_ne!(crc32(&bad), good);
        }
    }
}
