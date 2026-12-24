//! The identification ROS of a communications adapter card, built from typed fields.
//!
//! The layout the card's code reads: a 16-byte header (byte 0: 1 = the bytes are contiguous on
//! the bus, anything else = one byte in each odd address; word 2: the directory's entries; byte
//! 8: the card's id; byte 9: its ports; word 14: makes the header's CRC come to [`RESIDUE`]),
//! then the directory, one 10-byte entry a record (long offset, word length, word CRC of the
//! record, word key), then the records.  The CRC is the 16-bit one of [`crc`].  The contents
//! are this crate's construction: what a card would hold beyond what its code reads is not
//! known.

/// What the CRC of a header that is right comes to.
pub const RESIDUE: u16 = 0x1D0F;

/// The CRC the card's code computes over a ROS's header and records (CCITT polynomial, from
/// FFFF, the bytes taken low bit last).
pub fn crc(data: &[u8]) -> u16 {
    let mut d1: u32 = 0xFFFF;
    for &b in data {
        d1 = (d1 >> 8 | d1 << 8) & 0xFFFF;
        let lo = (u32::from(b) ^ d1) & 0xFF;
        let mut d0 = (d1 & 0xFF00) | (lo ^ (lo >> 4));
        let t = (d0 & 0xFF) << 5 & 0xFFFF;
        d0 ^= t;
        d1 = ((t << 7) & 0xFFFF) ^ d0;
    }
    d1 as u16
}

/// A record's key: two EBCDIC letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key(pub u16);

impl Key {
    /// "VA": the interrupt vectors the card wants.
    pub const VECTORS: Key = Key(0xE5C1);
    /// "VP": the card's product data.
    pub const PRODUCT: Key = Key(0xE5D7);
    /// "CO": code the card's program copies to its storage at `8C00` and calls at start-up,
    /// `D0` the card's entry in its port table: it sets each port's cable identifier.
    pub const CODE: Key = Key(0xC3D6);
    /// "BL": the length of a block of storage the card's program (OS/400 V2R1's) gets for the
    /// card at start-up and keeps for its line programs, one 12-byte entry a port.  It would
    /// run a "BN" record's code to fill the block; with none it clears the block.
    pub const BLOCK: Key = Key(0xC2D3);
}

/// The 6152's "CO" code (this crate's own, 68000): each port's cable identifier, in the port's
/// entry at +6, is the low four bits of what the port senses (`+2F`).  The card's program sends
/// that word to the system with the port's resource record; without it the system finds no
/// cable on the port's line.  The card's window is
/// `600000 + 8000 (s - 1)` for the slot `s` in the high four bits of the card entry's +5.
/// It keeps every register but `D0`, `D1`, `A0` and `A1`, as its caller wants.
pub const CABLE_ID_CODE: [u8; 38] = [
    0x20, 0x40, // movea.l d0,a0          the card's entry
    0x72, 0x00, // moveq #0,d1
    0x12, 0x28, 0x00, 0x05, // move.b 5(a0),d1  the slot, in bits 4-7
    0xE8, 0x09, // lsr.b #4,d1
    0x53, 0x81, // subq.l #1,d1
    0xE1, 0x89, // lsl.l #8,d1
    0xEF, 0x89, // lsl.l #7,d1           (s - 1) x 8000
    0x22, 0x41, // movea.l d1,a1
    0xD3, 0xFC, 0x00, 0x60, 0x00, 0x2F, // adda.l #60002F,a1  port 0's +2F
    0x72, 0x00, // moveq #0,d1
    0x12, 0x11, // move.b (a1),d1
    0x02, 0x01, 0x00, 0x0F, // andi.b #0F,d1
    0x31, 0x41, 0x00, 0x0E, // move.w d1,E(a0)  port 0's entry (the card's + 8) at +6
    0x4E, 0x75, // rts
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// The vectors wanted and the power of two they are aligned to (a 26-byte record).
    Vectors { wanted: u8, alignment: u8 },
    /// The product data: a type word and a model word, then zeros to `length` bytes.
    Product { kind: u16, model: u16, length: usize },
    /// Code the card's program runs at start-up ([`Key::CODE`]).
    Code(Vec<u8>),
    /// The length in bytes of the block the card's program keeps for the card ([`Key::BLOCK`]).
    Block { length: u16 },
}

impl Record {
    fn key(&self) -> Key {
        match self {
            Record::Vectors { .. } => Key::VECTORS,
            Record::Product { .. } => Key::PRODUCT,
            Record::Code(_) => Key::CODE,
            Record::Block { .. } => Key::BLOCK,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            &Record::Vectors { wanted, alignment } => {
                let mut d = vec![0u8; 26];
                d[0] = wanted;
                d[1] = alignment;
                d
            }
            &Record::Product { kind, model, length } => {
                let mut d = vec![0u8; length.max(4)];
                d[..2].copy_from_slice(&kind.to_be_bytes());
                d[2..4].copy_from_slice(&model.to_be_bytes());
                d
            }
            Record::Code(code) => code.clone(),
            Record::Block { length } => length.to_be_bytes().to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ros {
    pub card_id: u8,
    pub ports: u8,
    pub records: Vec<Record>,
}

impl Ros {
    /// A 6152 EIA-232 / V.24 adapter's ROS as this crate builds it: card id 34 (the id the
    /// card's program takes for a one-port line card, and tests at start-up), one port, eight
    /// interrupt vectors on an eight-aligned base, and a product record of type 6152 model 001
    /// whose serial and the rest are zeros, 36h bytes long (the last byte the program copies),
    /// and the code that gives the port its cable identifier ([`CABLE_ID_CODE`]): without it
    /// the port reaches the system with none, and OS/400 refuses its line's cable.  The block
    /// of [`Key::BLOCK`] is one entry long: without the record OS/400 V2R1's line program
    /// finds no block and stores its entry at address 8.
    pub fn adapter_6152() -> Ros {
        Ros {
            card_id: 0x34,
            ports: 1,
            records: vec![Record::Vectors { wanted: 8, alignment: 3 }, Record::Product { kind: 0x6152, model: 1, length: 0x36 }, Record::Code(CABLE_ID_CODE.to_vec()), Record::Block { length: 12 }],
        }
    }

    /// The image, as the card holds it (its bytes in order).
    pub fn build(&self) -> Vec<u8> {
        let n = self.records.len();
        let mut directory = Vec::with_capacity(10 * n);
        let mut body = Vec::new();
        let start = 16 + 10 * n;
        for r in &self.records {
            let d = r.bytes();
            directory.extend_from_slice(&((start + body.len()) as u32).to_be_bytes());
            directory.extend_from_slice(&(d.len() as u16).to_be_bytes());
            directory.extend_from_slice(&crc(&d).to_be_bytes());
            directory.extend_from_slice(&r.key().0.to_be_bytes());
            body.extend(d);
        }
        let mut header = [0u8; 16];
        header[2..4].copy_from_slice(&(n as u16).to_be_bytes());
        header[8] = self.card_id;
        header[9] = self.ports;
        if let Some(fix) = (0..=u16::MAX).find(|&v| {
            header[14..].copy_from_slice(&v.to_be_bytes());
            crc(&header) == RESIDUE
        }) {
            header[14..].copy_from_slice(&fix.to_be_bytes());
        }
        let mut out = header.to_vec();
        out.extend(directory);
        out.extend(body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_comes_to_the_residue_and_each_record_to_its_entry() {
        let ros = Ros { card_id: 0x34, ports: 1, records: vec![Record::Vectors { wanted: 8, alignment: 3 }, Record::Product { kind: 0x6152, model: 1, length: 0x36 }] };
        let image = ros.build();
        assert_eq!(crc(&image[..16]), RESIDUE);
        assert_eq!((image[8], image[9], u16::from_be_bytes([image[2], image[3]])), (0x34, 1, 2));
        for k in 0..2 {
            let e = &image[16 + 10 * k..26 + 10 * k];
            let (at, len) = (u32::from_be_bytes([e[0], e[1], e[2], e[3]]) as usize, usize::from(u16::from_be_bytes([e[4], e[5]])));
            assert_eq!(crc(&image[at..at + len]), u16::from_be_bytes([e[6], e[7]]));
        }
        assert_eq!(&image[36..38], &[8, 3]);
        assert_eq!(image.len(), 16 + 20 + 26 + 0x36);
    }

    #[test]
    fn the_6152_s_ros_is_one_port_with_its_four_records() {
        let image = Ros::adapter_6152().build();
        assert_eq!(image.len(), 16 + 40 + 0x1A + 0x36 + CABLE_ID_CODE.len() + 2);
        assert_eq!((image[8], image[9], u16::from_be_bytes([image[2], image[3]])), (0x34, 1, 4), "id, ports, records");
        assert_eq!(crc(&image[..16]), RESIDUE);
        // the two records the bench's image had, with the same CRCs, then the code and the block's length
        assert_eq!(&image[16..26], &[0, 0, 0, 0x38, 0, 0x1A, 0xCD, 0x3F, 0xE5, 0xC1], "VA");
        assert_eq!(&image[26..36], &[0, 0, 0, 0x52, 0, 0x36, 0xC7, 0xB4, 0xE5, 0xD7], "VP");
        assert_eq!(&image[0x52..0x56], &[0x61, 0x52, 0, 1], "type 6152 model 001");
        let co = &image[36..46];
        assert_eq!((&co[..4], &co[8..]), (&[0, 0, 0, 0x88][..], &[0xC3, 0xD6][..]), "CO");
        assert_eq!(&image[0x88..0x88 + CABLE_ID_CODE.len()], &CABLE_ID_CODE[..]);
        assert_eq!(u16::from_be_bytes([co[6], co[7]]), crc(&CABLE_ID_CODE));
        let bl = &image[46..56];
        assert_eq!((&bl[..6], &bl[8..]), (&[0, 0, 0, 0xAE, 0, 2][..], &[0xC2, 0xD3][..]), "BL");
        assert_eq!(&image[0xAE..], &[0, 12], "one 12-byte entry, the port's");
    }

    #[test]
    fn the_crc_is_the_ccitt_one() {
        // CRC-16/CCITT from FFFF of "123456789" is 29B1
        assert_eq!(crc(b"123456789"), 0x29B1);
    }
}
