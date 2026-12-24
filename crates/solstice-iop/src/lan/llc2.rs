//! LLC type 2 on the LAN port: the connection-oriented link stations the system's SNA
//! runs over (a `*LAN` APPC controller, APPN, HPR's LLC2 leg).
//!
//! Reference: IEEE Std 802.2, the LLC PDU and type 2 operation (docs/references.md).
//!
//! What the port does and what the system does:
//!
//! - The SYSTEM owns SNA: it builds the XID3 it exchanges, the path information units
//!   (FID2 TH, RH, RU) it sends, and it reads the ones it receives.  It hands the port
//!   whole I-fields (`0x0d10`) and XID information fields (`0x0c20`), and names a link
//!   station by the handle the port gave it (`0xd3e2nnnn`) or by its own correlator.
//! - The PORT owns LLC type 2: the station's state (disconnected, connecting,
//!   connected, disconnecting), SABME/UA/DISC/DM/FRMR, the send and receive sequence
//!   numbers N(S)/N(R), the transmit window, acknowledgement (RR, piggy-backed N(R), the
//!   ack timer and ack frequency), flow control (RNR, local busy), recovery (REJ,
//!   checkpointing with P/F, the reply timer and its retry count), the inactivity timer,
//!   and the XID/TEST commands' timer and retries.  None of that crosses to the system:
//!   it sees a connect complete, data, acknowledgement of what it sent (a `0x0d10`
//!   completes when the remote station's N(R) covers its frames) and disconnects.
//!
//! So the port is an LLC2 state machine, not an SNA stack and not a plain
//! encapsulator.  (It is SNA-aware in one optional place: a station opened with FID2
//! segmenting on segments outbound PIUs to the I-field size and reassembles inbound
//! BBIU/EBIU segments by their TH -- `0x0d12`/`0x4d12`.  Not implemented here.)
//!
//! This module is that state machine and the LLC PDU layouts, pure: frames and time in,
//! frames and events out.  The port (`lan.rs`) owns the wire and the system's commands.
//!
//! The station's parameters come from the `0x0c0a` open-station parameter block
//! ([`LsParams::decode`]); what the port refuses is answered with a `0x3300xxxx` status.
//! Timer values are tenths of a second, a value of `v` expiring `v`..`v + 1` ticks of a
//! 100 ms timer after it is set.

use std::collections::VecDeque;

use solstice_bus::declared::Declared;

use super::counters::{StationCounter, StationStats, Thresholds};

/// LLC control-field values (IEEE 802.2), P/F bit clear.
pub mod control {
    pub const UI: u8 = 0x03;
    pub const SABME: u8 = 0x6f;
    pub const UA: u8 = 0x63;
    pub const DISC: u8 = 0x43;
    pub const DM: u8 = 0x0f;
    pub const FRMR: u8 = 0x87;
    pub const XID: u8 = 0xaf;
    pub const TEST: u8 = 0xe3;
    /// The P/F bit of an unnumbered control field.
    pub const PF_U: u8 = 0x10;
    /// The first byte of a supervisory control field.
    pub const RR: u8 = 0x01;
    pub const RNR: u8 = 0x05;
    pub const REJ: u8 = 0x09;
}

/// The SSAP's command/response bit: set on a response.
pub const SSAP_RESPONSE: u8 = 0x01;

/// The modulus of LLC type 2's sequence numbers (extended, two-byte control fields).
pub const MODULUS: u8 = 128;

/// The link stations' timer tick, in time-base ticks: 100 ms at the machine's declared
/// `clock.rate` of 51,200,000 a second.
pub const TIMER_TICK: Declared<u64> = Declared::new(
    5_120_000,
    "declared — the link-station timers run on a 100 ms tick: the system's LAN timer values are tenths of a second; at clock.rate 51.2 MHz",
);

/// The largest I-field the port carries on an Ethernet SAP: the `max frame` the line
/// description shows for every SSAP (1496).
pub const PORT_MAX_I: Declared<u32> = Declared::new(
    0x5d8,
    "declared — the port's largest I-field on Ethernet: 1496, every SSAP's maximum frame on an Ethernet line; the system's stations ask for 0x5d8",
);

/// The timer a station parameter of `0xff` asks for ("the port's default": T1 and the
/// connect timer).  The system's controllers send every value explicitly (every LAN parameter
/// `*CALC` gives Ti 100, T1 30, T2 1, N2 10, N3 1, TW 2, Nw 1, connect 70 x 10).  The port
/// answers a `0xff` with values chosen after IEEE 802.2's common ones.
pub const DEFAULT_TIMER: Declared<u8> = Declared::new(
    10,
    "declared — the timer a 0x0c0a/0x0c0c parameter of 0xff (T1, the connect timer) gets: 10 tenths (1 s), a common IEEE 802.2 acknowledgement timer; the system sends every value explicitly",
);
/// The retry count a station parameter of `0xff` asks for (N2 and the connect retries);
/// see [`DEFAULT_TIMER`].
pub const DEFAULT_RETRIES: Declared<u8> = Declared::new(
    8,
    "declared — the retry count a 0x0c0a/0x0c0c parameter of 0xff (N2, the connect retries) gets: 8, a common IEEE 802.2 N2; the system sends every value explicitly",
);

/// What the port answers a `0x0c0a` or `0x0c0c` parameter block it refuses with.  The system
/// builds its blocks from the controller description, whose values are all in range, and
/// refuses out-of-range values itself.
pub const REFUSED_REMOTE_SAP: Declared<u32> = Declared::new(
    0x3300_2a4f,
    "declared — the port refuses a new station whose remote SAP (+0x16) is null, global or a group SAP with 0x33002a4f; the system sends the controller's DSAP, so the status is never answered",
);
pub const REFUSED_MAX_I: Declared<u32> = Declared::new(
    0x3300_2a5f,
    "declared — the port refuses a station whose largest I-field (+0x38) is more than the port's or the SAP's with 0x33002a5f; the system sends 0x5d8, so the status is never answered",
);
pub const REFUSED_T2_N3: Declared<u32> = Declared::new(
    0x3300_2a52,
    "declared — the port refuses T2 (+0x1a) and N3 (+0x1c) not both zero or both set, or N3 over 0x7f, with 0x33002a52; the system sends them in range, so the status is never answered",
);
pub const REFUSED_WINDOW: Declared<u32> =
    Declared::new(0x3300_2a51, "declared — the port refuses a transmit window (+0x1d) not 1..=0x7f with 0x33002a51; the system sends one in range, so the status is never answered");
pub const REFUSED_DYNAMIC_WINDOW: Declared<u32> =
    Declared::new(0x3300_2a53, "declared — the port refuses a dynamic-window flag (+0x1e) not 0 or 1 with 0x33002a53; the system sends 0 or 1, so the status is never answered");
pub const REFUSED_WINDOW_STEP: Declared<u32> =
    Declared::new(0x3300_2a54, "declared — the port refuses a window step Nw (+0x1f) not 1..=TW with 0x33002a54; the system sends one in range, so the status is never answered");
pub const REFUSED_PRIORITY: Declared<u32> = Declared::new(
    0x3300_2a7b,
    "declared — the port refuses a new station with an access priority (+0x22) on Ethernet with 0x33002a7b; the system sends 0, so the status is never answered",
);
pub const REFUSED_FLAG_23: Declared<u32> =
    Declared::new(0x3300_2a50, "declared — the port refuses the FRMR flag (+0x23) not 0 or 1 with 0x33002a50; the system sends 1, so the status is never answered");
pub const REFUSED_ROUTING: Declared<u32> = Declared::new(
    0x3300_2a55,
    "declared — the port refuses routing information (+0x25 not 0) on Ethernet with 0x33002a55; the system sends 0, so the status is never answered",
);
pub const REFUSED_MODIFY_PRIORITY: Declared<u32> = Declared::new(
    0x3300_2ad2,
    "declared — the port refuses a 0x0c0c whose change mask names the access priority on Ethernet with 0x33002ad2; the system's 0x0c0c changes only the largest I-field, so the status is never answered",
);
pub const REFUSED_MODIFY_ROUTING: Declared<u32> = Declared::new(
    0x3300_2ad3,
    "declared — the port refuses a 0x0c0c whose change mask names the routing information on Ethernet with 0x33002ad3; the system's 0x0c0c changes only the largest I-field, so the status is never answered",
);
pub const REFUSED_MODIFY_MAX_I: Declared<u32> = Declared::new(
    0x3300_2ada,
    "declared — the port refuses a 0x0c0c that would make a station's largest I-field larger with 0x33002ada; the system only lowers it, so the status is never answered",
);

/// Supervisory functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supervisory {
    Rr,
    Rnr,
    Rej,
}

/// Unnumbered functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unnumbered {
    Ui,
    Sabme,
    Ua,
    Disc,
    Dm,
    Frmr,
    Xid,
    Test,
}

impl Unnumbered {
    fn byte(self) -> u8 {
        match self {
            Unnumbered::Ui => control::UI,
            Unnumbered::Sabme => control::SABME,
            Unnumbered::Ua => control::UA,
            Unnumbered::Disc => control::DISC,
            Unnumbered::Dm => control::DM,
            Unnumbered::Frmr => control::FRMR,
            Unnumbered::Xid => control::XID,
            Unnumbered::Test => control::TEST,
        }
    }

    fn of(b: u8) -> Option<Unnumbered> {
        Some(match b & !control::PF_U {
            control::UI => Unnumbered::Ui,
            control::SABME => Unnumbered::Sabme,
            control::UA => Unnumbered::Ua,
            control::DISC => Unnumbered::Disc,
            control::DM => Unnumbered::Dm,
            control::FRMR => Unnumbered::Frmr,
            control::XID => Unnumbered::Xid,
            control::TEST => Unnumbered::Test,
            _ => return None,
        })
    }
}

/// An LLC control field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// An information frame: two bytes, `N(S) << 1`, `N(R) << 1 | P/F`.
    I { ns: u8, nr: u8, pf: bool },
    /// A supervisory frame: two bytes, the function, `N(R) << 1 | P/F`.
    S { kind: Supervisory, nr: u8, pf: bool },
    /// An unnumbered frame: one byte, P/F at `0x10`.
    U { kind: Unnumbered, pf: bool },
}

impl Control {
    pub fn encode(self) -> Vec<u8> {
        match self {
            Control::I { ns, nr, pf } => vec![(ns % MODULUS) << 1, (nr % MODULUS) << 1 | pf as u8],
            Control::S { kind, nr, pf } => {
                let f = match kind {
                    Supervisory::Rr => control::RR,
                    Supervisory::Rnr => control::RNR,
                    Supervisory::Rej => control::REJ,
                };
                vec![f, (nr % MODULUS) << 1 | pf as u8]
            }
            Control::U { kind, pf } => vec![kind.byte() | if pf { control::PF_U } else { 0 }],
        }
    }

    /// The control field at the start of `b`, and its length.
    pub fn decode(b: &[u8]) -> Result<(Control, usize), PduError> {
        let c = *b.first().ok_or(PduError::Short)?;
        if c & 0x01 == 0 {
            let d = *b.get(1).ok_or(PduError::Short)?;
            return Ok((Control::I { ns: c >> 1, nr: d >> 1, pf: d & 1 == 1 }, 2));
        }
        if c & 0x03 == 0x01 {
            let d = *b.get(1).ok_or(PduError::Short)?;
            let kind = match c {
                control::RR => Supervisory::Rr,
                control::RNR => Supervisory::Rnr,
                control::REJ => Supervisory::Rej,
                _ => return Err(PduError::Control(c)),
            };
            return Ok((Control::S { kind, nr: d >> 1, pf: d & 1 == 1 }, 2));
        }
        let kind = Unnumbered::of(c).ok_or(PduError::Control(c))?;
        Ok((Control::U { kind, pf: c & control::PF_U != 0 }, 1))
    }
}

/// Why an LLC PDU does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PduError {
    /// Shorter than its header.
    Short,
    /// A control field LLC does not define.
    Control(u8),
}

/// One LLC PDU: `DSAP, SSAP | C/R, control, information`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pdu<'a> {
    pub dsap: u8,
    /// The SSAP without its command/response bit.
    pub ssap: u8,
    pub response: bool,
    pub control: Control,
    pub info: &'a [u8],
}

/// Parse the LLC PDU a frame carries (the bytes after the 802.3 length field, cut to it).
pub fn parse(llc: &[u8]) -> Result<Pdu<'_>, PduError> {
    if llc.len() < 3 {
        return Err(PduError::Short);
    }
    let (control, n) = Control::decode(&llc[2..])?;
    Ok(Pdu { dsap: llc[0], ssap: llc[1] & !SSAP_RESPONSE, response: llc[1] & SSAP_RESPONSE != 0, control, info: &llc[2 + n..] })
}

/// Build an LLC PDU.
pub fn build(dsap: u8, ssap: u8, response: bool, control: Control, info: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + info.len());
    b.push(dsap);
    b.push(ssap & !SSAP_RESPONSE | if response { SSAP_RESPONSE } else { 0 });
    b.extend_from_slice(&control.encode());
    b.extend_from_slice(info);
    b
}

/// Offsets in the `0x0c0a` parameter block (the DATA-OUT, its length at the block's `+4`).
/// The names are the controller description's LAN parameters, matched to the values the
/// system sends (see [`super::DEFAULT_TIMER`]).
pub mod param_off {
    /// Ten bytes kept with the station and quoted in a route-discovery TEST (not used on
    /// Ethernet); the system sends the controller's name.
    pub const HEAD: usize = 0x00;
    pub const REMOTE_MAC: usize = 0x10;
    pub const REMOTE_SAP: usize = 0x16;
    /// The inactivity timer Ti (the station's timer 3).
    pub const TI: usize = 0x18;
    /// The reply timer T1 while connected (timer 1); `0xff` = the port's default, 0 = 0x7f.
    pub const T1: usize = 0x19;
    /// The acknowledgement timer T2 (timer 2); 0 together with N3 0 = acknowledge at once.
    pub const T2: usize = 0x1a;
    /// N2, the retries of a poll while connected; `0xff` = the port's default.
    pub const N2: usize = 0x1b;
    /// N3, the I-frames received before an acknowledgement is sent (<= 0x7f).
    pub const N3: usize = 0x1c;
    /// TW, the most I-frames outstanding (1..=0x7f).
    pub const TW: usize = 0x1d;
    /// 0/1: the working window shrinks on recovery and grows back (dynamic windowing).
    pub const DYNAMIC_WINDOW: usize = 0x1e;
    /// Nw, acknowledged frames per step the working window grows back (1..=TW).
    pub const NW: usize = 0x1f;
    /// The timer of SABME, DISC and the XID/TEST commands (timer 1 while connecting, timer
    /// 4 for XID/TEST); `0xff` = the port's default, 0 = 0x7f.
    pub const T_CONNECT: usize = 0x20;
    /// Their retries; `0xff` = the port's default.
    pub const N_CONNECT: usize = 0x21;
    /// Token-ring access priority; must be 0 on Ethernet.
    pub const ACCESS_PRIORITY: usize = 0x22;
    /// A 0/1 flag: what a FRMR received does -- 1 (what the system sends) disconnects the
    /// station, 0 resets it with SABME (only 1 is done here).
    pub const FLAG_23: usize = 0x23;
    /// A byte echoed at `+6` of the station's `0x4d00`/`0x4c20`.
    pub const TAG: usize = 0x24;
    /// Routing information length (must be 0 on Ethernet) and up to 18 bytes of it.
    pub const RI_LEN: usize = 0x25;
    pub const RI: usize = 0x26;
    /// u32: the largest I-field; 0 = the SAP's, else the port's.
    pub const MAX_I: usize = 0x38;
    /// 1: segment outbound FID2 PIUs to the I-field (`0x0d12`), reassemble inbound.
    pub const SEGMENTING: usize = 0x3c;
    /// The shortest block that holds every field read (the system sends 0x3d bytes).
    pub const LEN_MIN: usize = 0x3d;
}

/// A station's parameters, from its `0x0c0a` parameter block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LsParams {
    pub remote_mac: [u8; 6],
    pub remote_sap: u8,
    pub ti: u8,
    pub t1: u8,
    pub t2: u8,
    pub n2: u8,
    pub n3: u8,
    pub tw: u8,
    pub dynamic_window: bool,
    pub nw: u8,
    pub t_connect: u8,
    pub n_connect: u8,
    pub flag_23: u8,
    pub tag: u8,
    pub max_i: u32,
    pub segmenting: bool,
    /// The block's first ten bytes, kept for the station's statistics record.
    pub head: [u8; 10],
}

/// Why a station's parameters are not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The port refuses the block with this status (`0x3300xxxx`).
    Code(u32, &'static str),
    /// A block whose answer is not known here (shorter than the fields read, or a change bit
    /// that names no field): not answerable truthfully.
    Unknown(String),
}

/// The port's defaults a `0xff` asks for ([`DEFAULT_TIMER`], [`DEFAULT_RETRIES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortDefaults {
    pub timer: u8,
    pub retries: u8,
}

impl Default for PortDefaults {
    fn default() -> PortDefaults {
        PortDefaults { timer: DEFAULT_TIMER.value(), retries: DEFAULT_RETRIES.value() }
    }
}

impl PortDefaults {
    /// A timer parameter: `0xff` the port's default, 0 the longest (0x7f).
    fn timer(self, v: u8) -> u8 {
        match v {
            0xff => self.timer,
            0 => 0x7f,
            v => v,
        }
    }

    /// A retry-count parameter: `0xff` the port's default.
    fn retries(self, v: u8) -> u8 {
        if v == 0xff {
            self.retries
        } else {
            v
        }
    }
}

impl LsParams {
    /// Read a new station's parameter block for Ethernet, where routing information and
    /// access priority are refused.  `sap_max_i` is the SAP's
    /// largest I-field (0 = none of its own).
    pub fn decode(p: &[u8], sap_max_i: u32, defaults: PortDefaults) -> Result<LsParams, Refusal> {
        Self::decode_for(p, sap_max_i, defaults, true)
    }

    /// As [`LsParams::decode`], for a new station (`new`) or for one the port made for a
    /// remote that called in (`0x0c0a` type 2): the remote's MAC and SAP are read only for a
    /// new station; for the other they stay what the remote's frame gave (the caller's).
    pub fn decode_for(p: &[u8], sap_max_i: u32, defaults: PortDefaults, new: bool) -> Result<LsParams, Refusal> {
        use param_off as o;
        if p.len() < o::LEN_MIN {
            return Err(Refusal::Unknown(format!(
                "a parameter block of {:#x} bytes; the port reads to {:#x}",
                p.len(),
                o::LEN_MIN
            )));
        }
        let remote_sap = p[o::REMOTE_SAP];
        if new && (remote_sap == 0 || remote_sap == 0xff || remote_sap & 1 == 1) {
            return Err(Refusal::Code(REFUSED_REMOTE_SAP.value(), "the remote SAP is null, global or a group"));
        }
        let port_max = PORT_MAX_I.value();
        let asked = u32::from_be_bytes([p[o::MAX_I], p[o::MAX_I + 1], p[o::MAX_I + 2], p[o::MAX_I + 3]]);
        let max_i = if asked == 0 {
            if sap_max_i != 0 {
                sap_max_i
            } else {
                port_max
            }
        } else if asked > port_max || (sap_max_i != 0 && asked > sap_max_i) {
            return Err(Refusal::Code(REFUSED_MAX_I.value(), "the largest I-field is more than the port's or the SAP's"));
        } else {
            asked
        };
        let t1 = defaults.timer(p[o::T1]);
        let t_connect = defaults.timer(p[o::T_CONNECT]);
        let (t2, n3) = (p[o::T2], p[o::N3]);
        if (t2 == 0) != (n3 == 0) || n3 > 0x7f {
            return Err(Refusal::Code(REFUSED_T2_N3.value(), "T2 and N3 are not both zero or both set, or N3 is over 0x7f"));
        }
        let n2 = defaults.retries(p[o::N2]);
        let n_connect = defaults.retries(p[o::N_CONNECT]);
        let tw = p[o::TW];
        if tw == 0 || tw > 0x7f {
            return Err(Refusal::Code(REFUSED_WINDOW.value(), "the transmit window is not 1..=0x7f"));
        }
        let dynamic = p[o::DYNAMIC_WINDOW];
        if dynamic > 1 {
            return Err(Refusal::Code(REFUSED_DYNAMIC_WINDOW.value(), "the dynamic-window flag is not 0 or 1"));
        }
        let nw = p[o::NW];
        if nw == 0 || nw > tw {
            return Err(Refusal::Code(REFUSED_WINDOW_STEP.value(), "the window step is not 1..=TW"));
        }
        if p[o::ACCESS_PRIORITY] != 0 {
            return Err(Refusal::Code(REFUSED_PRIORITY.value(), "an access priority on Ethernet"));
        }
        if p[o::FLAG_23] > 1 {
            return Err(Refusal::Code(REFUSED_FLAG_23.value(), "the flag at +0x23 is not 0 or 1"));
        }
        if p[o::RI_LEN] != 0 {
            return Err(Refusal::Code(REFUSED_ROUTING.value(), "routing information on Ethernet"));
        }
        let mut remote_mac = [0u8; 6];
        remote_mac.copy_from_slice(&p[o::REMOTE_MAC..o::REMOTE_MAC + 6]);
        let mut head = [0u8; 10];
        head.copy_from_slice(&p[o::HEAD..o::HEAD + 10]);
        Ok(LsParams {
            remote_mac,
            remote_sap,
            ti: p[o::TI],
            t1,
            t2,
            n2,
            n3,
            tw,
            dynamic_window: dynamic == 1,
            nw,
            t_connect,
            n_connect,
            flag_23: p[o::FLAG_23],
            tag: p[o::TAG],
            max_i,
            segmenting: p[o::SEGMENTING] == 1,
            head,
        })
    }

    /// A station's parameters changed by `0x0c0c`: each bit of `mask`
    /// (the block's `+0x0c` halfword) takes one field
    /// of the parameter block `p`, checked as a new station's is; the rest stay.  On
    /// Ethernet routing information and access priority are refused, and the largest
    /// I-field can only shrink.  All or nothing: a refusal changes no field.
    pub fn modify(&self, p: &[u8], mask: u16, defaults: PortDefaults) -> Result<LsParams, Refusal> {
        use modify_bit as m;
        use param_off as o;
        if p.len() < o::LEN_MIN {
            return Err(Refusal::Unknown(format!(
                "a parameter block of {:#x} bytes; the port reads to {:#x}",
                p.len(),
                o::LEN_MIN
            )));
        }
        let unknown = mask & !m::ALL;
        if unknown != 0 {
            return Err(Refusal::Unknown(format!("change bits {unknown:#06x} that name no field")));
        }
        if p[o::RI_LEN] != 0 {
            return Err(Refusal::Code(REFUSED_ROUTING.value(), "routing information on Ethernet"));
        }
        let on = |bit: u16| mask & bit != 0;
        let mut n = self.clone();
        if on(m::T1) {
            n.t1 = defaults.timer(p[o::T1]);
        }
        if on(m::T2) || on(m::N3) {
            let (t2, n3) = (p[o::T2], p[o::N3]);
            if (t2 == 0) != (n3 == 0) || n3 > 0x7f {
                return Err(Refusal::Code(REFUSED_T2_N3.value(), "T2 and N3 are not both zero or both set, or N3 is over 0x7f"));
            }
            if on(m::T2) {
                n.t2 = t2;
            }
            if on(m::N3) {
                n.n3 = n3;
            }
        }
        if on(m::N2) {
            n.n2 = defaults.retries(p[o::N2]);
        }
        if on(m::TW) {
            let tw = p[o::TW];
            if tw == 0 || tw > 0x7f {
                return Err(Refusal::Code(REFUSED_WINDOW.value(), "the transmit window is not 1..=0x7f"));
            }
            n.tw = tw;
        }
        if on(m::DYNAMIC_WINDOW) {
            let d = p[o::DYNAMIC_WINDOW];
            if d > 1 {
                return Err(Refusal::Code(REFUSED_DYNAMIC_WINDOW.value(), "the dynamic-window flag is not 0 or 1"));
            }
            n.dynamic_window = d == 1;
        }
        if on(m::NW) {
            let nw = p[o::NW];
            if nw == 0 || nw > n.tw {
                return Err(Refusal::Code(REFUSED_WINDOW_STEP.value(), "the window step is not 1..=TW"));
            }
            n.nw = nw;
        }
        if on(m::FLAG_23) {
            if p[o::FLAG_23] > 1 {
                return Err(Refusal::Code(REFUSED_FLAG_23.value(), "the flag at +0x23 is not 0 or 1"));
            }
            n.flag_23 = p[o::FLAG_23];
        }
        if on(m::T_CONNECT) {
            n.t_connect = defaults.timer(p[o::T_CONNECT]);
        }
        if on(m::N_CONNECT) {
            n.n_connect = defaults.retries(p[o::N_CONNECT]);
        }
        if on(m::TI) {
            n.ti = p[o::TI];
        }
        if on(m::ACCESS_PRIORITY) {
            return Err(Refusal::Code(REFUSED_MODIFY_PRIORITY.value(), "an access priority on Ethernet"));
        }
        if on(m::RI) {
            return Err(Refusal::Code(REFUSED_MODIFY_ROUTING.value(), "routing information on Ethernet"));
        }
        if on(m::MAX_I) {
            let asked = u32::from_be_bytes([p[o::MAX_I], p[o::MAX_I + 1], p[o::MAX_I + 2], p[o::MAX_I + 3]]);
            if asked > self.max_i {
                return Err(Refusal::Code(REFUSED_MODIFY_MAX_I.value(), "the largest I-field would grow"));
            }
            n.max_i = asked;
        }
        if on(m::HEAD) {
            n.head.copy_from_slice(&p[o::HEAD..o::HEAD + 10]);
        }
        Ok(n)
    }
}

/// The `0x0c0c` block's change mask (`+0x0c`, a halfword): which parameter each bit takes.
pub mod modify_bit {
    pub const HEAD: u16 = 0x8000;
    pub const TI: u16 = 0x4000;
    pub const T1: u16 = 0x2000;
    pub const T2: u16 = 0x1000;
    pub const N2: u16 = 0x0800;
    pub const N3: u16 = 0x0400;
    pub const TW: u16 = 0x0200;
    pub const DYNAMIC_WINDOW: u16 = 0x0100;
    pub const NW: u16 = 0x0080;
    pub const T_CONNECT: u16 = 0x0040;
    pub const N_CONNECT: u16 = 0x0020;
    pub const ACCESS_PRIORITY: u16 = 0x0010;
    pub const FLAG_23: u16 = 0x0008;
    pub const RI: u16 = 0x0004;
    pub const MAX_I: u16 = 0x0002;
    pub const ALL: u16 = 0xfffe;
}

/// A station's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Open, no connection: what `0x0c0a` leaves.
    Disconnected,
    /// SABME sent, waiting for UA.
    Connecting,
    /// Connected: information transfer.
    Connected,
    /// DISC sent, waiting for UA or DM.
    Disconnecting,
    /// FRMR sent: connected, with a frame reject out.  The station
    /// waits for the remote to reset (SABME) or disconnect, sends the FRMR again on T1 and on
    /// any other frame, and gives the link up (DISC, `0x4d01` reason 3) when N2 resends go
    /// unanswered.
    Rejecting,
}

/// Why a connection ended or did not start.  [`Why::reason`] is the reason code the port
/// puts at `+0x0c` of the station's `0x4d01`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The remote station sent DISC.
    RemoteDisc,
    /// The remote station answered or sent DM.
    RemoteDm,
    /// The remote station rejected a frame (FRMR): the DISC the station sent for it was
    /// answered.
    RemoteFrmr,
    /// The retries of a command ran out with no answer (a FRMR this station sent going
    /// unanswered among them).
    NoAnswer,
}

impl Why {
    /// The `0x4d01` reason code of a station that went down this way: a received DM (1),
    /// DISC (2), retries run out (3), and the UA answering the DISC it sends after a FRMR
    /// received (5).  (Reason 7 is not a FRMR: it is a send or disconnect the system
    /// cancelled, which the port does not do.)
    pub fn reason(self) -> u32 {
        match self {
            Why::RemoteDm => 1,
            Why::RemoteDisc => 2,
            Why::NoAnswer => 3,
            Why::RemoteFrmr => 5,
        }
    }
}

/// A frame reject, as the station reports it to the port ([`Event::FrameReject`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// This station sent FRMR for one of the remote's frames; `bits` its reason (W 0x01,
    /// X 0x02, Y 0x04 the I-field too long, Z 0x08 an N(R) never sent).
    Sent { bits: u8 },
    /// This station sent its FRMR again (another frame arrived while it waits).
    Resent,
    /// The remote station sent FRMR: this station disconnects (DISC sent).
    Received,
}

/// What the station asks the port to do or tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Send this LLC PDU to the remote station.
    Frame(Vec<u8>),
    /// An I-field for the system (`0x4d10`).
    Data(Vec<u8>),
    /// The remote station acknowledged the I-frame sent under this tag.
    Acked(u64),
    /// A connect this station asked for is complete (UA).
    Connected,
    /// A frame was rejected, one way or the other: what was sent and not acknowledged is
    /// gone, and the system is told (`0x4d1a`).
    FrameReject(Reject),
    /// A disconnect this station asked for ended without the remote's UA (DM, or its
    /// retries ran out).
    DisconnectFailed(Why),
    /// A connect this station asked for failed.
    ConnectFailed(Why),
    /// The remote station asked to connect (SABME, its P bit) while this one was
    /// disconnected: the system decides ([`LinkStation::accept`]).
    RemoteConnect { pf: bool },
    /// A connection went down.
    Disconnected(Why),
    /// A disconnect this station asked for is complete.
    DisconnectDone,
    /// The answer to this station's XID command, and its information field.
    XidResponse(Vec<u8>),
    /// The XID command's retries ran out.
    XidFailed,
    /// The XID command out was ended by a connection starting (the remote's SABME, or this
    /// station's own connect): its 0x0c20 ends with 0x33002a58.
    XidCancelled,
    /// The remote station sent an XID command (its information field, and its P bit, which
    /// the response's F bit answers): the system answers it.
    XidCommand { info: Vec<u8>, pf: bool },
    /// The remote station entered (RNR) or left (RR, REJ, or an I-frame answering a poll)
    /// the busy state: the system is told (`0x4d50`).
    RemoteBusy(bool),
    /// A frame the station took no action on, and why (for the trace).
    Ignored(String),
}

/// One I-frame sent and not yet acknowledged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    ns: u8,
    info: Vec<u8>,
    tag: u64,
}

/// A link station.
#[derive(Debug, Clone)]
pub struct LinkStation {
    /// The port's name for it (`0xd3e2nnnn`).
    pub handle: u32,
    /// The system's name for it (the `0x0c0a` block's `+0x0c`): what it is reported under.
    pub correlator: u32,
    /// The local SAP and the connection that opened it.
    pub sap: u8,
    pub conn: u32,
    pub params: LsParams,
    pub state: State,
    vs: u8,
    vr: u8,
    va: u8,
    /// The working window (TW, or less while it grows back after recovery).
    window: u8,
    /// Frames acknowledged since the working window last grew.
    grown: u8,
    remote_busy: bool,
    local_busy: bool,
    reject_sent: bool,
    /// A command with P=1 is out and its F=1 answer not yet in.
    polling: bool,
    /// The remote sent SABME while this station's own was outstanding.
    remote_sabme: bool,
    /// The FRMR this station sent (its information field), sent again while it waits.
    frmr_info: Option<[u8; 5]>,
    /// The DISC out is the one a FRMR received made, not the system's: its answer goes up
    /// as the station going down.
    frmr_disc: bool,
    retries: u8,
    /// I-frames taken and not yet acknowledged.
    unacked_in: u8,
    t1: Option<u64>,
    t2: Option<u64>,
    ti: Option<u64>,
    /// The XID command out, its information and retries left, and its timer.
    xid: Option<(Vec<u8>, u8)>,
    t_xid: Option<u64>,
    sent: VecDeque<Sent>,
    waiting: VecDeque<(Vec<u8>, u64)>,
    /// Counters: I-frames sent and retransmitted, received, and frames discarded.
    pub i_sent: u64,
    pub i_resent: u64,
    pub i_received: u64,
    pub discarded: u64,
    /// Its statistics (`0x0442` type 2/6), and the thresholds they start over at (the
    /// port's, `0x0442` types 0x1000/0x1001).
    pub stats: StationStats,
    pub thresholds: Thresholds,
    /// Made by the port for a remote that called in: its parameters are placeholders until the
    /// system names it in a `0x0c0a` type 2.
    pub provisional: bool,
}

fn after(now: u64, tenths: u8) -> u64 {
    now + (tenths as u64 + 1) * TIMER_TICK.value()
}

fn seq_diff(a: u8, b: u8) -> u8 {
    a.wrapping_sub(b) % MODULUS
}

impl LinkStation {
    pub fn new(handle: u32, correlator: u32, sap: u8, conn: u32, params: LsParams) -> LinkStation {
        let window = params.tw;
        LinkStation {
            handle,
            correlator,
            sap,
            conn,
            params,
            state: State::Disconnected,
            vs: 0,
            vr: 0,
            va: 0,
            window,
            grown: 0,
            remote_busy: false,
            local_busy: false,
            reject_sent: false,
            polling: false,
            remote_sabme: false,
            frmr_info: None,
            frmr_disc: false,
            retries: 0,
            unacked_in: 0,
            t1: None,
            t2: None,
            ti: None,
            xid: None,
            t_xid: None,
            sent: VecDeque::new(),
            waiting: VecDeque::new(),
            i_sent: 0,
            i_resent: 0,
            i_received: 0,
            discarded: 0,
            stats: StationStats::default(),
            thresholds: Thresholds::default(),
            provisional: false,
        }
    }

    /// A station the port makes for a remote that called in (an XID command for no open
    /// station): the remote's address and SAP, the port's largest I-field; everything else
    /// waits for the system's `0x0c0a` type 2.
    pub fn called_in(handle: u32, sap: u8, conn: u32, remote_mac: [u8; 6], remote_sap: u8) -> LinkStation {
        let params = LsParams {
            remote_mac,
            remote_sap,
            ti: 0,
            t1: 0,
            t2: 0,
            n2: 0,
            n3: 0,
            tw: 1,
            dynamic_window: false,
            nw: 1,
            t_connect: 0,
            n_connect: 0,
            flag_23: 0,
            tag: 0,
            max_i: PORT_MAX_I.value(),
            segmenting: false,
            head: [0; 10],
        };
        let mut s = LinkStation::new(handle, 0, sap, conn, params);
        s.provisional = true;
        s
    }

    /// The system names a station the port made (`0x0c0a` type 2): its parameters (the
    /// remote's address and SAP kept) and its correlator.
    pub fn adopt(&mut self, mut params: LsParams, correlator: u32) {
        params.remote_mac = self.params.remote_mac;
        params.remote_sap = self.params.remote_sap;
        self.window = params.tw;
        self.params = params;
        self.correlator = correlator;
        self.provisional = false;
    }

    /// The system changed the station's parameters (`0x0c0c`): a new transmit window is
    /// also the working window.
    pub fn modify(&mut self, params: LsParams) {
        if params.tw != self.params.tw {
            self.window = params.tw;
            self.grown = 0;
        }
        self.params = params;
    }

    /// Whether a frame from `mac`, SSAP `ssap`, to DSAP `dsap` is this station's.
    pub fn is_for(&self, mac: &[u8], ssap: u8, dsap: u8) -> bool {
        mac == self.params.remote_mac && ssap == self.params.remote_sap && dsap == self.sap
    }

    /// I-frames sent and not acknowledged, and waiting for the window.
    pub fn outstanding(&self) -> (usize, usize) {
        (self.sent.len(), self.waiting.len())
    }

    pub fn sequence(&self) -> (u8, u8, u8) {
        (self.vs, self.vr, self.va)
    }

    fn frame(&mut self, response: bool, c: Control, info: &[u8], out: &mut Vec<Event>) {
        self.count(StationCounter::FramesSent, 1);
        let kind = match c {
            Control::I { .. } => {
                self.count(StationCounter::IBytesSent, info.len() as u32);
                Some(StationCounter::ISent)
            }
            Control::S { kind: Supervisory::Rnr, .. } => Some(StationCounter::RnrSent),
            Control::S { kind: Supervisory::Rej, .. } => Some(StationCounter::RejSent),
            Control::U { kind: Unnumbered::Frmr, .. } => Some(StationCounter::FrmrSent),
            Control::U { kind: Unnumbered::Sabme, .. } => Some(StationCounter::SabmeSent),
            Control::U { kind: Unnumbered::Disc, .. } => Some(StationCounter::DiscSent),
            Control::U { kind: Unnumbered::Dm, .. } => Some(StationCounter::DmSent),
            _ => None,
        };
        if let Some(k) = kind {
            self.count(k, 1);
        }
        out.push(Event::Frame(build(self.params.remote_sap, self.sap, response, c, info)));
    }

    /// Count `n` in one of the station's statistics (see [`StationStats`]).
    fn count(&mut self, which: StationCounter, n: u32) {
        let th = self.thresholds;
        self.stats.add(which, n, &th);
    }

    /// Count a PDU the station took: every one in its frames received, each kind counted in
    /// its own (I, RR, RNR, REJ, DM, DISC, FRMR, SABME).  An I-frame counts only when it fits
    /// the station's largest I-field (a longer one is refused with FRMR, uncounted).
    fn count_received(&mut self, pdu: &Pdu<'_>) {
        let kind = match pdu.control {
            Control::I { .. } if pdu.info.len() as u32 > self.params.max_i => None,
            Control::I { .. } => {
                self.count(StationCounter::IBytesReceived, pdu.info.len() as u32);
                Some(StationCounter::IReceived)
            }
            Control::S { kind: Supervisory::Rnr, .. } => Some(StationCounter::RnrReceived),
            Control::S { kind: Supervisory::Rej, .. } => Some(StationCounter::RejReceived),
            Control::U { kind: Unnumbered::Frmr, .. } => Some(StationCounter::FrmrReceived),
            Control::U { kind: Unnumbered::Sabme, .. } => Some(StationCounter::SabmeReceived),
            Control::U { kind: Unnumbered::Disc, .. } => Some(StationCounter::DiscReceived),
            Control::U { kind: Unnumbered::Dm, .. } => Some(StationCounter::DmReceived),
            _ => None,
        };
        self.count(StationCounter::FramesReceived, 1);
        if let Some(k) = kind {
            self.count(k, 1);
        }
    }

    fn reset_sequence(&mut self) {
        self.vs = 0;
        self.vr = 0;
        self.va = 0;
        self.window = self.params.tw;
        self.grown = 0;
        self.remote_busy = false;
        self.reject_sent = false;
        self.polling = false;
        self.unacked_in = 0;
    }

    /// Ask to connect: SABME with P=1 under the connect timer and its retries.
    pub fn connect(&mut self, now: u64, out: &mut Vec<Event>) {
        self.cancel_xid(out);
        self.state = State::Connecting;
        self.remote_sabme = false;
        self.frmr_disc = false;
        self.retries = self.params.n_connect;
        self.frame(false, Control::U { kind: Unnumbered::Sabme, pf: true }, &[], out);
        self.t1 = Some(after(now, self.params.t_connect));
    }

    /// An XID command out ends when a connection starts (the system's `0x0d00`, or the
    /// remote's SABME): no more retries, and the system's 0x0c20 ends with 0x33002a58.
    fn cancel_xid(&mut self, out: &mut Vec<Event>) {
        if self.xid.take().is_some() {
            self.t_xid = None;
            out.push(Event::XidCancelled);
        }
    }

    /// Ask to disconnect: DISC with P=1 under the connect timer.  What was waiting to be
    /// sent is dropped; what was sent is never acknowledged.  From connecting too (the
    /// connect ends and DISC goes out).
    pub fn disconnect(&mut self, now: u64, out: &mut Vec<Event>) {
        self.state = State::Disconnecting;
        self.remote_sabme = false;
        self.frmr_disc = false;
        self.waiting.clear();
        self.sent.clear();
        self.t2 = None;
        self.ti = None;
        self.retries = self.params.n_connect;
        self.frame(false, Control::U { kind: Unnumbered::Disc, pf: true }, &[], out);
        self.t1 = Some(after(now, self.params.t_connect));
    }

    /// The system disconnects a station that sent FRMR: DM goes out and the station is
    /// disconnected.  The system's command completes, or the system would wait for it
    /// forever.
    pub fn abandon(&mut self, out: &mut Vec<Event>) {
        self.frame(true, Control::U { kind: Unnumbered::Dm, pf: false }, &[], out);
        self.state = State::Disconnected;
        self.frmr_info = None;
        self.t1 = None;
        self.t2 = None;
        self.ti = None;
        self.sent.clear();
        self.waiting.clear();
        self.reset_sequence();
    }

    /// Queue an I-field under `tag` and send what the window allows.
    pub fn send(&mut self, info: Vec<u8>, tag: u64, now: u64, out: &mut Vec<Event>) {
        self.waiting.push_back((info, tag));
        self.pump(now, out);
    }

    /// Send an XID command carrying `info` (the system's XID) under the connect timer.
    pub fn send_xid(&mut self, info: Vec<u8>, now: u64, out: &mut Vec<Event>) {
        self.frame(false, Control::U { kind: Unnumbered::Xid, pf: true }, &info, out);
        self.xid = Some((info, self.params.n_connect));
        self.t_xid = Some(after(now, self.params.t_connect));
    }

    /// Answer the remote's XID command with the system's information field.
    pub fn answer_xid(&mut self, info: &[u8], pf: bool, out: &mut Vec<Event>) {
        self.frame(true, Control::U { kind: Unnumbered::Xid, pf }, info, out);
    }

    /// Enter or leave local busy (the system cannot take more I-frames; `0x0d50`):
    /// entering sends RNR (a response, F=0) and starts
    /// counting received I-frames afresh; leaving sends RR -- a command with P=1 that
    /// checkpoints the link under T1 (and restarts Ti), or, while a poll of this station's
    /// is out already, a response with F=0.  False (nothing done) when the station is not
    /// connected: the port refuses it, 0x33002a5e.
    pub fn set_local_busy(&mut self, busy: bool, now: u64, out: &mut Vec<Event>) -> bool {
        if self.state != State::Connected {
            return false;
        }
        if self.local_busy == busy {
            return true;
        }
        self.local_busy = busy;
        if busy {
            self.count(StationCounter::LocalBusy, 1);
        }
        self.unacked_in = 0;
        self.t2 = None;
        if busy {
            self.frame(true, Control::S { kind: Supervisory::Rnr, nr: self.vr, pf: false }, &[], out);
        } else if self.polling {
            self.frame(true, Control::S { kind: Supervisory::Rr, nr: self.vr, pf: false }, &[], out);
        } else {
            self.polling = true;
            self.retries = self.params.n2;
            self.frame(false, Control::S { kind: Supervisory::Rr, nr: self.vr, pf: true }, &[], out);
            self.t1 = Some(after(now, self.params.t1));
            if self.params.ti != 0 {
                self.ti = Some(after(now, self.params.ti));
            }
        }
        true
    }

    /// Whether the station is in local busy (`0x0d50`).
    pub fn local_busy(&self) -> bool {
        self.local_busy
    }

    /// Whether the remote station said it is busy (RNR) and has not said otherwise since.
    pub fn remote_busy(&self) -> bool {
        self.remote_busy
    }

    /// Whether unnumbered information may go out by this station now (`0x0740`): it goes
    /// only on a connected station that is neither remote-busy nor waiting
    /// for the answer to a poll, and holds it otherwise.
    pub fn can_send_ui(&self) -> bool {
        self.state == State::Connected && !self.remote_busy && !self.polling
    }

    fn set_remote_busy(&mut self, busy: bool, out: &mut Vec<Event>) {
        if self.remote_busy != busy {
            self.remote_busy = busy;
            out.push(Event::RemoteBusy(busy));
        }
    }

    fn pump(&mut self, now: u64, out: &mut Vec<Event>) {
        if self.state != State::Connected || self.remote_busy || self.polling {
            return;
        }
        while (self.sent.len() as u8) < self.window {
            let Some((info, tag)) = self.waiting.pop_front() else { break };
            self.frame(false, Control::I { ns: self.vs, nr: self.vr, pf: false }, &info, out);
            self.sent.push_back(Sent { ns: self.vs, info, tag });
            self.vs = (self.vs + 1) % MODULUS;
            self.i_sent += 1;
            // N(R) rode along: nothing received is owed an acknowledgement any more.
            self.unacked_in = 0;
            self.t2 = None;
            if self.t1.is_none() {
                self.t1 = Some(after(now, self.params.t1));
                self.retries = self.params.n2;
            }
        }
    }

    /// Take the remote's N(R): acknowledge what it covers.  False when it is not one this
    /// station could have been sent (outside V(A)..=V(S)).
    fn take_nr(&mut self, nr: u8, now: u64, out: &mut Vec<Event>) -> bool {
        let span = seq_diff(self.vs, self.va);
        let acked = seq_diff(nr, self.va);
        if acked > span {
            return false;
        }
        for _ in 0..acked {
            if let Some(s) = self.sent.pop_front() {
                out.push(Event::Acked(s.tag));
                if self.params.dynamic_window && self.window < self.params.tw {
                    self.grown += 1;
                    if self.grown >= self.params.nw {
                        self.window += 1;
                        self.grown = 0;
                    }
                }
            }
        }
        self.va = nr;
        if acked > 0 {
            self.retries = self.params.n2;
            self.t1 = if self.sent.is_empty() && !self.polling { None } else { Some(after(now, self.params.t1)) };
        }
        true
    }

    /// Resend every unacknowledged I-frame from V(A) (go back N).
    fn resend(&mut self, now: u64, out: &mut Vec<Event>) {
        if self.params.dynamic_window {
            self.window = 1;
            self.grown = 0;
        }
        self.vs = self.va;
        let again: Vec<Sent> = self.sent.drain(..).collect();
        // Each I-frame going back on the queue counts as retransmitted, with its bytes; sent
        // again, it counts as an I-frame sent too.
        for s in &again {
            self.count(StationCounter::IResent, 1);
            self.count(StationCounter::IBytesResent, s.info.len() as u32);
        }
        for s in again.into_iter().rev() {
            self.waiting.push_front((s.info, s.tag));
        }
        let before = self.i_sent;
        self.pump(now, out);
        self.i_resent += self.i_sent - before;
        self.i_sent = before;
    }

    fn ack_now(&mut self, response_pf: bool, out: &mut Vec<Event>) {
        let kind = if self.local_busy { Supervisory::Rnr } else { Supervisory::Rr };
        self.frame(true, Control::S { kind, nr: self.vr, pf: response_pf }, &[], out);
        self.unacked_in = 0;
        self.t2 = None;
    }

    /// Reject one of the remote's frames: FRMR, the
    /// station's frame-reject state ([`State::Rejecting`]), what was sent and not
    /// acknowledged dropped (the port ends its sends), and the system told.
    fn frmr(&mut self, rejected: &[u8], response: bool, bits: u8, now: u64, out: &mut Vec<Event>) {
        let mut info = [0u8; 5];
        info[..rejected.len().min(2)].copy_from_slice(&rejected[..rejected.len().min(2)]);
        info[2] = self.vs << 1;
        info[3] = self.vr << 1 | response as u8;
        info[4] = bits;
        self.frame(true, Control::U { kind: Unnumbered::Frmr, pf: false }, &info, out);
        self.state = State::Rejecting;
        self.frmr_info = Some(info);
        self.sent.clear();
        self.waiting.clear();
        self.polling = false;
        self.t2 = None;
        self.ti = None;
        self.retries = self.params.n2;
        self.t1 = Some(after(now, self.params.t1));
        out.push(Event::FrameReject(Reject::Sent { bits }));
    }

    /// The FRMR out, again.
    fn frmr_again(&mut self, out: &mut Vec<Event>) {
        let info = self.frmr_info.unwrap_or_default();
        self.frame(true, Control::U { kind: Unnumbered::Frmr, pf: false }, &info, out);
    }

    /// The remote rejected one of this station's frames, with the `0x0c0a` flag at `+0x23`
    /// 1, as the system sends it: DISC with P=1 under the
    /// connect timer, what was sent and not acknowledged dropped, the system told; the UA
    /// answering takes the station down (reason 5), as do the retries running out (3).
    fn frmr_received(&mut self, now: u64, out: &mut Vec<Event>) {
        if self.params.flag_23 == 0 {
            out.push(Event::Ignored("FRMR received with the 0x0c0a +0x23 flag 0: the flag asks for a link reset (SABME); disconnected instead".into()));
        }
        self.state = State::Disconnecting;
        self.frmr_disc = true;
        self.frmr_info = None;
        self.sent.clear();
        self.waiting.clear();
        self.polling = false;
        self.t2 = None;
        self.ti = None;
        out.push(Event::FrameReject(Reject::Received));
        self.retries = self.params.n_connect;
        self.frame(false, Control::U { kind: Unnumbered::Disc, pf: true }, &[], out);
        self.t1 = Some(after(now, self.params.t_connect));
    }

    fn go_down(&mut self, why: Why, out: &mut Vec<Event>) {
        let was = self.state;
        let frmr_disc = std::mem::take(&mut self.frmr_disc);
        self.state = State::Disconnected;
        self.frmr_info = None;
        self.t1 = None;
        self.t2 = None;
        self.ti = None;
        self.sent.clear();
        self.waiting.clear();
        self.reset_sequence();
        match was {
            State::Connecting => out.push(Event::ConnectFailed(why)),
            // The DISC a FRMR received made: its answer (UA, or DM) is the station going
            // down for the FRMR; the retries running out, or the remote's DISC, as such.
            State::Disconnecting if frmr_disc => out.push(Event::Disconnected(match why {
                Why::RemoteDm => Why::RemoteFrmr,
                other => other,
            })),
            // The system's disconnect: the remote's DISC crossing it ends it as UA does;
            // DM, or no answer, ends it with the status for that.
            State::Disconnecting if why == Why::RemoteDisc => out.push(Event::DisconnectDone),
            State::Disconnecting => out.push(Event::DisconnectFailed(why)),
            _ => out.push(Event::Disconnected(why)),
        }
    }

    /// The system takes the remote's connection (its answer to `0x4d00`): UA, F = the
    /// SABME's P, and the link is up.  Only while disconnected.
    pub fn accept(&mut self, pf: bool, now: u64, out: &mut Vec<Event>) {
        if self.state != State::Disconnected {
            out.push(Event::Ignored(format!("the system took a connection while {:?}", self.state)));
            return;
        }
        self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
        self.up(now, out);
    }

    /// The system refuses the remote's connection: DM, F = the SABME's P.
    pub fn refuse(&mut self, pf: bool, out: &mut Vec<Event>) {
        self.frame(true, Control::U { kind: Unnumbered::Dm, pf }, &[], out);
    }

    fn up(&mut self, now: u64, out: &mut Vec<Event>) {
        self.state = State::Connected;
        self.reset_sequence();
        self.t1 = None;
        self.ti = (self.params.ti != 0).then(|| after(now, self.params.ti));
        out.push(Event::Connected);
    }

    /// A PDU from the remote station.
    pub fn on_pdu(&mut self, pdu: &Pdu<'_>, raw_control: &[u8], now: u64, out: &mut Vec<Event>) {
        self.count_received(pdu);
        if self.state == State::Connected && self.params.ti != 0 {
            self.ti = Some(after(now, self.params.ti));
        }
        match pdu.control {
            Control::U { kind, pf } => self.on_unnumbered(kind, pf, pdu, now, out),
            Control::I { .. } | Control::S { .. } if self.state == State::Rejecting => {
                // Waiting on the remote to reset or disconnect: the FRMR again, and the
                // system told again.
                self.discarded += 1;
                self.frmr_again(out);
                out.push(Event::FrameReject(Reject::Resent));
            }
            Control::S { kind, nr, pf } => {
                if self.state != State::Connected {
                    self.discarded += 1;
                    out.push(Event::Ignored(format!("{kind:?} while {:?}", self.state)));
                    return;
                }
                if !self.take_nr(nr, now, out) {
                    self.frmr(raw_control, pdu.response, 0x08, now, out);
                    return;
                }
                let answered_poll = pdu.response && pf && self.polling;
                if answered_poll {
                    self.polling = false;
                    if self.sent.is_empty() {
                        // The poll is answered and nothing waits on an acknowledgement: T1
                        // stops (Ti, restarted by any frame, watches the link again).
                        self.t1 = None;
                    }
                }
                match kind {
                    Supervisory::Rr => self.set_remote_busy(false, out),
                    Supervisory::Rnr => self.set_remote_busy(true, out),
                    Supervisory::Rej => {
                        self.set_remote_busy(false, out);
                        self.resend(now, out);
                    }
                }
                if answered_poll && kind != Supervisory::Rej && !self.sent.is_empty() {
                    self.resend(now, out);
                }
                if !pdu.response && pf {
                    self.ack_now(true, out);
                }
                self.pump(now, out);
            }
            Control::I { ns, nr, pf } => {
                if self.state != State::Connected {
                    self.discarded += 1;
                    out.push(Event::Ignored(format!("an I-frame while {:?}", self.state)));
                    return;
                }
                if pdu.info.len() as u32 > self.params.max_i {
                    self.frmr(raw_control, pdu.response, 0x04, now, out);
                    return;
                }
                if !self.take_nr(nr, now, out) {
                    self.frmr(raw_control, pdu.response, 0x08, now, out);
                    return;
                }
                if pdu.response && pf && self.polling {
                    self.polling = false;
                    if !self.sent.is_empty() {
                        self.resend(now, out);
                    } else {
                        self.t1 = None;
                    }
                }
                if self.local_busy {
                    // Not taken: the RNR the station is in says so again.
                    self.discarded += 1;
                    if !pdu.response && pf {
                        self.ack_now(true, out);
                    }
                } else if ns == self.vr {
                    if pdu.response && pf {
                        // An I-frame answering a poll: the remote is not busy.
                        self.set_remote_busy(false, out);
                    }
                    self.vr = (self.vr + 1) % MODULUS;
                    self.reject_sent = false;
                    self.i_received += 1;
                    out.push(Event::Data(pdu.info.to_vec()));
                    self.unacked_in += 1;
                    if !pdu.response && pf {
                        self.ack_now(true, out);
                    } else if self.params.n3 == 0 || self.unacked_in >= self.params.n3 {
                        // Sending an I-frame below may carry it instead; RR if nothing goes.
                        self.pump(now, out);
                        if self.unacked_in > 0 {
                            self.ack_now(false, out);
                        }
                    } else if self.t2.is_none() {
                        self.t2 = Some(after(now, self.params.t2));
                    }
                } else {
                    self.discarded += 1;
                    if !self.reject_sent {
                        self.reject_sent = true;
                        self.frame(true, Control::S { kind: Supervisory::Rej, nr: self.vr, pf: !pdu.response && pf }, &[], out);
                    } else if !pdu.response && pf {
                        self.ack_now(true, out);
                    }
                }
                self.pump(now, out);
            }
        }
    }

    fn on_unnumbered(&mut self, kind: Unnumbered, pf: bool, pdu: &Pdu<'_>, now: u64, out: &mut Vec<Event>) {
        if kind == Unnumbered::Sabme && !pdu.response {
            // A connection starting ends the XID exchange.
            self.cancel_xid(out);
        }
        match (kind, pdu.response) {
            (Unnumbered::Sabme, false) => match self.state {
                State::Disconnected => {
                    // The system decides whether to take the connection.
                    out.push(Event::RemoteConnect { pf });
                }
                State::Connecting => {
                    // Both ends asked at once: answer, and count the link up when our own
                    // SABME is answered or its timer runs out.
                    self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
                    self.remote_sabme = true;
                }
                State::Connected => {
                    // The remote reset the link: sequence numbers start again.
                    self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
                    let lost: Vec<Sent> = self.sent.drain(..).collect();
                    self.reset_sequence();
                    for s in lost.into_iter().rev() {
                        self.waiting.push_front((s.info, s.tag));
                    }
                    self.t1 = None;
                    out.push(Event::Ignored("the remote station reset the link (SABME)".into()));
                    self.pump(now, out);
                }
                State::Disconnecting => {
                    self.frame(true, Control::U { kind: Unnumbered::Dm, pf }, &[], out);
                }
                State::Rejecting => {
                    // The remote reset the link after this station's FRMR: UA, sequence
                    // numbers start again, information transfer resumes (what was sent was
                    // dropped with the FRMR).
                    self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
                    self.frmr_info = None;
                    self.reset_sequence();
                    self.state = State::Connected;
                    self.t1 = None;
                    self.ti = (self.params.ti != 0).then(|| after(now, self.params.ti));
                    out.push(Event::Ignored("the remote station reset the link after this station's FRMR (SABME)".into()));
                }
            },
            (Unnumbered::Ua, true) => match self.state {
                State::Connecting => self.up(now, out),
                State::Disconnecting if self.frmr_disc => self.go_down(Why::RemoteFrmr, out),
                State::Disconnecting => {
                    self.state = State::Disconnected;
                    self.t1 = None;
                    out.push(Event::DisconnectDone);
                }
                _ => {
                    self.discarded += 1;
                    out.push(Event::Ignored(format!("UA while {:?}", self.state)));
                }
            },
            (Unnumbered::Disc, false) => match self.state {
                State::Connected | State::Connecting | State::Rejecting => {
                    self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
                    self.go_down(Why::RemoteDisc, out);
                }
                State::Disconnecting => {
                    self.frame(true, Control::U { kind: Unnumbered::Ua, pf }, &[], out);
                    self.go_down(Why::RemoteDisc, out);
                }
                State::Disconnected => self.frame(true, Control::U { kind: Unnumbered::Dm, pf }, &[], out),
            },
            (Unnumbered::Dm, true) => match self.state {
                State::Disconnected => {
                    self.discarded += 1;
                    out.push(Event::Ignored("DM while disconnected".into()));
                }
                _ => self.go_down(Why::RemoteDm, out),
            },
            (Unnumbered::Frmr, true) => match self.state {
                State::Connected | State::Rejecting => self.frmr_received(now, out),
                State::Connecting | State::Disconnecting => self.go_down(Why::RemoteFrmr, out),
                State::Disconnected => {
                    self.discarded += 1;
                    out.push(Event::Ignored("FRMR while disconnected".into()));
                }
            },
            (Unnumbered::Xid, false) => out.push(Event::XidCommand { info: pdu.info.to_vec(), pf }),
            (Unnumbered::Xid, true) => {
                if self.xid.take().is_some() {
                    self.t_xid = None;
                    out.push(Event::XidResponse(pdu.info.to_vec()));
                } else {
                    self.discarded += 1;
                    out.push(Event::Ignored("an XID response with no XID command out".into()));
                }
            }
            (Unnumbered::Test, false) => {
                // The port answers TEST itself, echoing the information field.
                self.frame(true, Control::U { kind: Unnumbered::Test, pf }, pdu.info, out);
            }
            _ => {
                self.discarded += 1;
                out.push(Event::Ignored(format!(
                    "{kind:?} {}",
                    if pdu.response { "response" } else { "command" }
                )));
            }
        }
    }

    /// The next step one of the station's timers runs out.
    pub fn next_deadline(&self) -> Option<u64> {
        [self.t1, self.t2, self.ti, self.t_xid].into_iter().flatten().min()
    }

    /// Run the timers that have run out by `now`.
    pub fn tick(&mut self, now: u64, out: &mut Vec<Event>) {
        if self.t_xid.is_some_and(|at| at <= now) {
            match self.xid.as_mut() {
                Some((info, left)) if *left > 0 => {
                    *left -= 1;
                    let info = info.clone();
                    self.frame(false, Control::U { kind: Unnumbered::Xid, pf: true }, &info, out);
                    self.t_xid = Some(after(now, self.params.t_connect));
                }
                _ => {
                    self.xid = None;
                    self.t_xid = None;
                    out.push(Event::XidFailed);
                }
            }
        }
        if self.t2.is_some_and(|at| at <= now) {
            self.t2 = None;
            if self.state == State::Connected && self.unacked_in > 0 {
                self.ack_now(false, out);
            }
        }
        if self.t1.is_some_and(|at| at <= now) {
            self.t1 = None;
            if self.state != State::Disconnected {
                // The statistics count every reply-timer expiry.
                self.count(StationCounter::T1Expired, 1);
            }
            match self.state {
                State::Connecting if self.remote_sabme => self.up(now, out),
                State::Connecting | State::Disconnecting => {
                    if self.retries > 0 {
                        self.retries -= 1;
                        let kind = if self.state == State::Connecting { Unnumbered::Sabme } else { Unnumbered::Disc };
                        self.frame(false, Control::U { kind, pf: true }, &[], out);
                        self.t1 = Some(after(now, self.params.t_connect));
                    } else {
                        self.count(StationCounter::N2Expired, 1);
                        self.go_down(Why::NoAnswer, out);
                    }
                }
                State::Connected => self.checkpoint(now, out),
                State::Rejecting => {
                    if self.retries > 0 {
                        self.retries -= 1;
                        self.frmr_again(out);
                        self.t1 = Some(after(now, self.params.t1));
                    } else {
                        // No answer to the FRMR: DISC goes out and the station is reported
                        // down (reason 3), not waiting for the answer.
                        self.count(StationCounter::N2Expired, 1);
                        self.frame(false, Control::U { kind: Unnumbered::Disc, pf: true }, &[], out);
                        self.go_down(Why::NoAnswer, out);
                    }
                }
                State::Disconnected => {}
            }
        }
        if self.ti.is_some_and(|at| at <= now) {
            self.ti = None;
            if self.state == State::Connected && self.t1.is_none() {
                // Nothing heard for Ti: ask whether the remote is still there.
                self.retries = self.params.n2;
                self.checkpoint(now, out);
            }
        }
    }

    /// Poll the remote station (RR or RNR with P=1) under T1, or give the link up when
    /// N2 polls have gone unanswered.
    fn checkpoint(&mut self, now: u64, out: &mut Vec<Event>) {
        if self.polling && self.retries == 0 {
            // No answer to any poll: the link is gone.  DISC with P=1 goes out and the
            // station is reported down (0x4d01 reason 3) -- not waiting for the answer.
            self.count(StationCounter::N2Expired, 1);
            self.frame(false, Control::U { kind: Unnumbered::Disc, pf: true }, &[], out);
            self.go_down(Why::NoAnswer, out);
            return;
        }
        if self.polling {
            self.retries -= 1;
        }
        self.polling = true;
        let kind = if self.local_busy { Supervisory::Rnr } else { Supervisory::Rr };
        self.frame(false, Control::S { kind, nr: self.vr, pf: true }, &[], out);
        self.t1 = Some(after(now, self.params.t1));
    }
}

/// Every value this module asserts rather than derives, with its source.
pub fn declarations() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("LAN_LLC2_TIMER_TICK", format!("{}", TIMER_TICK.value()), TIMER_TICK.source),
        ("LAN_LLC2_PORT_MAX_I", format!("{:#x}", PORT_MAX_I.value()), PORT_MAX_I.source),
        ("LAN_LLC2_DEFAULT_TIMER", format!("{}", DEFAULT_TIMER.value()), DEFAULT_TIMER.source),
        ("LAN_LLC2_DEFAULT_RETRIES", format!("{}", DEFAULT_RETRIES.value()), DEFAULT_RETRIES.source),
        ("LAN_LLC2_REFUSED_REMOTE_SAP", format!("{:#010x}", REFUSED_REMOTE_SAP.value()), REFUSED_REMOTE_SAP.source),
        ("LAN_LLC2_REFUSED_MAX_I", format!("{:#010x}", REFUSED_MAX_I.value()), REFUSED_MAX_I.source),
        ("LAN_LLC2_REFUSED_T2_N3", format!("{:#010x}", REFUSED_T2_N3.value()), REFUSED_T2_N3.source),
        ("LAN_LLC2_REFUSED_WINDOW", format!("{:#010x}", REFUSED_WINDOW.value()), REFUSED_WINDOW.source),
        ("LAN_LLC2_REFUSED_DYNAMIC_WINDOW", format!("{:#010x}", REFUSED_DYNAMIC_WINDOW.value()), REFUSED_DYNAMIC_WINDOW.source),
        ("LAN_LLC2_REFUSED_WINDOW_STEP", format!("{:#010x}", REFUSED_WINDOW_STEP.value()), REFUSED_WINDOW_STEP.source),
        ("LAN_LLC2_REFUSED_PRIORITY", format!("{:#010x}", REFUSED_PRIORITY.value()), REFUSED_PRIORITY.source),
        ("LAN_LLC2_REFUSED_FLAG_23", format!("{:#010x}", REFUSED_FLAG_23.value()), REFUSED_FLAG_23.source),
        ("LAN_LLC2_REFUSED_ROUTING", format!("{:#010x}", REFUSED_ROUTING.value()), REFUSED_ROUTING.source),
        ("LAN_LLC2_REFUSED_MODIFY_PRIORITY", format!("{:#010x}", REFUSED_MODIFY_PRIORITY.value()), REFUSED_MODIFY_PRIORITY.source),
        ("LAN_LLC2_REFUSED_MODIFY_ROUTING", format!("{:#010x}", REFUSED_MODIFY_ROUTING.value()), REFUSED_MODIFY_ROUTING.source),
        ("LAN_LLC2_REFUSED_MODIFY_MAX_I", format!("{:#010x}", REFUSED_MODIFY_MAX_I.value()), REFUSED_MODIFY_MAX_I.source),
    ]
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(LsParams {
    remote_mac, remote_sap, ti, t1, t2, n2, n3, tw, dynamic_window, nw, t_connect, n_connect, flag_23, tag, max_i,
    segmenting, head
});
solstice_formats::state_enum!(State { Disconnected, Connecting, Connected, Disconnecting, Rejecting });
solstice_formats::state_struct!(Sent { ns, info, tag });
solstice_formats::state_struct!(LinkStation {
    handle, correlator, sap, conn, params, state, vs, vr, va, window, grown, remote_busy, local_busy, reject_sent,
    polling, remote_sabme, frmr_info, frmr_disc, retries, unacked_in, t1, t2, ti, xid, t_xid, sent, waiting, i_sent,
    i_resent, i_received, discarded, stats, thresholds, provisional
});

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x0a];
    const B: [u8; 6] = [0x02, 0x00, 0x35, 0x27, 0x23, 0x0b];

    /// A parameter block as a `*LAN` controller's defaults would give it (values chosen to
    /// be told apart).
    fn block(remote: [u8; 6]) -> Vec<u8> {
        let mut p = vec![0u8; 0x40];
        p[param_off::REMOTE_MAC..param_off::REMOTE_MAC + 6].copy_from_slice(&remote);
        p[param_off::REMOTE_SAP] = 0x04;
        p[param_off::TI] = 100;
        p[param_off::T1] = 10;
        p[param_off::T2] = 1;
        p[param_off::N2] = 10;
        p[param_off::N3] = 1;
        p[param_off::TW] = 2;
        p[param_off::NW] = 1;
        p[param_off::T_CONNECT] = 70;
        p[param_off::N_CONNECT] = 10;
        p
    }

    fn station(remote: [u8; 6], handle: u32) -> LinkStation {
        LinkStation::new(handle, 0x1000 + handle, 0x04, 7, LsParams::decode(&block(remote), 0, PortDefaults::default()).unwrap())
    }

    fn frames(out: &[Event]) -> Vec<Vec<u8>> {
        out.iter()
            .filter_map(|e| match e {
                Event::Frame(f) => Some(f.clone()),
                _ => None,
            })
            .collect()
    }

    /// Deliver every frame one station sent to the other; return the receiver's events.
    fn carry(from: &mut Vec<Event>, to: &mut LinkStation, now: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for f in frames(from) {
            let p = parse(&f).unwrap();
            let n = if matches!(p.control, Control::U { .. }) { 1 } else { 2 };
            to.on_pdu(&p, &f[2..2 + n], now, &mut out);
        }
        from.retain(|e| !matches!(e, Event::Frame(_)));
        out
    }

    #[test]
    fn control_fields_round_trip_and_the_unknown_is_refused() {
        for c in [
            Control::I { ns: 5, nr: 127, pf: true },
            Control::S { kind: Supervisory::Rnr, nr: 3, pf: false },
            Control::U { kind: Unnumbered::Sabme, pf: true },
            Control::U { kind: Unnumbered::Xid, pf: false },
        ] {
            let b = c.encode();
            assert_eq!(Control::decode(&b).unwrap(), (c, b.len()));
        }
        assert_eq!(Control::U { kind: Unnumbered::Sabme, pf: true }.encode(), vec![0x7f]);
        assert_eq!(Control::U { kind: Unnumbered::Ua, pf: true }.encode(), vec![0x73]);
        assert_eq!(Control::S { kind: Supervisory::Rr, nr: 1, pf: true }.encode(), vec![0x01, 0x03]);
        assert_eq!(Control::decode(&[0x0d, 0]), Err(PduError::Control(0x0d)));
        assert_eq!(Control::decode(&[0x2f]), Err(PduError::Control(0x2f)));
        assert_eq!(parse(&[0x04, 0x05]), Err(PduError::Short));
        let p = parse(&[0x04, 0x05, 0x73]).unwrap();
        assert!(p.response && p.ssap == 0x04 && p.control == Control::U { kind: Unnumbered::Ua, pf: true });
    }

    #[test]
    fn the_parameter_block_is_read_field_by_field() {
        let p = LsParams::decode(&block(B), 0, PortDefaults::default()).unwrap();
        assert_eq!((p.remote_mac, p.remote_sap, p.t1, p.t2, p.n2, p.n3, p.tw, p.nw), (B, 4, 10, 1, 10, 1, 2, 1));
        assert_eq!((p.ti, p.t_connect, p.n_connect, p.max_i), (100, 70, 10, 0x5d8));
        let refuse = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = block(B);
            f(&mut b);
            LsParams::decode(&b, 0, PortDefaults::default()).unwrap_err()
        };
        assert!(matches!(refuse(&|b| b[param_off::REMOTE_SAP] = 5), Refusal::Code(0x3300_2a4f, _)));
        assert!(matches!(refuse(&|b| b[param_off::N3] = 0), Refusal::Code(0x3300_2a52, _)));
        assert!(matches!(refuse(&|b| b[param_off::TW] = 0), Refusal::Code(0x3300_2a51, _)));
        assert!(matches!(refuse(&|b| b[param_off::NW] = 3), Refusal::Code(0x3300_2a54, _)));
        assert!(matches!(refuse(&|b| b[param_off::RI_LEN] = 2), Refusal::Code(0x3300_2a55, _)));
        assert!(matches!(refuse(&|b| b[param_off::ACCESS_PRIORITY] = 0x20), Refusal::Code(0x3300_2a7b, _)));
        assert!(matches!(refuse(&|b| b[param_off::MAX_I + 2] = 0x06), Refusal::Code(0x3300_2a5f, _)));
        let mut b = block(B);
        b[param_off::T1] = 0;
        b[param_off::MAX_I..param_off::MAX_I + 4].copy_from_slice(&0x400u32.to_be_bytes());
        let p = LsParams::decode(&b, 0, PortDefaults::default()).unwrap();
        assert_eq!((p.t1, p.max_i), (0x7f, 0x400));
        // A short block, or a change bit that names no field, is not answered by guess.
        assert!(matches!(LsParams::decode(&block(B)[..0x3c], 0, PortDefaults::default()), Err(Refusal::Unknown(_))));
        let p = LsParams::decode(&block(B), 0, PortDefaults::default()).unwrap();
        assert!(matches!(p.modify(&block(B), 0x0001, PortDefaults::default()), Err(Refusal::Unknown(_))));
    }

    #[test]
    fn a_parameter_of_0xff_takes_the_ports_declared_default_on_open_and_on_modify() {
        let mut b = block(B);
        for o in [param_off::T1, param_off::N2, param_off::T_CONNECT, param_off::N_CONNECT] {
            b[o] = 0xff;
        }
        let d = PortDefaults::default();
        assert_eq!((d.timer, d.retries), (DEFAULT_TIMER.value(), DEFAULT_RETRIES.value()));
        let p = LsParams::decode(&b, 0, d).unwrap();
        assert_eq!((p.t1, p.n2, p.t_connect, p.n_connect), (10, 8, 10, 8));
        // The other fields are as sent.
        assert_eq!((p.ti, p.t2, p.n3, p.tw), (100, 1, 1, 2));
        // A station opened with explicit values, changed to 0xff, takes the defaults too.
        let p = LsParams::decode(&block(B), 0, d).unwrap();
        let m = p
            .modify(&b, modify_bit::T1 | modify_bit::N2 | modify_bit::T_CONNECT | modify_bit::N_CONNECT, d)
            .unwrap();
        assert_eq!((m.t1, m.n2, m.t_connect, m.n_connect), (10, 8, 10, 8));
        // Another port's defaults are what a 0xff gets, a timer of 0 still the longest.
        let other = PortDefaults { timer: 30, retries: 3 };
        let p = LsParams::decode(&b, 0, other).unwrap();
        assert_eq!((p.t1, p.n2, p.t_connect, p.n_connect), (30, 3, 30, 3));
        b[param_off::T1] = 0;
        assert_eq!(LsParams::decode(&b, 0, other).unwrap().t1, 0x7f);
    }

    #[test]
    fn two_stations_connect_exchange_data_and_disconnect() {
        let (mut a, mut b) = (station(B, 1), station(A, 2));
        let mut out = Vec::new();
        a.connect(0, &mut out);
        assert_eq!(frames(&out), vec![vec![0x04, 0x04, 0x7f]]);
        // B's system has not opened... it has: B is Disconnected and is told of the SABME.
        let ev = carry(&mut out, &mut b, 10);
        assert_eq!(ev, vec![Event::RemoteConnect { pf: true }]);
        // B's system accepts by connecting too; A answers B's SABME with UA and B is up.
        let mut ob = Vec::new();
        b.connect(20, &mut ob);
        let mut ea = carry(&mut ob, &mut a, 30);
        assert!(frames(&ea).iter().any(|f| f[2] == 0x73), "{ea:?}");
        let eb = carry(&mut ea, &mut b, 40);
        assert!(eb.contains(&Event::Connected) && b.state == State::Connected);
        // A counts itself up when its own SABME's timer runs out (B never answered it).
        let mut oa = Vec::new();
        a.tick(after(0, 70), &mut oa);
        assert!(oa.contains(&Event::Connected) && a.state == State::Connected);

        // Data both ways, acknowledged.
        let mut oa = Vec::new();
        a.send(b"PIU-1".to_vec(), 101, 1000, &mut oa);
        a.send(b"PIU-2".to_vec(), 102, 1000, &mut oa);
        a.send(b"PIU-3".to_vec(), 103, 1000, &mut oa);
        assert_eq!(frames(&oa).len(), 2, "the window is 2");
        assert_eq!(a.outstanding(), (2, 1));
        let mut eb = carry(&mut oa, &mut b, 1010);
        let data: Vec<_> = eb.iter().filter_map(|e| if let Event::Data(d) = e { Some(d.clone()) } else { None }).collect();
        assert_eq!(data, vec![b"PIU-1".to_vec(), b"PIU-2".to_vec()]);
        // N3 = 1: B acknowledges each at once.
        let ea = carry(&mut eb, &mut a, 1020);
        assert!(ea.contains(&Event::Acked(101)) && ea.contains(&Event::Acked(102)));
        let mut ea = ea;
        let eb = carry(&mut ea, &mut b, 1030);
        assert!(eb.contains(&Event::Data(b"PIU-3".to_vec())));
        assert_eq!(b.sequence().1, 3);

        // A disconnects; B sees the DISC and A the UA.
        let mut oa = Vec::new();
        a.disconnect(2000, &mut oa);
        let mut eb = carry(&mut oa, &mut b, 2010);
        assert!(eb.contains(&Event::Disconnected(Why::RemoteDisc)));
        let ea = carry(&mut eb, &mut a, 2020);
        assert_eq!(ea, vec![Event::DisconnectDone]);
        assert_eq!((a.state, b.state), (State::Disconnected, State::Disconnected));
        // Each counted what it sent and took, at the statistics record's offsets.
        let (sa, sb) = (a.stats.u32s, b.stats.u32s);
        assert_eq!((sa[2], sa[4]), (3, 15), "A: three I-frames of five bytes sent");
        assert_eq!((sb[3], sb[5]), (3, 15), "B: the same three received");
        assert_eq!((a.stats.u16s[6], a.stats.u16s[8]), (1, 1), "A: a SABME and a DISC sent");
        assert_eq!((b.stats.u16s[7], b.stats.u16s[9]), (1, 1), "B: a SABME and a DISC received");
        assert_eq!(sa[0], frames_sent_by(&a), "every frame sent counts");
        assert!(sb[1] >= 5, "every frame taken counts: {}", sb[1]);
    }

    fn frames_sent_by(s: &LinkStation) -> u32 {
        s.stats.u32s[0]
    }

    fn connected() -> (LinkStation, LinkStation) {
        let (mut a, mut b) = (station(B, 1), station(A, 2));
        let mut out = Vec::new();
        a.connect(0, &mut out);
        b.state = State::Connected;
        let mut ob = Vec::new();
        for f in frames(&out) {
            // B's system took the connection: it answers UA.
            let p = parse(&f).unwrap();
            assert_eq!(p.control, Control::U { kind: Unnumbered::Sabme, pf: true });
            ob.push(Event::Frame(build(0x04, 0x04, true, Control::U { kind: Unnumbered::Ua, pf: true }, &[])));
        }
        let ea = carry(&mut ob, &mut a, 5);
        assert!(ea.contains(&Event::Connected));
        (a, b)
    }

    #[test]
    fn a_lost_frame_is_recovered_by_the_reply_timer_and_a_poll() {
        let (mut a, mut b) = connected();
        let mut oa = Vec::new();
        a.send(b"one".to_vec(), 1, 100, &mut oa);
        oa.clear(); // lost on the wire
        a.send(b"two".to_vec(), 2, 110, &mut oa);
        // B gets N(S)=1 while expecting 0: one REJ.
        let mut eb = carry(&mut oa, &mut b, 120);
        assert!(frames(&eb).iter().any(|f| f[2] == control::REJ), "{eb:?}");
        let mut ea = carry(&mut eb, &mut a, 130);
        // A goes back to N(R)=0 and resends both.
        let eb = carry(&mut ea, &mut b, 140);
        let data: Vec<_> = eb.iter().filter(|e| matches!(e, Event::Data(_))).cloned().collect();
        assert_eq!(data.len(), 2, "{eb:?}");
        assert_eq!(a.i_resent, 2);

        // B's acknowledgements reach A.
        let mut eb = eb;
        let ea = carry(&mut eb, &mut a, 150);
        assert!(ea.contains(&Event::Acked(1)) && ea.contains(&Event::Acked(2)), "{ea:?}");
        assert_eq!(a.outstanding(), (0, 0));

        // Now lose one with nothing after it: T1 runs out, A polls, B's F=1 answer
        // brings the resend.
        let mut oa = Vec::new();
        a.send(b"three".to_vec(), 3, 200, &mut oa);
        oa.clear();
        let mut oa = Vec::new();
        a.tick(after(200, 10), &mut oa);
        let polls = frames(&oa);
        assert_eq!(polls, vec![vec![0x04, 0x04, control::RR, 1]], "RR command, P=1, N(R)=0: A has received nothing");
        let mut eb = carry(&mut oa, &mut b, after(200, 10) + 1);
        let mut ea = carry(&mut eb, &mut a, after(200, 10) + 2);
        let eb = carry(&mut ea, &mut b, after(200, 10) + 3);
        assert!(eb.contains(&Event::Data(b"three".to_vec())), "{eb:?}");
    }

    #[test]
    fn an_answered_poll_on_an_idle_link_leaves_only_the_inactivity_timer() {
        let (mut a, mut b) = connected();
        // Ti runs out: A polls; B answers F=1; A's T1 stops, and the next thing due is Ti.
        let at = a.next_deadline().expect("Ti");
        let mut o = Vec::new();
        a.tick(at, &mut o);
        assert_eq!(frames(&o).len(), 1);
        let mut ob = Vec::new();
        let rr = frames(&o)[0].clone();
        b.on_pdu(&parse(&rr).unwrap(), &rr[2..4], at, &mut ob);
        let answer = frames(&ob)[0].clone();
        let mut oa = Vec::new();
        a.on_pdu(&parse(&answer).unwrap(), &answer[2..4], at + 1, &mut oa);
        assert!(frames(&oa).is_empty());
        let next = a.next_deadline().expect("Ti again");
        assert_eq!(next, at + 1 + (a.params.ti as u64 + 1) * TIMER_TICK.value());
    }

    #[test]
    fn two_idle_stations_whose_ti_runs_out_together_each_poll_once_and_answer_once() {
        // Both ends of an idle link run Ti, restarted by every frame received.  When the
        // two run out within one wire delay of each other (two guests started together),
        // each sends its poll (RR command P=1) and answers the other's (RR response F=1):
        // two RRs at once from each end, every interval, one station each.  IEEE 802.2 has
        // both ends answer a poll whatever their own state; nothing here breaks the tie.
        let (mut a, mut b) = connected();
        b.ti = a.ti;
        for _ in 0..3 {
            let at = a.next_deadline().expect("Ti");
            assert_eq!(b.next_deadline(), Some(at));
            let (mut oa, mut ob) = (Vec::new(), Vec::new());
            a.tick(at, &mut oa);
            b.tick(at, &mut ob);
            let (pa, pb) = (frames(&oa), frames(&ob));
            assert_eq!((pa.len(), pb.len()), (1, 1));
            assert!(!parse(&pa[0]).unwrap().response && !parse(&pb[0]).unwrap().response, "two polls");
            let mut answers_b = carry(&mut oa, &mut b, at + 1);
            let mut answers_a = carry(&mut ob, &mut a, at + 1);
            let (ra, rb) = (frames(&answers_a), frames(&answers_b));
            assert_eq!((ra.len(), rb.len()), (1, 1));
            assert!(parse(&ra[0]).unwrap().response && parse(&rb[0]).unwrap().response, "two answers");
            assert!(frames(&carry(&mut answers_a, &mut b, at + 2)).is_empty());
            assert!(frames(&carry(&mut answers_b, &mut a, at + 2)).is_empty());
        }
    }

    #[test]
    fn unanswered_polls_take_the_link_down_after_n2() {
        let (mut a, _b) = connected();
        let mut out = Vec::new();
        a.send(b"x".to_vec(), 1, 0, &mut out);
        let mut now = 0;
        let mut downs = 0;
        for _ in 0..40 {
            now = a.next_deadline().unwrap_or(now);
            let mut o = Vec::new();
            a.tick(now, &mut o);
            if o.contains(&Event::Disconnected(Why::NoAnswer)) {
                downs += 1;
                break;
            }
        }
        assert_eq!(downs, 1);
        assert_eq!(a.state, State::Disconnected);
        // Every reply-timer expiry counted, and the retries running out once.
        assert_eq!(a.stats.u16s[(StationCounter::N2Expired as usize - 0x20) / 2], 1);
        assert!(a.stats.u16s[(StationCounter::T1Expired as usize - 0x20) / 2] as u8 > a.params.n2);
        assert_eq!(a.stats.u32s[6], 0, "no poll answered: nothing went back on the queue");
    }

    #[test]
    fn a_sabme_nobody_answers_fails_after_the_connect_retries() {
        let mut a = station(B, 1);
        let mut out = Vec::new();
        a.connect(0, &mut out);
        let mut sabmes = frames(&out).len();
        let mut failed = false;
        while let Some(at) = a.next_deadline() {
            let mut o = Vec::new();
            a.tick(at, &mut o);
            sabmes += frames(&o).len();
            if o.contains(&Event::ConnectFailed(Why::NoAnswer)) {
                failed = true;
                break;
            }
        }
        assert!(failed);
        assert_eq!(sabmes, 1 + 10, "one SABME and N_connect retries");
    }

    #[test]
    fn remote_busy_holds_the_window_and_an_rr_releases_it() {
        let (mut a, _b) = connected();
        let mut out = Vec::new();
        let rnr = build(0x04, 0x04, true, Control::S { kind: Supervisory::Rnr, nr: 0, pf: false }, &[]);
        a.on_pdu(&parse(&rnr).unwrap(), &rnr[2..4], 10, &mut out);
        a.send(b"held".to_vec(), 9, 20, &mut out);
        assert!(frames(&out).is_empty());
        let rr = build(0x04, 0x04, true, Control::S { kind: Supervisory::Rr, nr: 0, pf: false }, &[]);
        a.on_pdu(&parse(&rr).unwrap(), &rr[2..4], 30, &mut out);
        assert_eq!(frames(&out).len(), 1);
    }

    #[test]
    fn a_connection_starting_ends_the_xid_exchange() {
        // The remote's SABME ends the XID out (and its retries).
        let mut a = station(B, 1);
        let mut out = Vec::new();
        a.send_xid(vec![0x32], 0, &mut out);
        let s = build(0x04, 0x04, false, Control::U { kind: Unnumbered::Sabme, pf: true }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&s).unwrap(), &s[2..3], 5, &mut o);
        assert_eq!(o, vec![Event::XidCancelled, Event::RemoteConnect { pf: true }]);
        assert_eq!(a.next_deadline(), None);
        // So does this station's own connect.
        let mut b = station(B, 1);
        b.send_xid(vec![0x32], 0, &mut out);
        let mut o = Vec::new();
        b.connect(5, &mut o);
        assert_eq!(o[0], Event::XidCancelled);
    }

    #[test]
    fn an_xid_command_goes_up_and_an_xid_response_answers_the_one_sent() {
        let mut a = station(B, 1);
        let mut out = Vec::new();
        a.send_xid(vec![0x32, 0x44], 0, &mut out);
        assert_eq!(frames(&out), vec![vec![0x04, 0x04, 0xbf, 0x32, 0x44]]);
        let r = build(0x04, 0x04, true, Control::U { kind: Unnumbered::Xid, pf: true }, &[0x32, 0x55]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&r).unwrap(), &r[2..3], 5, &mut o);
        assert_eq!(o, vec![Event::XidResponse(vec![0x32, 0x55])]);
        assert_eq!(a.next_deadline(), None);
        let c = build(0x04, 0x04, false, Control::U { kind: Unnumbered::Xid, pf: true }, &[0x32]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&c).unwrap(), &c[2..3], 6, &mut o);
        assert_eq!(o, vec![Event::XidCommand { info: vec![0x32], pf: true }]);
    }

    #[test]
    fn a_test_command_is_echoed() {
        let mut a = station(B, 1);
        let t = build(0x04, 0x04, false, Control::U { kind: Unnumbered::Test, pf: true }, b"ping");
        let mut o = Vec::new();
        a.on_pdu(&parse(&t).unwrap(), &t[2..3], 0, &mut o);
        assert_eq!(frames(&o), vec![build(0x04, 0x04, true, Control::U { kind: Unnumbered::Test, pf: true }, b"ping")]);
    }

    #[test]
    fn an_n_r_the_station_never_sent_is_rejected_with_frmr() {
        let (mut a, _b) = connected();
        let rr = build(0x04, 0x04, true, Control::S { kind: Supervisory::Rr, nr: 5, pf: false }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&rr).unwrap(), &rr[2..4], 0, &mut o);
        let f = frames(&o);
        assert_eq!(f[0][2], control::FRMR);
        assert_eq!(f[0][3..8], [control::RR, 5 << 1, 0, 1, 0x08]);
        assert!(o.contains(&Event::FrameReject(Reject::Sent { bits: 0x08 })));
        assert_eq!(a.state, State::Rejecting);

        // Another frame while the FRMR is out: the FRMR again, the system told again.
        let rr = build(0x04, 0x04, true, Control::S { kind: Supervisory::Rr, nr: 0, pf: false }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&rr).unwrap(), &rr[2..4], 10, &mut o);
        assert_eq!(frames(&o).len(), 1);
        assert_eq!(frames(&o)[0][2], control::FRMR);
        assert!(o.contains(&Event::FrameReject(Reject::Resent)));

        // No answer: the FRMR on T1, N2 times; then DISC and down, reason 3.
        let mut frmrs = 0;
        let mut down = None;
        while let Some(at) = a.next_deadline() {
            let mut o = Vec::new();
            a.tick(at, &mut o);
            for f in frames(&o) {
                match f[2] {
                    control::FRMR => frmrs += 1,
                    c => down = Some((c, o.clone())),
                }
            }
            if down.is_some() {
                break;
            }
        }
        assert_eq!(frmrs, a.params.n2 as usize);
        let (c, o) = down.expect("gave up");
        assert_eq!(c, control::DISC | control::PF_U);
        assert!(o.contains(&Event::Disconnected(Why::NoAnswer)));
        assert_eq!(Why::NoAnswer.reason(), 3);
        assert_eq!(a.state, State::Disconnected);
    }

    #[test]
    fn an_i_field_too_long_is_rejected_for_its_length_and_a_reset_resumes() {
        let (mut a, _b) = connected();
        a.params.max_i = 4;
        let i = build(0x04, 0x04, false, Control::I { ns: 0, nr: 0, pf: false }, b"too long");
        let mut o = Vec::new();
        a.on_pdu(&parse(&i).unwrap(), &i[2..4], 0, &mut o);
        assert!(o.contains(&Event::FrameReject(Reject::Sent { bits: 0x04 })));
        // The remote resets the link: UA, connected again.
        let sabme = build(0x04, 0x04, false, Control::U { kind: Unnumbered::Sabme, pf: true }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&sabme).unwrap(), &sabme[2..3], 5, &mut o);
        assert_eq!(frames(&o), vec![build(0x04, 0x04, true, Control::U { kind: Unnumbered::Ua, pf: true }, &[])]);
        assert_eq!(a.state, State::Connected);
        assert_eq!(a.sequence(), (0, 0, 0));
    }

    #[test]
    fn the_system_disconnecting_after_the_stations_frmr_gets_dm() {
        let (mut a, _b) = connected();
        let rr = build(0x04, 0x04, true, Control::S { kind: Supervisory::Rr, nr: 5, pf: false }, &[]);
        a.on_pdu(&parse(&rr).unwrap(), &rr[2..4], 0, &mut Vec::new());
        let mut o = Vec::new();
        a.abandon(&mut o);
        assert_eq!(frames(&o), vec![build(0x04, 0x04, true, Control::U { kind: Unnumbered::Dm, pf: false }, &[])]);
        assert_eq!((a.state, a.next_deadline()), (State::Disconnected, None));
    }

    #[test]
    fn a_frmr_received_disconnects_and_the_ua_takes_the_station_down_reason_5() {
        let (mut a, _b) = connected();
        a.params.flag_23 = 1;
        let mut o = Vec::new();
        a.send(b"lost".to_vec(), 9, 0, &mut o);
        let frmr = build(0x04, 0x04, true, Control::U { kind: Unnumbered::Frmr, pf: false }, &[0x00, 0x00, 0x02, 0x00, 0x08]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&frmr).unwrap(), &frmr[2..3], 10, &mut o);
        assert_eq!(frames(&o), vec![build(0x04, 0x04, false, Control::U { kind: Unnumbered::Disc, pf: true }, &[])]);
        assert!(o.contains(&Event::FrameReject(Reject::Received)));
        assert!(!o.iter().any(|e| matches!(e, Event::Ignored(_))), "{o:?}");
        assert_eq!((a.state, a.outstanding()), (State::Disconnecting, (0, 0)));
        let ua = build(0x04, 0x04, true, Control::U { kind: Unnumbered::Ua, pf: true }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&ua).unwrap(), &ua[2..3], 20, &mut o);
        assert_eq!(o, vec![Event::Disconnected(Why::RemoteFrmr)]);
        assert_eq!(Why::RemoteFrmr.reason(), 5);

        // Unanswered, the DISC's retries run out: reason 3.
        let (mut a, _b) = connected();
        a.params.flag_23 = 1;
        a.on_pdu(&parse(&frmr).unwrap(), &frmr[2..3], 10, &mut Vec::new());
        let mut last = Vec::new();
        while let Some(at) = a.next_deadline() {
            last.clear();
            a.tick(at, &mut last);
        }
        assert!(last.contains(&Event::Disconnected(Why::NoAnswer)), "{last:?}");
    }

    #[test]
    fn a_disconnect_while_connecting_sends_disc_and_dm_or_silence_fail_it() {
        let mut a = station(B, 1);
        let mut o = Vec::new();
        a.connect(0, &mut o);
        let mut o = Vec::new();
        a.disconnect(5, &mut o);
        assert_eq!(frames(&o), vec![build(0x04, 0x04, false, Control::U { kind: Unnumbered::Disc, pf: true }, &[])]);
        assert_eq!(a.state, State::Disconnecting);
        let dm = build(0x04, 0x04, true, Control::U { kind: Unnumbered::Dm, pf: true }, &[]);
        let mut o = Vec::new();
        a.on_pdu(&parse(&dm).unwrap(), &dm[2..3], 10, &mut o);
        assert_eq!(o, vec![Event::DisconnectFailed(Why::RemoteDm)]);

        let mut a = station(B, 1);
        a.connect(0, &mut Vec::new());
        a.disconnect(5, &mut Vec::new());
        let mut last = Vec::new();
        while let Some(at) = a.next_deadline() {
            last.clear();
            a.tick(at, &mut last);
        }
        assert_eq!(last, vec![Event::DisconnectFailed(Why::NoAnswer)]);
    }

    #[test]
    fn local_busy_refuses_i_frames_until_it_clears() {
        let (mut a, mut b) = connected();
        let mut ob = Vec::new();
        assert!(b.set_local_busy(true, 0, &mut ob));
        // RNR, a response, F=0.
        assert_eq!(frames(&ob)[0][1..], [0x05, control::RNR, 0]);
        // The remote learns it is busy: 0x4d50 on its side.
        let ea = carry(&mut ob, &mut a, 1);
        assert!(ea.contains(&Event::RemoteBusy(true)));
        let mut oa = Vec::new();
        a.send(b"not now".to_vec(), 1, 0, &mut oa);
        // Held by the remote's busy state: nothing goes.
        assert!(frames(&oa).is_empty());
        assert!(!a.can_send_ui());
        // Set again: nothing more.
        let mut ob = Vec::new();
        assert!(b.set_local_busy(true, 0, &mut ob));
        assert!(ob.is_empty());
        // Cleared: RR as a command with P=1 (a checkpoint under T1).
        let mut ob = Vec::new();
        assert!(b.set_local_busy(false, 0, &mut ob));
        assert_eq!(frames(&ob)[0][1..], [0x04, control::RR, 1]);
        assert!(b.next_deadline().is_some());
        // The remote answers F=1, leaves busy and sends what it held; b takes it.
        let ea = carry(&mut ob, &mut a, 1);
        assert!(ea.contains(&Event::RemoteBusy(false)));
        let mut oa: Vec<Event> = ea.into_iter().filter(|e| matches!(e, Event::Frame(_))).collect();
        let eb = carry(&mut oa, &mut b, 1);
        assert!(eb.iter().any(|e| matches!(e, Event::Data(d) if d == b"not now")), "{eb:?}");
    }

    #[test]
    fn an_i_frame_taken_while_locally_busy_is_discarded() {
        let (mut a, mut b) = connected();
        let mut ob = Vec::new();
        b.set_local_busy(true, 0, &mut ob);
        // a has not heard the RNR yet: its I-frame is not taken.
        let mut oa = Vec::new();
        a.send(b"early".to_vec(), 1, 0, &mut oa);
        let eb = carry(&mut oa, &mut b, 1);
        assert!(!eb.iter().any(|e| matches!(e, Event::Data(_))));
        assert_eq!(b.discarded, 1);
        // A station not connected refuses local busy.
        let mut s = LinkStation::new(0xd3e2_0005, 0, 0x04, 0, b.params.clone());
        assert!(!s.set_local_busy(true, 0, &mut Vec::new()));
    }
}
