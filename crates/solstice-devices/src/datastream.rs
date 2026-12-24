//! A 5250 outbound datastream read once, as the commands and orders a station takes it for.
//!
//! Where a command starts is not marked in the bytes: `04` leads a command, and `04` is also a
//! row, a column, a length byte or a control byte inside an order.  Only a reader that takes
//! each order by its own length knows which is which, so there is one such reader, here, and
//! everything that asks what a datastream holds asks it: the display, which applies the tokens
//! to its screen ([`crate::display5250`]), and a controller, which acts on the commands.
//!
//! The reader keeps no screen.  It answers what the bytes are, never what they did: how far a
//! Repeat to Address ran, or whether the station took a command at all, is the display's.

/// ESC, which leads every 5250 command.
pub const ESC: u8 = 0x04;

/// The commands that carry two control bytes after the command byte.  A Write Error Code
/// (`04 21`) carries none: an optional Insert Cursor order and the error line's text follow it
/// (SA21-9247-06 2-12).  `04 72` is in the set
/// although the ReadType 2 suffix is two bytes: at the end of a datastream there is nothing
/// to consume, and that is the only place it occurs.
pub const WITH_CONTROL: [u8; 8] = [0x11, 0x52, 0x42, 0x62, 0x72, 0x5f, 0x82, 0x53];

/// Write To Display, the one command whose orders follow it.
pub const WRITE_TO_DISPLAY: u8 = 0x11;

/// The name of a command byte; `""` for one no table names.
pub fn command_name(code: u8) -> &'static str {
    match code {
        0x40 => "Clear Unit",
        0x11 => "Write To Display",
        0x52 => "Read MDT Fields",
        0x42 => "Read Input Fields",
        0x50 => "Clear Format Table",
        0x62 => "Read Screen",
        0x72 => "Read Immediate",
        0x20 => "Clear Unit Alternate",
        0x21 => "Write Error Code",
        0x02 => "Save Screen",
        0x12 => "Restore Screen",
        0x53 => "Roll",
        0x5f => "Read MDT Alt",
        0x82 => "Read Immediate Alt",
        0xf3 | 0x70 => "Write Structured Field",
        _ => "",
    }
}

/// Is this command byte a Write Structured Field?
pub fn is_structured_field(code: u8) -> bool {
    matches!(code, 0xf3 | 0x70)
}

/// One command or order of a datastream.  Slices are the datastream's own bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token<'a> {
    /// `04 code` and what the command carries after its code: two control bytes
    /// ([`WITH_CONTROL`]; fewer where the datastream ends first), a Clear Unit Alternate's one
    /// parameter byte, or a Write Structured Field's fields, which `fields` also gives one by
    /// one ([`crate::text::split_fields`]).
    Command { code: u8, control: &'a [u8], fields: Vec<&'a [u8]> },
    /// Bytes after a command that is not a Write To Display, up to the next command: no order
    /// is read there.
    Outside(&'a [u8]),
    /// `01 len`: a Start of Header's bytes after its length byte.
    Header(&'a [u8]),
    /// `11 row col`.
    SetAddress { row: u8, col: u8 },
    /// `13 row col`.
    InsertCursor { row: u8, col: u8 },
    /// `02 row col byte`: `byte` repeated through the address.
    Repeat { row: u8, col: u8, byte: u8 },
    /// `12 row col` and the attribute types after it: the bytes below `20` that are not
    /// themselves an order or a command.
    Erase { row: u8, col: u8, types: &'a [u8] },
    /// `1d`: the field format word, any field control words, the attribute, the length, and
    /// the initial data: up to `len` bytes that are text or nulls.
    Field { ffw: u16, fcws: Vec<u16>, attr: u8, len: u16, data: &'a [u8] },
    /// `10 ll ll` and its bytes, painted as they are.
    Transparent(&'a [u8]),
    /// A display attribute, `20`..`3f`: one cell.
    Attribute(u8),
    /// A run of text and nulls, a cell each.  A null is data: it takes a position.
    Text(&'a [u8]),
    /// `03`: taken, and nothing done with it.
    Skipped(u8),
    /// A byte a station decodes as no order.
    Unknown(u8),
    /// A command or an order the end of the datastream cut short, by its first byte.  Nothing
    /// follows it.
    Truncated(u8),
}

/// The tokens of `b`, each with the offset of its first byte.
pub fn tokens(b: &[u8]) -> Tokens<'_> {
    Tokens { b, i: 0, in_wtd: false }
}

/// The commands of `b` alone, in order: `(code, control, fields)` of each [`Token::Command`].
pub fn commands<'a>(b: &'a [u8]) -> impl Iterator<Item = (u8, &'a [u8], Vec<&'a [u8]>)> + 'a {
    tokens(b).filter_map(|(_, t)| match t {
        Token::Command { code, control, fields } => Some((code, control, fields)),
        _ => None,
    })
}

/// [`tokens`]' iterator.
#[derive(Debug, Clone)]
pub struct Tokens<'a> {
    b: &'a [u8],
    i: usize,
    in_wtd: bool,
}

impl<'a> Tokens<'a> {
    fn command(&mut self) -> Token<'a> {
        let (b, n) = (self.b, self.b.len());
        let Some(&code) = b.get(self.i + 1) else {
            self.i = n;
            return Token::Truncated(ESC);
        };
        let from = self.i + 2;
        let mut end = from;
        let mut fields = Vec::new();
        if WITH_CONTROL.contains(&code) {
            end = (from + 2).min(n);
        } else if code == 0x20 && from < n {
            // Clear Unit Alternate carries one parameter byte (SA21-9247-06 2-10).
            end = from + 1;
        } else if is_structured_field(code) {
            let (split, used) = crate::text::split_fields(&b[from..]);
            fields = split;
            end = from + used;
        }
        self.i = end;
        self.in_wtd = code == WRITE_TO_DISPLAY;
        Token::Command { code, control: &b[from..end], fields }
    }

    fn order(&mut self) -> Token<'a> {
        let (b, n, i) = (self.b, self.b.len(), self.i);
        let x = b[i];
        let is_text = |c: u8| c >= 0x40 || c == 0x00;
        let token = match x {
            0x01 => b.get(i + 1).map(|&len| {
                let end = (i + 2 + len as usize).min(n);
                (end, Token::Header(&b[i + 2..end]))
            }),
            0x11 | 0x13 => match (b.get(i + 1), b.get(i + 2)) {
                (Some(&row), Some(&col)) => {
                    Some((i + 3, if x == 0x11 { Token::SetAddress { row, col } } else { Token::InsertCursor { row, col } }))
                }
                _ => None,
            },
            0x02 => match (b.get(i + 1), b.get(i + 2), b.get(i + 3)) {
                (Some(&row), Some(&col), Some(&byte)) => Some((i + 4, Token::Repeat { row, col, byte })),
                _ => None,
            },
            0x12 => match (b.get(i + 1), b.get(i + 2)) {
                (Some(&row), Some(&col)) => {
                    let from = i + 3;
                    let more = b[from..].iter().position(|&c| c >= 0x20 || matches!(c, 0x02 | 0x11 | 0x12 | 0x13 | 0x1d | ESC));
                    let end = more.map_or(n, |p| from + p);
                    Some((end, Token::Erase { row, col, types: &b[from..end] }))
                }
                _ => None,
            },
            0x1d => self.field(),
            0x10 => match (b.get(i + 1), b.get(i + 2)) {
                (Some(&l0), Some(&l1)) => {
                    let end = (i + 3 + u16::from_be_bytes([l0, l1]) as usize).min(n);
                    Some((end, Token::Transparent(&b[i + 3..end])))
                }
                _ => None,
            },
            0x03 => Some((i + 1, Token::Skipped(x))),
            0x20..=0x3f => Some((i + 1, Token::Attribute(x))),
            _ if is_text(x) => {
                let end = b[i..].iter().position(|&c| !is_text(c)).map_or(n, |p| i + p);
                Some((end, Token::Text(&b[i..end])))
            }
            _ => Some((i + 1, Token::Unknown(x))),
        };
        match token {
            Some((end, token)) => {
                self.i = end;
                token
            }
            None => {
                self.i = n;
                Token::Truncated(x)
            }
        }
    }

    /// A Start of Field at `self.i`, and where it ends; `None` when the datastream ends
    /// inside it.
    fn field(&self) -> Option<(usize, Token<'a>)> {
        let (b, n) = (self.b, self.b.len());
        let mut i = self.i;
        let ffw = u16::from_be_bytes([*b.get(i + 1)?, *b.get(i + 2)?]);
        i += 3;
        let mut fcws = Vec::new();
        while i + 1 < n && (b[i] & 0xc0) == 0x80 {
            fcws.push(u16::from_be_bytes([b[i], b[i + 1]]));
            i += 2;
        }
        let attr = *b.get(i)?;
        let len = u16::from_be_bytes([*b.get(i + 1)?, *b.get(i + 2)?]);
        i += 3;
        // A null is field data: an empty input field's initial data is `len` nulls.
        let most = (i + len as usize).min(n);
        let end = b[i..most].iter().position(|&c| !(c >= 0x40 || c == 0x00)).map_or(most, |p| i + p);
        Some((end, Token::Field { ffw, fcws, attr, len, data: &b[i..end] }))
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = (usize, Token<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let (b, n, start) = (self.b, self.b.len(), self.i);
        if start >= n {
            return None;
        }
        let token = if b[start] == ESC {
            self.command()
        } else if !self.in_wtd {
            let end = b[start..].iter().position(|&c| c == ESC).map_or(n, |p| start + p);
            self.i = end;
            Token::Outside(&b[start..end])
        } else {
            self.order()
        };
        Some((start, token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(b: &[u8]) -> Vec<(usize, Token<'_>)> {
        tokens(b).collect()
    }

    #[test]
    fn a_command_takes_its_control_bytes_and_a_write_to_display_its_orders() {
        let ds = [0x04, 0x40, 0x04, 0x11, 0x00, 0x08, 0x11, 0x02, 0x03, 0x20, 0xc1, 0x00, 0xc2, 0x13, 0x05, 0x06, 0x04, 0x52, 0x00, 0x00];
        assert_eq!(
            all(&ds),
            vec![
                (0, Token::Command { code: 0x40, control: &[], fields: vec![] }),
                (2, Token::Command { code: 0x11, control: &[0x00, 0x08], fields: vec![] }),
                (6, Token::SetAddress { row: 2, col: 3 }),
                (9, Token::Attribute(0x20)),
                (10, Token::Text(&[0xc1, 0x00, 0xc2])),
                (13, Token::InsertCursor { row: 5, col: 6 }),
                (16, Token::Command { code: 0x52, control: &[0x00, 0x00], fields: vec![] }),
            ]
        );
    }

    /// The bytes of an order are not a command, whatever they are: row 4 with column 17, 64
    /// or 80 spells Write To Display, Clear Unit and Clear Format Table.
    #[test]
    fn an_address_of_row_4_is_no_command() {
        for col in [0x11, 0x40, 0x50, 0x20] {
            let ds = [0x04, 0x11, 0x00, 0x00, 0x11, 0x04, col, 0x20, 0xc8, 0x02, 0x04, col, 0x40, 0x13, 0x04, col];
            let codes: Vec<u8> = commands(&ds).map(|(code, ..)| code).collect();
            assert_eq!(codes, [0x11], "column {col:#04x}");
            let got = all(&ds);
            assert_eq!(got[1], (4, Token::SetAddress { row: 4, col }));
            assert_eq!(got[4], (9, Token::Repeat { row: 4, col, byte: 0x40 }));
            assert_eq!(got[5], (13, Token::InsertCursor { row: 4, col }));
        }
    }

    #[test]
    fn a_field_takes_its_control_words_and_its_data_by_length() {
        // FFW 4000, FCW 8101, attribute 24, length 4; two of the four are sent, then an SBA.
        let ds = [0x04, 0x11, 0x00, 0x00, 0x1d, 0x40, 0x00, 0x81, 0x01, 0x24, 0x00, 0x04, 0xc1, 0x00, 0x11, 0x01, 0x01];
        let got = all(&ds);
        assert_eq!(got[1], (4, Token::Field { ffw: 0x4000, fcws: vec![0x8101], attr: 0x24, len: 4, data: &[0xc1, 0x00] }));
        assert_eq!(got[2], (14, Token::SetAddress { row: 1, col: 1 }));
        // The length bounds the data: text after the field's own is a run of its own.
        let ds = [0x04, 0x11, 0x00, 0x00, 0x1d, 0x40, 0x00, 0x24, 0x00, 0x01, 0xc1, 0xc2];
        let got = all(&ds);
        assert_eq!(got[1], (4, Token::Field { ffw: 0x4000, fcws: vec![], attr: 0x24, len: 1, data: &[0xc1] }));
        assert_eq!(got[2], (11, Token::Text(&[0xc2])));
    }

    #[test]
    fn a_header_an_erase_and_transparent_data_are_taken_by_their_lengths() {
        // An erase's types run to the next order: the Set Buffer Address ends them here.
        let ds = [0x04, 0x11, 0x00, 0x00, 0x01, 0x03, 0x00, 0x04, 0x11, 0x10, 0x00, 0x02, 0x04, 0x40, 0x12, 0x02, 0x50, 0x00, 0x01, 0x11, 0x01, 0x01, 0x03, 0x05];
        assert_eq!(
            all(&ds)[1..],
            [
                (4, Token::Header(&[0x00, 0x04, 0x11])),
                (9, Token::Transparent(&[0x04, 0x40])),
                (14, Token::Erase { row: 2, col: 0x50, types: &[0x00, 0x01] }),
                (19, Token::SetAddress { row: 1, col: 1 }),
                (22, Token::Skipped(0x03)),
                (23, Token::Unknown(0x05)),
            ]
        );
    }

    #[test]
    fn nothing_is_an_order_outside_a_write_to_display() {
        let ds = [0x11, 0x01, 0x04, 0x62, 0x00, 0x00, 0x1d, 0x40, 0x04, 0x02];
        assert_eq!(
            all(&ds),
            vec![
                (0, Token::Outside(&[0x11, 0x01])),
                (2, Token::Command { code: 0x62, control: &[0x00, 0x00], fields: vec![] }),
                (6, Token::Outside(&[0x1d, 0x40])),
                (8, Token::Command { code: 0x02, control: &[], fields: vec![] }),
            ]
        );
    }

    #[test]
    fn a_clear_unit_alternate_takes_one_byte_and_a_structured_field_its_fields() {
        // Two fields of class D9 back to back, the second's length byte the next thing after
        // the first; then a command.
        let ds = [0x04, 0x20, 0x00, 0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00, 0x00, 0x04, 0xd9, 0x32, 0x04, 0x40];
        let got = all(&ds);
        assert_eq!(got[0], (0, Token::Command { code: 0x20, control: &[0x00], fields: vec![] }));
        assert_eq!(
            got[1],
            (3, Token::Command { code: 0xf3, control: &ds[5..14], fields: vec![&ds[5..10], &ds[10..14]] })
        );
        assert_eq!(got[2], (14, Token::Command { code: 0x40, control: &[], fields: vec![] }));
    }

    #[test]
    fn what_the_end_cuts_short_is_named_and_ends_the_tokens() {
        assert_eq!(all(&[0x04]), vec![(0, Token::Truncated(ESC))]);
        assert_eq!(all(&[0x04, 0x11, 0x00]), vec![(0, Token::Command { code: 0x11, control: &[0x00], fields: vec![] })]);
        for order in [&[0x01][..], &[0x11, 0x01], &[0x13], &[0x02, 0x01, 0x01], &[0x12, 0x01], &[0x1d, 0x40], &[0x1d, 0x40, 0x00, 0x24, 0x00], &[0x10, 0x00]] {
            let mut ds = vec![0x04, 0x11, 0x00, 0x00];
            ds.extend_from_slice(order);
            assert_eq!(all(&ds).last(), Some(&(4, Token::Truncated(order[0]))), "{order:02x?}");
        }
        // A header and transparent data shorter than they say are what was sent.
        assert_eq!(all(&[0x04, 0x11, 0x00, 0x00, 0x01, 0x09, 0xaa])[1], (4, Token::Header(&[0xaa])));
        assert_eq!(all(&[0x04, 0x11, 0x00, 0x00, 0x10, 0x00, 0x09, 0xaa])[1], (4, Token::Transparent(&[0xaa])));
    }

    /// Every byte belongs to exactly one token: the offsets rise and the tokens leave no gap.
    #[test]
    fn the_tokens_cover_the_datastream() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..2000 {
            let mut ds = Vec::new();
            for _ in 0..40 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                // weighted towards the bytes that mean something
                const LIKELY: [u8; 16] = [0x04, 0x11, 0x04, 0x1d, 0x12, 0x02, 0x13, 0x01, 0x10, 0x00, 0x40, 0xf3, 0x20, 0xd9, 0x80, 0x03];
                ds.push(if seed & 3 == 0 { (seed >> 8) as u8 } else { LIKELY[(seed >> 8) as usize % 16] });
            }
            let got = all(&ds);
            let mut at = 0;
            for (k, (offset, token)) in got.iter().enumerate() {
                assert_eq!(*offset, at, "{ds:02x?}");
                at = match got.get(k + 1) {
                    Some((next, _)) => *next,
                    None => ds.len(),
                };
                assert!(at > *offset, "a token takes at least a byte: {token:?} in {ds:02x?}");
            }
        }
    }
}
