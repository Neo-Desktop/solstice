//! The Switch-to-Switch Protocol's messages (RFC 1795 section 3): a 72-byte control header or a
//! 16-byte information header, then the message's data; and the capabilities exchange that
//! opens every connection between two switches (section 7).

/// Message types (RFC 1795 3.5).
pub const CANUREACH: u8 = 0x03;
pub const ICANREACH: u8 = 0x04;
pub const REACH_ACK: u8 = 0x05;
pub const XIDFRAME: u8 = 0x07;
pub const CONTACT: u8 = 0x08;
pub const CONTACTED: u8 = 0x09;
pub const INFOFRAME: u8 = 0x0A;
pub const HALT_DL: u8 = 0x0E;
pub const DL_HALTED: u8 = 0x0F;
pub const RESTART_DL: u8 = 0x10;
pub const DL_RESTARTED: u8 = 0x11;
pub const HALT_DL_NOACK: u8 = 0x19;
pub const KEEPALIVE: u8 = 0x1D;
pub const CAP_EXCHANGE: u8 = 0x20;
pub const IFCM: u8 = 0x21;
pub const TEST_CIRCUIT_REQ: u8 = 0x7A;
pub const TEST_CIRCUIT_RSP: u8 = 0x7B;

const VERSION: u8 = 0x31;
const CONTROL_LENGTH: usize = 72;
const INFO_LENGTH: usize = 16;
const PROTOCOL_ID: u8 = 0x42;
/// The SSP flags' explorer bit: CANUREACH_ex and ICANREACH_ex, not _cs.
const EXPLORER: u8 = 0x80;

/// The flow control byte (RFC 1795 8.2): FCI, FCA and the operator.
pub const FCI: u8 = 0x80;
pub const FCA: u8 = 0x40;
pub const REPEAT_WINDOW: u8 = 0;
pub const INCREMENT_WINDOW: u8 = 1;
pub const DECREMENT_WINDOW: u8 = 2;
pub const RESET_WINDOW: u8 = 3;
pub const HALVE_WINDOW: u8 = 4;

/// Frame direction: from the switch that started the circuit, or to it.
pub const FROM_ORIGIN: u8 = 1;
pub const FROM_TARGET: u8 = 2;

/// The largest frame field for 1500 bytes (base bits 001, IEEE 802.1D annex C).
pub const LF_1500: u8 = 0x08;

/// One end of a circuit as a switch names it: its DLC port, its data link correlator and its
/// transport (each of local meaning only, echoed by the other switch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct End {
    pub port: u32,
    pub correlator: u32,
    pub transport: u32,
}

/// What only the control header carries: the data link (both stations' addresses, as the switch
/// that started the circuit sees them), and both ends of the circuit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control {
    pub largest_frame: u8,
    pub explorer: bool,
    pub priority: u8,
    /// Non-canonical (token-ring) addresses, as the header carries them.
    pub target_mac: [u8; 6],
    pub origin_mac: [u8; 6],
    pub origin_sap: u8,
    pub target_sap: u8,
    pub direction: u8,
    pub origin: End,
    pub target: End,
}

/// One message between two switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: u8,
    pub flow: u8,
    /// The receiving switch's circuit: its data link correlator and DLC port.  In a control
    /// message the end the direction points to (written from [`Control`] and not set apart).
    pub remote: (u32, u32),
    pub control: Option<Control>,
    pub data: Vec<u8>,
}

impl Message {
    /// A message in the information header (INFOFRAME, IFCM, KEEPALIVE).
    pub fn info(kind: u8, remote: End, data: Vec<u8>) -> Message {
        Message {
            kind,
            flow: 0,
            remote: (remote.correlator, remote.port),
            control: None,
            data,
        }
    }

    /// A message in the control header.
    pub fn control(kind: u8, control: Control, data: Vec<u8>) -> Message {
        Message {
            kind,
            flow: 0,
            remote: (0, 0),
            control: Some(control),
            data,
        }
    }

    /// The message's bytes on the connection.
    pub fn bytes(&self) -> Vec<u8> {
        // a message's data is at most 65535 bytes (its length field's 16 bits); what the
        // switch sends is an LLC unit or a control message, far below that
        debug_assert!(self.data.len() <= usize::from(u16::MAX));
        let length = (self.data.len().min(usize::from(u16::MAX)) as u16).to_be_bytes();
        let mut h = vec![
            0u8;
            if self.control.is_some() {
                CONTROL_LENGTH
            } else {
                INFO_LENGTH
            }
        ];
        h[0] = VERSION;
        h[1] = h.len() as u8;
        h[2..4].copy_from_slice(&length);
        let (correlator, port) = match &self.control {
            Some(c) if c.direction == FROM_ORIGIN => (c.target.correlator, c.target.port),
            Some(c) if c.direction == FROM_TARGET => (c.origin.correlator, c.origin.port),
            Some(_) => (0, 0),
            None => self.remote,
        };
        h[4..8].copy_from_slice(&correlator.to_be_bytes());
        h[8..12].copy_from_slice(&port.to_be_bytes());
        h[14] = self.kind;
        h[15] = self.flow;
        if let Some(c) = &self.control {
            h[16] = PROTOCOL_ID;
            h[17] = 1;
            h[20] = c.largest_frame;
            h[21] = if c.explorer { EXPLORER } else { 0 };
            h[22] = c.priority;
            h[23] = self.kind;
            h[24..30].copy_from_slice(&c.target_mac);
            h[30..36].copy_from_slice(&c.origin_mac);
            h[36] = c.origin_sap;
            h[37] = c.target_sap;
            h[38] = c.direction;
            for (at, n) in [
                (44, c.origin.port),
                (48, c.origin.correlator),
                (52, c.origin.transport),
                (56, c.target.port),
                (60, c.target.correlator),
                (64, c.target.transport),
            ] {
                h[at..at + 4].copy_from_slice(&n.to_be_bytes());
            }
        }
        h.extend_from_slice(&self.data);
        h
    }

    /// A message from its bytes (a whole one: [`Reader`] finds where each ends).
    pub fn parse(b: &[u8]) -> Option<Message> {
        let header = usize::from(*b.get(1)?);
        let length = usize::from(u16::from_be_bytes([*b.get(2)?, *b.get(3)?]));
        if b.len() < header + length || header < INFO_LENGTH {
            return None;
        }
        // the information header carries INFOFRAME, IFCM and KEEPALIVE; every other message
        // the control header, whole (a CANUREACH with a short header has no circuit to name)
        let info = matches!(b[14], INFOFRAME | IFCM | KEEPALIVE);
        if header < CONTROL_LENGTH && !info {
            return None;
        }
        let word = |at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let control = (header >= CONTROL_LENGTH).then(|| Control {
            largest_frame: b[20],
            explorer: b[21] & EXPLORER != 0,
            priority: b[22],
            target_mac: b[24..30].try_into().unwrap(),
            origin_mac: b[30..36].try_into().unwrap(),
            origin_sap: b[36],
            target_sap: b[37],
            direction: b[38],
            origin: End {
                port: word(44),
                correlator: word(48),
                transport: word(52),
            },
            target: End {
                port: word(56),
                correlator: word(60),
                transport: word(64),
            },
        });
        Some(Message {
            kind: b[14],
            flow: b[15],
            remote: (word(4), word(8)),
            control,
            data: b[header..header + length].to_vec(),
        })
    }

    /// For the log.
    pub fn describe(&self) -> String {
        let name = match self.kind {
            CANUREACH | ICANREACH => {
                let ex = self.control.as_ref().is_some_and(|c| c.explorer);
                let base = if self.kind == CANUREACH {
                    "CANUREACH"
                } else {
                    "ICANREACH"
                };
                return format!("{base}_{}", if ex { "ex" } else { "cs" });
            }
            REACH_ACK => "REACH_ACK",
            XIDFRAME => "XIDFRAME",
            CONTACT => "CONTACT",
            CONTACTED => "CONTACTED",
            INFOFRAME => "INFOFRAME",
            HALT_DL => "HALT_DL",
            DL_HALTED => "DL_HALTED",
            RESTART_DL => "RESTART_DL",
            DL_RESTARTED => "DL_RESTARTED",
            HALT_DL_NOACK => "HALT_DL_NOACK",
            KEEPALIVE => "KEEPALIVE",
            CAP_EXCHANGE => "CAP_EXCHANGE",
            IFCM => "IFCM",
            TEST_CIRCUIT_REQ => "TEST_CIRCUIT_REQ",
            TEST_CIRCUIT_RSP => "TEST_CIRCUIT_RSP",
            k => return format!("type {k:02x}"),
        };
        name.into()
    }
}

/// Messages out of a connection's bytes, however the connection cuts them.
#[derive(Default)]
pub struct Reader {
    held: Vec<u8>,
}

impl Reader {
    pub fn feed(&mut self, bytes: &[u8]) {
        self.held.extend_from_slice(bytes);
    }

    /// The next whole message; `Err` when the bytes are not SSP (a connection to drop).
    pub fn message(&mut self) -> Result<Option<Message>, String> {
        let [version, header, high, low, ..] = self.held[..] else {
            return Ok(None);
        };
        if version != VERSION || usize::from(header) < INFO_LENGTH {
            return Err(format!(
                "not a DLSw message: version {version:02x}, header {header}"
            ));
        }
        let total = usize::from(header) + usize::from(u16::from_be_bytes([high, low]));
        if self.held.len() < total {
            return Ok(None);
        }
        let m = Message::parse(&self.held[..total]);
        self.held.drain(..total);
        m.map(Some)
            .ok_or_else(|| "a message too short for its header".into())
    }
}

/// An address in the other bit order: canonical (Ethernet) to non-canonical (token-ring), or
/// back.
pub fn bit_swapped(mac: [u8; 6]) -> [u8; 6] {
    mac.map(u8::reverse_bits)
}

/// What one switch tells another of itself in the capabilities exchange.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub vendor: [u8; 3],
    pub version: (u8, u8),
    pub window: u16,
    /// The SAPs it carries for SNA, one bit each of the even ones (RFC 1795 7.6.6).
    pub saps: [u8; 16],
    pub text: Option<String>,
    /// The TCP connections control vector: 1, one connection will do; 2 (or absent), two.
    pub connections: Option<u8>,
}

const CAP_REQUEST: u16 = 0x1520;
const CAP_POSITIVE: u16 = 0x1521;
const CAP_NEGATIVE: u16 = 0x1522;

impl Capabilities {
    /// Meridian's own: SNA on every SAP 04-EC (RFC 1795's example without NetBIOS), one
    /// connection.
    pub fn meridian(window: u16) -> Capabilities {
        let mut saps = [0xAA; 16];
        (saps[0], saps[15]) = (0x2A, 0x00);
        Capabilities {
            vendor: [0, 0, 0],
            version: (1, 0),
            window,
            saps,
            text: Some("Solstice Meridian".into()),
            connections: Some(1),
        }
    }

    /// The exchange's request: its GDS variable.
    pub fn request(&self) -> Vec<u8> {
        let mut v = vec![0, 0, 0x15, 0x20];
        v.extend([5, 0x81]);
        v.extend(self.vendor);
        v.extend([4, 0x82, self.version.0, self.version.1]);
        v.extend([4, 0x83]);
        v.extend(self.window.to_be_bytes());
        v.extend([18, 0x86]);
        v.extend(self.saps);
        if let Some(t) = &self.text {
            let t = &t.as_bytes()[..t.len().min(253)];
            v.extend([t.len() as u8 + 2, 0x84]);
            v.extend(t);
        }
        if let Some(n) = self.connections {
            v.extend([3, 0x87, n]);
        }
        let n = (v.len() as u16).to_be_bytes();
        v[..2].copy_from_slice(&n);
        v
    }

    /// The capabilities a request gives; `Err` with the negative response's offset and reason
    /// (RFC 1795 7.7).
    pub fn from_request(v: &[u8]) -> Result<Capabilities, (u16, u16)> {
        let Some(&[h, l, i, d]) = v.get(..4).map(|s| <&[u8; 4]>::try_from(s).unwrap()) else {
            return Err((0, 1));
        };
        if usize::from(u16::from_be_bytes([h, l])) != v.len() {
            return Err((0, 1));
        }
        if u16::from_be_bytes([i, d]) != CAP_REQUEST {
            return Err((0, 2));
        }
        let (mut vendor, mut version, mut window, mut saps) = (None, None, None, None);
        let (mut text, mut connections) = (None, None);
        let mut at = 4;
        while at < v.len() {
            let len = usize::from(v[at]);
            if len < 2 || at + len > v.len() {
                return Err((at as u16, 6));
            }
            let body = &v[at + 2..at + len];
            let bad_length = Err((at as u16, 8));
            match v[at + 1] {
                0x81 if body.len() == 3 => vendor = Some([body[0], body[1], body[2]]),
                0x82 if body.len() == 2 => version = Some((body[0], body[1])),
                0x83 if body.len() == 2 => {
                    let w = u16::from_be_bytes([body[0], body[1]]);
                    if w == 0 {
                        return Err((at as u16, 9));
                    }
                    window = Some(w);
                }
                0x86 if body.len() == 16 => saps = Some(<[u8; 16]>::try_from(body).unwrap()),
                0x84 => text = Some(String::from_utf8_lossy(body).into_owned()),
                0x87 if body.len() == 1 => connections = Some(body[0]),
                0x81 | 0x82 | 0x83 | 0x86 | 0x87 => return bad_length,
                // the others (exclusivity, address and name lists, vendor vectors) are not
                // needed to carry a circuit; a receiver need not filter by them (7.5)
                _ => {}
            }
            at += len;
        }
        Ok(Capabilities {
            vendor: vendor.ok_or((0, 3))?,
            version: version.ok_or((0, 4))?,
            window: window.ok_or((0, 5))?,
            saps: saps.ok_or((0, 0x0C))?,
            text,
            connections,
        })
    }

    /// Whether the SNA SAP `sap` (an even one) is carried.
    pub fn carries(&self, sap: u8) -> bool {
        self.saps[usize::from(sap >> 4)] & (0x80 >> ((sap & 0x0F) / 2)) != 0
    }
}

/// The positive response's GDS variable, or the negative one's with its offset and reason.
pub fn response(result: Result<(), (u16, u16)>) -> Vec<u8> {
    match result {
        Ok(()) => [&4u16.to_be_bytes()[..], &CAP_POSITIVE.to_be_bytes()].concat(),
        Err((offset, reason)) => [
            &8u16.to_be_bytes()[..],
            &CAP_NEGATIVE.to_be_bytes(),
            &offset.to_be_bytes(),
            &reason.to_be_bytes(),
        ]
        .concat(),
    }
}

/// What a capabilities message's data is.
#[derive(Debug, PartialEq, Eq)]
pub enum Exchange {
    Request,
    Positive,
    Negative(u16, u16),
    Unknown,
}

pub fn exchange(data: &[u8]) -> Exchange {
    match data.get(2..4).map(|b| u16::from_be_bytes([b[0], b[1]])) {
        Some(CAP_REQUEST) => Exchange::Request,
        Some(CAP_POSITIVE) => Exchange::Positive,
        Some(CAP_NEGATIVE) => match data.get(4..8) {
            Some(b) => Exchange::Negative(
                u16::from_be_bytes([b[0], b[1]]),
                u16::from_be_bytes([b[2], b[3]]),
            ),
            None => Exchange::Negative(0, 0),
        },
        _ => Exchange::Unknown,
    }
}

/// A capabilities exchange message: the request (from the switch that sends it) or a response.
pub fn capabilities_message(data: Vec<u8>, request: bool) -> Message {
    Message::control(
        CAP_EXCHANGE,
        Control {
            direction: if request { FROM_ORIGIN } else { FROM_TARGET },
            ..Control::default()
        },
        data,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_header_sits_where_rfc_1795_puts_it() {
        let c = Control {
            largest_frame: LF_1500,
            explorer: false,
            priority: 0,
            target_mac: [0x40, 0, 0, 0, 0, 0x20],
            origin_mac: [0x40, 0, 0, 0, 0, 0x10],
            origin_sap: 4,
            target_sap: 4,
            direction: FROM_TARGET,
            origin: End {
                port: 1,
                correlator: 7,
                transport: 9,
            },
            target: End {
                port: 2,
                correlator: 8,
                transport: 10,
            },
        };
        let m = Message {
            flow: FCI | REPEAT_WINDOW,
            ..Message::control(ICANREACH, c, Vec::new())
        };
        let b = m.bytes();
        assert_eq!(b.len(), 72);
        assert_eq!(&b[..4], &[0x31, 0x48, 0, 0]);
        // from the target: the remote circuit is the origin's
        assert_eq!(&b[4..12], &[0, 0, 0, 7, 0, 0, 0, 1]);
        assert_eq!(
            (b[14], b[15], b[16], b[17], b[20], b[23]),
            (ICANREACH, 0x80, 0x42, 1, 0x08, ICANREACH)
        );
        assert_eq!(&b[24..30], &[0x40, 0, 0, 0, 0, 0x20]);
        assert_eq!((b[36], b[37], b[38]), (4, 4, 2));
        assert_eq!(&b[44..48], &[0, 0, 0, 1]);
        assert_eq!(&b[64..68], &[0, 0, 0, 10]);
        let back = Message::parse(&b).unwrap();
        assert_eq!(
            (back.kind, back.flow, back.control.clone(), back.remote),
            (m.kind, m.flow, m.control.clone(), (7, 1))
        );
    }

    #[test]
    fn information_has_the_short_header_and_messages_come_out_of_a_cut_stream() {
        let i = Message::info(
            INFOFRAME,
            End {
                port: 3,
                correlator: 0x0102_0304,
                transport: 0,
            },
            vec![0x2C, 0, 1],
        );
        let b = i.bytes();
        assert_eq!(
            &b[..16],
            &[0x31, 0x10, 0, 3, 1, 2, 3, 4, 0, 0, 0, 3, 0, 0, INFOFRAME, 0]
        );
        let k = Message::info(KEEPALIVE, End::default(), Vec::new());
        let stream: Vec<u8> = [b.clone(), k.bytes(), b].concat();
        for cut in 1..9 {
            let mut r = Reader::default();
            let mut got = Vec::new();
            for piece in stream.chunks(cut) {
                r.feed(piece);
                while let Some(m) = r.message().unwrap() {
                    got.push(m);
                }
            }
            assert_eq!(got, [i.clone(), k.clone(), i.clone()], "in pieces of {cut}");
        }
        let mut r = Reader::default();
        r.feed(b"GET / HTTP/1.0\r\n");
        assert!(r.message().is_err());
    }

    #[test]
    fn capabilities_go_and_come_back() {
        let ours = Capabilities::meridian(20);
        let v = ours.request();
        assert_eq!(&v[2..6], &[0x15, 0x20, 5, 0x81]);
        assert_eq!(u16::from_be_bytes([v[0], v[1]]) as usize, v.len());
        assert_eq!(Capabilities::from_request(&v), Ok(ours.clone()));
        assert!(ours.carries(0x04) && ours.carries(0x08) && ours.carries(0xEC));
        assert!(!ours.carries(0x00) && !ours.carries(0xF0));
        // the required vectors missing: named by reason
        assert_eq!(Capabilities::from_request(&[0, 4, 0x15, 0x20]), Err((0, 3)));
        assert_eq!(Capabilities::from_request(&[0, 4, 0x15, 0x21]), Err((0, 2)));
        assert_eq!(exchange(&response(Ok(()))), Exchange::Positive);
        assert_eq!(exchange(&response(Err((4, 9)))), Exchange::Negative(4, 9));
        assert_eq!(exchange(&v), Exchange::Request);
    }

    #[test]
    fn addresses_turn_to_token_ring_order_and_back() {
        let ethernet = [0x02, 0, 0, 0, 0x0b, 0x10];
        assert_eq!(bit_swapped(ethernet), [0x40, 0, 0, 0, 0xd0, 0x08]);
        assert_eq!(bit_swapped(bit_swapped(ethernet)), ethernet);
    }

    #[test]
    fn a_control_message_with_a_short_header_is_not_taken() {
        let mut b = Message::info(KEEPALIVE, End::default(), Vec::new()).bytes();
        assert!(Message::parse(&b).is_some());
        b[14] = CANUREACH;
        assert!(Message::parse(&b).is_none(), "a CANUREACH needs the control header");
    }

}
