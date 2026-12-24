//! The records the nonvolatile storage ([`crate::nvram`]) holds, one to a bank: the card's own
//! ([`CardRecord`], bank 1) and the system's ([`SystemRecord`], bank 2), and the code the card's
//! programs keep them in.
//!
//! A record is 50 bytes.  The card's code recalls a bank, checks its marks and its check
//! symbols, corrects what it can and copies the record into its storage: bank 1's to `3B00`,
//! bank 2's to `A14`; the outcome goes to a status block (`3B68` for bank 1, `A00` and `A70`
//! for bank 2; its byte 1 is 0 when the record was read as stored).  A bank that fails makes
//! the card's self-test post an error record and the card take defaults.
//!
//! The code, as the card's programs write a bank:
//!
//! 1. The record's even bytes and its odd bytes are two words of a Reed-Solomon code over
//!    GF(2^8) (the field of `x^8 + x^7 + x^3 + x^2 + 1`, `α` = `x`), each with four check
//!    symbols, the remainder by `(x - α)(x - α^2)(x - α^3)(x - α^4)`.  The record and the
//!    checks, interleaved the same way, are the 58-byte block.
//! 2. Each pair of the block's bytes, followed by two more, is a word of the code with roots
//!    `α^9` and `α^10`: those two bytes make a second, mixed copy of the block, 58 bytes more.
//!    (So the copy's even and odd bytes are words of the first code too.)
//! 3. Word `i` of the block and word `i` of the copy make a long (the block's word high); its
//!    bits are transposed: bit `8j + k` goes to bit `4k + j`.  The 29 longs, high byte first,
//!    are 232 four-bit symbols, the high half of each byte first.
//! 4. The bank's cells take the symbols in order, passing over the marks: cells 0 and 255
//!    hold 3, cells `2^k` and `255 - 2^k` hold `C`.  The six cells left over hold 0.

/// The bytes of a record.
pub const RECORD: usize = 50;
/// The cells of a bank.
pub const BANK: usize = 256;
const BLOCK: usize = 58;
const LONGS: usize = BLOCK / 2;
const SYMBOLS: usize = LONGS * 8;
const MARK_ENDS: u8 = 0x3;
const MARK: u8 = 0xC;

/// Multiplication in GF(2^8) modulo `x^8 + x^7 + x^3 + x^2 + 1`.
fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= 0x8D;
        }
        b >>= 1;
    }
    p
}

fn alpha(power: u32) -> u8 {
    (0..power).fold(1, |v, _| mul(v, 2))
}

/// The monic polynomial with these roots, highest power first (its leading 1 left out).
fn generator(roots: &[u8]) -> Vec<u8> {
    let mut g = vec![1u8];
    for &r in roots {
        let mut n = vec![0u8; g.len() + 1];
        for (j, &c) in g.iter().enumerate() {
            n[j] ^= c;
            n[j + 1] ^= mul(c, r);
        }
        g = n;
    }
    g.remove(0);
    g
}

/// The check symbols of a systematic word: the remainder of `data(x) x^n` by the generator.
fn checks(data: impl Iterator<Item = u8>, g: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; g.len()];
    for d in data {
        let f = d ^ r[0];
        r.remove(0);
        r.push(0);
        for (x, &c) in r.iter_mut().zip(g) {
            *x ^= mul(f, c);
        }
    }
    r
}

/// The record with its checks and its mixed copy (steps 1 and 2).
fn block(record: &[u8; RECORD]) -> [u8; 2 * BLOCK] {
    let main = generator(&[alpha(1), alpha(2), alpha(3), alpha(4)]);
    let pair = generator(&[alpha(9), alpha(10)]);
    let mut b = [0u8; 2 * BLOCK];
    b[..RECORD].copy_from_slice(record);
    for half in 0..2 {
        let c = checks(record.iter().skip(half).step_by(2).copied(), &main);
        for (j, x) in c.into_iter().enumerate() {
            b[RECORD + 2 * j + half] = x;
        }
    }
    for i in 0..LONGS {
        let c = checks(b[2 * i..2 * i + 2].iter().copied(), &pair);
        b[BLOCK + 2 * i] = c[0];
        b[BLOCK + 2 * i + 1] = c[1];
    }
    b
}

fn transpose(v: u32, to: impl Fn(u32) -> u32) -> u32 {
    (0..32).filter(|b| v >> b & 1 != 0).fold(0, |o, b| o | 1 << to(b))
}

/// The mark a cell holds, if it is one of the marks.
fn mark(cell: usize) -> Option<u8> {
    match cell {
        0 | 255 => Some(MARK_ENDS),
        k if k.is_power_of_two() || (255 - k).is_power_of_two() => Some(MARK),
        _ => None,
    }
}

/// The cells of a bank that hold a record's code.
pub fn encode(record: &[u8; RECORD]) -> [u8; BANK] {
    let b = block(record);
    let mut symbols = Vec::with_capacity(SYMBOLS);
    for i in 0..LONGS {
        let v = u32::from_be_bytes([b[2 * i], b[2 * i + 1], b[BLOCK + 2 * i], b[BLOCK + 2 * i + 1]]);
        for byte in transpose(v, |b| (b % 8) * 4 + b / 8).to_be_bytes() {
            symbols.extend([byte >> 4, byte & 0xF]);
        }
    }
    let mut symbols = symbols.into_iter();
    let mut cells = [0u8; BANK];
    for (k, c) in cells.iter_mut().enumerate() {
        *c = mark(k).unwrap_or_else(|| symbols.next().unwrap_or(0));
    }
    cells
}

/// Why a bank's cells are not a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// A mark cell does not hold its mark.
    Marks,
    /// The check symbols do not agree with the record (the card's code may still correct it;
    /// this decoder does not).
    Checks,
}

/// The record a bank's cells hold (the low four bits of each of 256 cells).
pub fn decode(cells: &[u8]) -> Result<[u8; RECORD], Unreadable> {
    if cells.len() != BANK || (0..BANK).any(|k| mark(k).is_some_and(|m| cells[k] & 0xF != m)) {
        return Err(Unreadable::Marks);
    }
    let symbols: Vec<u8> = (0..BANK).filter(|&k| mark(k).is_none()).take(SYMBOLS).map(|k| cells[k] & 0xF).collect();
    let mut b = [0u8; 2 * BLOCK];
    for (i, s) in symbols.chunks(8).enumerate() {
        let v = s.iter().fold(0u32, |v, &x| v << 4 | u32::from(x));
        let w = transpose(v, |b| (b % 4) * 8 + b / 4).to_be_bytes();
        b[2 * i..2 * i + 2].copy_from_slice(&w[..2]);
        b[BLOCK + 2 * i..BLOCK + 2 * i + 2].copy_from_slice(&w[2..]);
    }
    let mut record = [0u8; RECORD];
    record.copy_from_slice(&b[..RECORD]);
    if block(&record) != b {
        return Err(Unreadable::Checks);
    }
    Ok(record)
}

/// The card's own record (bank 1; the card's code recalls it to `3B00`).  The card's code
/// reads the first eight bytes; the rest is 0 here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardRecord {
    /// Bytes 0-1: the card's type, as four hex digits (`2507`); the card's program copies it
    /// with the level to its status for the system (`AA0`) and looks for another type.
    pub card_type: u16,
    /// Bytes 2-3: the card's level.
    pub level: u16,
    /// Bytes 4-7: the load id of the program the card asks the system for when it takes its
    /// load from the system.
    pub load_id: u32,
}

impl CardRecord {
    pub fn bytes(&self) -> [u8; RECORD] {
        let mut r = [0u8; RECORD];
        r[0..2].copy_from_slice(&self.card_type.to_be_bytes());
        r[2..4].copy_from_slice(&self.level.to_be_bytes());
        r[4..8].copy_from_slice(&self.load_id.to_be_bytes());
        r
    }

    /// The fields of a record (bytes 8-49 are not taken).
    pub fn from_bytes(r: &[u8; RECORD]) -> CardRecord {
        CardRecord { card_type: be16(r, 0), level: be16(r, 2), load_id: be32(r, 4) }
    }
}

/// The system's record (bank 2; the card's code recalls it to `A14`, where the system reads
/// it and writes it back with its service function that stores it).  The fields here are those
/// something reads; the rest is 0 here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemRecord {
    /// Bytes 0-3: the load id the card asks for when it loads its program from its disk; 0
    /// means the card's own choice.
    pub load_id: u32,
    /// Bytes 4-7: a word the system writes with the load id; nothing on the card reads it.
    pub word_4: u32,
    /// Bytes 8-15: the system's serial number as the system keeps it (byte 3 the plant, bytes
    /// 4-7 the sequence, hex digits).
    pub serial: [u8; 8],
    /// Bytes 29-32: the machine type, four EBCDIC characters.
    pub machine_type: [u8; 4],
    /// Bytes 33-36: the model, four EBCDIC characters.
    pub model: [u8; 4],
}

impl SystemRecord {
    pub fn bytes(&self) -> [u8; RECORD] {
        let mut r = [0u8; RECORD];
        r[0..4].copy_from_slice(&self.load_id.to_be_bytes());
        r[4..8].copy_from_slice(&self.word_4.to_be_bytes());
        r[8..16].copy_from_slice(&self.serial);
        r[29..33].copy_from_slice(&self.machine_type);
        r[33..37].copy_from_slice(&self.model);
        r
    }

    /// The fields of a record (the bytes not named are not taken).
    pub fn from_bytes(r: &[u8; RECORD]) -> SystemRecord {
        let take = |at: usize| -> [u8; 4] { [r[at], r[at + 1], r[at + 2], r[at + 3]] };
        let mut serial = [0u8; 8];
        serial.copy_from_slice(&r[8..16]);
        SystemRecord { load_id: be32(r, 0), word_4: be32(r, 4), serial, machine_type: take(29), model: take(33) }
    }
}

/// Text as four EBCDIC characters (digits, capital letters and blanks; anything else is 0),
/// padded with blanks.
pub fn ebcdic4(text: &str) -> [u8; 4] {
    let mut out = [0x40u8; 4];
    for (o, c) in out.iter_mut().zip(text.chars()) {
        *o = match c {
            '0'..='9' => 0xF0 + (c as u8 - b'0'),
            'A'..='I' => 0xC1 + (c as u8 - b'A'),
            'J'..='R' => 0xD1 + (c as u8 - b'J'),
            'S'..='Z' => 0xE2 + (c as u8 - b'S'),
            ' ' => 0x40,
            _ => 0,
        };
    }
    out
}

fn be16(r: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([r[at], r[at + 1]])
}

fn be32(r: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_and_its_generators() {
        assert_eq!(mul(0x80, 2), 0x8D, "x^8 = x^7 + x^3 + x^2 + 1");
        assert_eq!(alpha(255), 1);
        assert_eq!((1..255).filter(|&k| alpha(k) == 1).count(), 0, "α is primitive");
        // a word of each code evaluates to 0 at every root
        let eval = |w: &[u8], r: u8| w.iter().fold(0u8, |v, &c| mul(v, r) ^ c);
        let rec: [u8; RECORD] = core::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0x5A);
        let b = block(&rec);
        for half in 0..2 {
            let word: Vec<u8> = b[..BLOCK].iter().skip(half).step_by(2).copied().collect();
            for k in 1..=4 {
                assert_eq!(eval(&word, alpha(k)), 0);
            }
            let copy: Vec<u8> = b[BLOCK..].iter().skip(half).step_by(2).copied().collect();
            assert_eq!(eval(&copy, alpha(3)), 0, "the copy is a word of the first code too");
        }
        for i in 0..LONGS {
            let w = [b[2 * i], b[2 * i + 1], b[BLOCK + 2 * i], b[BLOCK + 2 * i + 1]];
            assert_eq!((eval(&w, alpha(9)), eval(&w, alpha(10))), (0, 0));
        }
    }

    #[test]
    fn marks_and_symbols_fill_the_bank() {
        assert_eq!((0..BANK).filter(|&k| mark(k).is_some()).count(), 18);
        assert_eq!(BANK - 18 - SYMBOLS, 6);
        let cells = encode(&[0; RECORD]);
        assert_eq!((cells[0], cells[1], cells[127], cells[128], cells[254], cells[255]), (3, 0xC, 0xC, 0xC, 0xC, 3));
        let left: Vec<usize> = (0..BANK).filter(|&k| mark(k).is_none()).skip(SYMBOLS).collect();
        assert_eq!(left, [245, 246, 248, 249, 250, 252]);
        assert!(left.iter().all(|&k| cells[k] == 0), "the cells left over");
        assert!(cells.iter().all(|&c| c < 16));
    }

    #[test]
    fn records_come_back_and_a_changed_cell_is_seen() {
        let card = CardRecord { card_type: 0x2507, level: 1, load_id: 0x1234_5678 };
        let cells = encode(&card.bytes());
        assert_eq!(decode(&cells).map(|r| CardRecord::from_bytes(&r)), Ok(card));
        let sys = SystemRecord { load_id: 0, word_4: 0, serial: [0, 0, 0, 0x10, 0, 0, 0, 1], machine_type: ebcdic4("9404"), model: ebcdic4("B10") };
        assert_eq!(sys.model, [0xC2, 0xF1, 0xF0, 0x40]);
        let mut cells = encode(&sys.bytes());
        assert_eq!(decode(&cells).map(|r| SystemRecord::from_bytes(&r)), Ok(sys));
        cells[3] ^= 1;
        assert_eq!(decode(&cells), Err(Unreadable::Checks));
        cells[3] ^= 1;
        cells[64] = 0;
        assert_eq!(decode(&cells), Err(Unreadable::Marks));
        assert_eq!(decode(&[0; BANK]), Err(Unreadable::Marks), "a blank bank");
    }
}
