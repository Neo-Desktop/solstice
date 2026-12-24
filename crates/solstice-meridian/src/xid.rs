//! The parts of a format 3 identification (XID3) Meridian reads and writes: the link station's
//! role, the node identification, and the XID Negotiation Error control vector (X'22') a node
//! appends to say why it will not complete an exchange.
//!
//! Byte numbers are of the XID's information field: byte 0 is the format and node type, byte 1
//! the field's length, bytes 2-5 the node identification, byte 17 the data link control type,
//! byte 18 the length of the part that depends on it (from byte 18 on), byte 19 the link
//! station's role and its asynchronous balanced mode; control vectors follow that part.

/// The byte that holds the link station's role (bits 2-3) and balanced mode (bit 1).
pub const ROLE_BYTE: usize = 19;
/// The role's first bit, counted from the byte's high-order bit.
pub const ROLE_BIT: u8 = 2;

/// Link station roles as byte 19 bits 2-3 hold them.
pub const SECONDARY: u8 = 0;
pub const PRIMARY: u8 = 1;
pub const NEGOTIABLE: u8 = 3;

/// The control vector key of an XID negotiation error.
pub const NEGOTIATION_ERROR: u8 = 0x22;

/// The sense data of an error a node found in the other's XID.
pub const ROLES_NOT_COMPATIBLE: u32 = 0x1016_000F;

/// Whether `info` is a format 3 identification long enough to carry a role.
fn format3(info: &[u8]) -> bool {
    info.len() > ROLE_BYTE && info[0] >> 4 == 3 && info[18] >= 2
}

/// The link station's role: [`SECONDARY`], [`PRIMARY`] or [`NEGOTIABLE`]; `None` for another
/// format, or one too short.
pub fn role(info: &[u8]) -> Option<u8> {
    format3(info).then(|| info[ROLE_BYTE] >> 4 & 3)
}

/// `info` with its role set to `role` (another format unchanged).
pub fn with_role(info: &[u8], role: u8) -> Vec<u8> {
    let mut out = info.to_vec();
    if format3(&out) {
        out[ROLE_BYTE] = out[ROLE_BYTE] & !0x30 | (role & 3) << 4;
    }
    out
}

/// Byte 9's bits 1-3: the node is an APPN network node that provides CP services and takes
/// CP-CP sessions. An end node takes only such a node as its network node server.
pub const NETWORK_NODE: u8 = 0x70;

/// `info` presenting its node as an APPN network node with CP services and CP-CP sessions
/// (another format unchanged).
pub fn as_network_node(info: &[u8]) -> Vec<u8> {
    let mut out = info.to_vec();
    if format3(&out) {
        out[9] |= NETWORK_NODE;
    }
    out
}

/// The node identification (block and number), bytes 2-5.
pub fn node(info: &[u8]) -> Option<u32> {
    (info.len() >= 6 && info[0] >> 4 == 3)
        .then(|| u32::from_be_bytes([info[2], info[3], info[4], info[5]]))
}

/// The control vectors after the part that depends on the data link control: (key, value).
pub fn vectors(info: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    if info.len() <= 18 || info[0] >> 4 != 3 {
        return out;
    }
    let end = usize::from(info[1]).clamp(0, info.len());
    let mut at = 18 + usize::from(info[18]);
    while at + 2 <= end {
        let (key, len) = (info[at], usize::from(info[at + 1]));
        let Some(value) = info.get(at + 2..at + 2 + len) else {
            break;
        };
        out.push((key, value));
        at += 2 + len;
    }
    out
}

/// An XID negotiation error: where in the receiver's XID it was found, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiationError {
    pub byte: u16,
    pub bit: u8,
    pub sense: Option<u32>,
}

impl NegotiationError {
    /// What it says, the sense data named where it is one of those an exchange of roles meets.
    pub fn described(&self) -> String {
        let sense = match self.sense {
            Some(s) => format!(
                ", sense {s:08X}{}",
                sense_named(s).map_or(String::new(), |n| format!(" ({n})"))
            ),
            None => String::new(),
        };
        format!("byte {} bit {}{sense}", self.byte, self.bit)
    }
}

/// The negotiation error `info` carries, if it carries one.
pub fn negotiation_error(info: &[u8]) -> Option<NegotiationError> {
    let (_, v) = vectors(info)
        .into_iter()
        .find(|(k, _)| *k == NEGOTIATION_ERROR)?;
    let [b0, b1, bit, rest @ ..] = v else {
        return None;
    };
    Some(NegotiationError {
        byte: u16::from_be_bytes([*b0, *b1]),
        bit: *bit,
        sense: rest
            .get(..4)
            .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])),
    })
}

/// `info` with a negotiation error appended, its length field counting it.
pub fn with_error(info: &[u8], e: NegotiationError) -> Vec<u8> {
    let mut out = info.to_vec();
    if out.len() < 2 {
        return out;
    }
    out.extend([NEGOTIATION_ERROR, 7]);
    out.extend(e.byte.to_be_bytes());
    out.push(e.bit);
    out.extend(e.sense.unwrap_or(0).to_be_bytes());
    out[1] = u8::try_from(out.len()).unwrap_or(u8::MAX);
    out
}

/// The names of the sense data an exchange of identifications may end with.
pub fn sense_named(sense: u32) -> Option<&'static str> {
    Some(match sense {
        0x0809_0049 => "the other node received a negotiation error",
        0x1016_000F => "link station roles are not compatible",
        0x1016_0010 => "balanced mode support is not compatible",
        0x1016_0014 => "a station declared negotiable after a fixed role",
        0x1016_0017 => "node identifications still equal after two exchanges",
        0x1016_001C => "a reserved link station role",
        0x083E_0001 => "too many identifications exchanged",
        _ => return None,
    })
}

/// Two fixed roles that cannot share a link: both primary, or both secondary.
pub fn clash(a: u8, b: u8) -> bool {
    a != NEGOTIABLE && a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// A B10's identification on its SDLC line: negotiable, its CP name and product set
    /// following the SDLC part.
    const B10: &str = "32510560000000008094c0000000008001010b30000209000000001c000e0ef4c1d7d7d54be2f0f0f0f0f0f0f00e09f7c1c1c1c1c1c1c1c51017f1161101130011f9f4f0f4c2f1f0f1f0f0f0f2c6c5c5c3";

    #[test]
    fn a_network_node_is_marked_in_byte_9_only() {
        // the concentrator's own identification as it arrives: byte 9 X'84'
        let svc = h("3249fff123460000b08400000000000001010b400005d8000000000100");
        let nn = as_network_node(&svc);
        assert_eq!(nn[9], 0xf4);
        assert_eq!((&nn[..9], &nn[10..]), (&svc[..9], &svc[10..]));
        assert_eq!(as_network_node(&nn), nn);
        assert_eq!(as_network_node(&[0x32, 0x05]), vec![0x32, 0x05]);
    }

    #[test]
    fn the_role_and_node_are_read_and_the_role_set() {
        let b10 = h(B10);
        assert_eq!(
            (role(&b10), node(&b10)),
            (Some(NEGOTIABLE), Some(0x0560_0000))
        );
        let primary = with_role(&b10, PRIMARY);
        assert_eq!((role(&primary), primary[ROLE_BYTE]), (Some(PRIMARY), 0x10));
        assert_eq!(primary.len(), b10.len());
    }

    #[test]
    fn the_control_vectors_follow_the_sdlc_part() {
        let keys: Vec<u8> = vectors(&h(B10)).iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, [0x0E, 0x0E, 0x10]);
        assert_eq!(negotiation_error(&h(B10)), None);
    }

    #[test]
    fn a_negotiation_error_goes_on_the_end_and_is_read_back() {
        let e = NegotiationError {
            byte: ROLE_BYTE as u16,
            bit: ROLE_BIT,
            sense: Some(ROLES_NOT_COMPATIBLE),
        };
        let sent = with_error(&h(B10), e);
        assert_eq!(usize::from(sent[1]), sent.len());
        assert_eq!(negotiation_error(&sent), Some(e));
        assert_eq!(
            e.described(),
            "byte 19 bit 2, sense 1016000F (link station roles are not compatible)"
        );
    }

    #[test]
    fn a_short_negotiation_error_has_no_sense() {
        let mut x = h(B10);
        x.extend([0x22, 3, 0, 19, 2]);
        x[1] = x.len() as u8;
        let e = negotiation_error(&x).unwrap();
        assert_eq!((e.byte, e.bit, e.sense), (19, 2, None));
    }

    #[test]
    fn only_equal_fixed_roles_clash() {
        assert!(clash(PRIMARY, PRIMARY) && clash(SECONDARY, SECONDARY));
        assert!(!clash(PRIMARY, SECONDARY) && !clash(NEGOTIABLE, NEGOTIABLE));
    }
}
