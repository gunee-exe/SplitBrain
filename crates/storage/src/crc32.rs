//! CRC-32/ISO-HDLC (the zlib and Ethernet one), one table lookup per byte.

const TABLE: [u32; 256] = {
    // The polynomial 0x04C11DB7 with its bits reversed, because bytes are fed in LSB first.
    const POLY: u32 = 0xedb8_8320;
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (crc >> 8) ^ TABLE[usize::from(crc as u8 ^ byte)]
    })
}
