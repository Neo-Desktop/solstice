//! The GDB remote serial protocol's framing: `$payload#cs`, the checksum the modulo-256 sum of
//! the payload's bytes in two hex digits, `}` escaping (the next byte xor 0x20), run-length
//! encoding (`x*n` repeats `x` n-29 times), the `+`/`-` acknowledgements and the out-of-band
//! interrupt byte 0x03 (GDB manual, "Remote Protocol", "Overview" and "Interrupts").
//!
//! The decoder takes bytes as they arrive, in any fragments, and yields what they complete; a
//! packet with a bad checksum, bad checksum digits or an oversized payload is reported, never
//! taken.

/// The largest payload taken; a longer one is dropped as malformed.
pub const MAX_PAYLOAD: usize = 0x4000 + 0x100;

/// What the bytes received complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A packet whose checksum held: its payload, unescaped and run-length decoded.
    Packet(Vec<u8>),
    /// A packet refused: its checksum did not hold, its digits were not hex, it was too long
    /// or it did not decode.  Answered with `-` in acknowledgement mode.
    Bad(&'static str),
    /// `+`: the last packet sent arrived.
    Ack,
    /// `-`: the last packet sent must be sent again.
    Nak,
    /// 0x03 outside a packet: the client's interrupt (Ctrl-C).
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Between packets.
    Idle,
    /// In the payload.
    Body,
    /// The first checksum digit; then the second, the first held.
    Sum1,
    Sum2(u8),
}

/// The receiving side's state across fragments.
#[derive(Debug)]
pub struct Decoder {
    state: State,
    raw: Vec<u8>,
    overflow: bool,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder { state: State::Idle, raw: Vec::new(), overflow: false }
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The modulo-256 sum of `bytes`.
pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |s, b| s.wrapping_add(*b))
}

/// A received payload, `}` escapes and run-length runs undone; `None` when a run has nothing to
/// repeat, a count is out of range or the payload ends in an escape.
pub fn decode_payload(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'}' => {
                out.push(*raw.get(i + 1)? ^ 0x20);
                i += 2;
            }
            b'*' => {
                let last = *out.last()?;
                let n = raw.get(i + 1)?.checked_sub(29)?;
                out.extend(std::iter::repeat(last).take(usize::from(n)));
                i += 2;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

impl Decoder {
    /// Take `bytes`; what they complete, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        for &b in bytes {
            match self.state {
                State::Idle => match b {
                    b'$' => self.begin(),
                    b'+' => out.push(Event::Ack),
                    b'-' => out.push(Event::Nak),
                    0x03 => out.push(Event::Interrupt),
                    _ => {}
                },
                // a `$` in a payload starts the packet again (the client resynchronised)
                State::Body if b == b'$' => self.begin(),
                State::Body if b == b'#' => self.state = State::Sum1,
                State::Body => {
                    if self.raw.len() < MAX_PAYLOAD {
                        self.raw.push(b);
                    } else {
                        self.overflow = true;
                    }
                }
                State::Sum1 => match hex_digit(b) {
                    Some(h) => self.state = State::Sum2(h),
                    None => out.push(self.end_bad("checksum digits are not hex")),
                },
                State::Sum2(h) => {
                    let event = match hex_digit(b) {
                        None => self.end_bad("checksum digits are not hex"),
                        Some(l) if self.overflow => {
                            let _ = l;
                            self.end_bad("the packet is longer than the packet size")
                        }
                        Some(l) if (h << 4 | l) != checksum(&self.raw) => self.end_bad("the checksum does not hold"),
                        Some(_) => {
                            let raw = std::mem::take(&mut self.raw);
                            self.state = State::Idle;
                            match decode_payload(&raw) {
                                Some(p) => Event::Packet(p),
                                None => Event::Bad("the payload does not decode"),
                            }
                        }
                    };
                    out.push(event);
                }
            }
        }
        out
    }

    fn begin(&mut self) {
        self.state = State::Body;
        self.raw.clear();
        self.overflow = false;
    }

    fn end_bad(&mut self, why: &'static str) -> Event {
        self.state = State::Idle;
        self.raw.clear();
        self.overflow = false;
        Event::Bad(why)
    }
}

/// A payload framed for sending: `$`, the payload with `$ # } *` escaped, `#`, the checksum.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(payload.len() + 8);
    for &b in payload {
        if matches!(b, b'$' | b'#' | b'}' | b'*') {
            body.push(b'}');
            body.push(b ^ 0x20);
        } else {
            body.push(b);
        }
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    out.push(b'$');
    out.extend_from_slice(&body);
    out.extend_from_slice(format!("#{:02x}", checksum(&body)).as_bytes());
    out
}

/// Bytes as lowercase hex.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Hex text as bytes; `None` for an odd length or a non-hex digit.
pub fn from_hex(text: &[u8]) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    text.chunks(2).map(|p| Some(hex_digit(p[0])? << 4 | hex_digit(p[1])?)).collect()
}

/// A hex number (no prefix), at most 64 bits.
pub fn parse_hex(text: &[u8]) -> Option<u64> {
    if text.is_empty() || text.len() > 16 {
        return None;
    }
    text.iter().try_fold(0u64, |v, b| Some(v << 4 | u64::from(hex_digit(*b)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(p: &str) -> Event {
        Event::Packet(p.as_bytes().to_vec())
    }

    #[test]
    fn a_packet_is_taken_whatever_its_fragments() {
        let wire = b"+$qSupported:multiprocess+#c6$g#67";
        let whole = Decoder::default().feed(wire);
        assert_eq!(whole, vec![Event::Ack, packet("qSupported:multiprocess+"), packet("g")]);
        for cut in 1..wire.len() {
            let mut d = Decoder::default();
            let mut got = d.feed(&wire[..cut]);
            got.extend(d.feed(&wire[cut..]));
            assert_eq!(got, whole, "cut at {cut}");
        }
        let mut d = Decoder::default();
        let one_by_one: Vec<Event> = wire.iter().flat_map(|b| d.feed(&[*b])).collect();
        assert_eq!(one_by_one, whole);
    }

    #[test]
    fn a_bad_checksum_or_digit_is_refused_and_the_next_packet_taken() {
        let mut d = Decoder::default();
        assert_eq!(d.feed(b"$g#00"), vec![Event::Bad("the checksum does not hold")]);
        assert_eq!(d.feed(b"$g#zz$g#67"), vec![Event::Bad("checksum digits are not hex"), packet("g")]);
        assert_eq!(d.feed(b"$g#6"), vec![]);
        assert_eq!(d.feed(b"Q"), vec![Event::Bad("checksum digits are not hex")]);
        // the checksum digits may be upper case
        assert_eq!(d.feed(b"$m0,4#FD"), vec![packet("m0,4")]);
        // a `$` in a payload starts the packet again; noise between packets is ignored
        assert_eq!(d.feed(b"$qSupp$g#67 junk\r\n-+"), vec![packet("g"), Event::Nak, Event::Ack]);
    }

    #[test]
    fn an_oversized_packet_is_refused_without_growing() {
        let mut d = Decoder::default();
        let mut wire = vec![b'$'];
        wire.extend(std::iter::repeat(b'a').take(MAX_PAYLOAD + 10));
        assert_eq!(d.feed(&wire), vec![]);
        assert!(d.raw.len() <= MAX_PAYLOAD);
        assert_eq!(d.feed(b"#00$g#67"), vec![Event::Bad("the packet is longer than the packet size"), packet("g")]);
    }

    #[test]
    fn the_interrupt_is_seen_between_packets_only() {
        let mut d = Decoder::default();
        assert_eq!(d.feed(&[0x03]), vec![Event::Interrupt]);
        // a 0x03 inside a payload is a payload byte
        let body = [b'X', 0x03];
        let mut wire = vec![b'$'];
        wire.extend_from_slice(&body);
        wire.extend_from_slice(format!("#{:02x}", checksum(&body)).as_bytes());
        assert_eq!(d.feed(&wire), vec![Event::Packet(body.to_vec())]);
    }

    #[test]
    fn escapes_and_runs_are_undone_and_framing_escapes() {
        // `}` escapes: `}]` is `}`, `}\x03` is `#`, `}\x04` is `$`, `}\x0a` is `*`
        assert_eq!(decode_payload(b"X}]}\x03}\x04}\x0a").unwrap(), b"X}#$*");
        // runs: `0* ` is "0" and three more; `a*"` is a and five more
        assert_eq!(decode_payload(b"0* ").unwrap(), b"0000");
        assert_eq!(decode_payload(b"xa*\"").unwrap(), b"xaaaaaa");
        assert_eq!(decode_payload(b"*!"), None, "nothing to repeat");
        assert_eq!(decode_payload(b"a*\x10"), None, "a count below zero");
        assert_eq!(decode_payload(b"ab}"), None, "an escape at the end");
        // a framed payload decodes back to itself, its checksum over the escaped bytes
        let payload = b"l<x>$#}*</x>";
        let wire = frame(payload);
        assert_eq!(&wire[..6], b"$l<x>}");
        assert_eq!(Decoder::default().feed(&wire), vec![Event::Packet(payload.to_vec())]);
        let rle = b"$0* #";
        let mut wire = rle.to_vec();
        wire.extend_from_slice(format!("{:02x}", checksum(b"0* ")).as_bytes());
        assert_eq!(Decoder::default().feed(&wire), vec![packet("0000")]);
    }

    #[test]
    fn hex_helpers() {
        assert_eq!(to_hex(&[0, 0xab, 0x10]), "00ab10");
        assert_eq!(from_hex(b"00AB10").unwrap(), [0, 0xab, 0x10]);
        assert_eq!(from_hex(b"0"), None);
        assert_eq!(from_hex(b"0g"), None);
        assert_eq!(parse_hex(b"fffffffff1230ab0"), Some(0xffff_ffff_f123_0ab0));
        assert_eq!(parse_hex(b"1fffffffff1230ab0"), None);
        assert_eq!(parse_hex(b""), None);
        assert_eq!(parse_hex(b"x1"), None);
    }
}
