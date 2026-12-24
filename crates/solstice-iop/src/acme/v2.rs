//! The 2625 Ethernet IOP: the port of [`super::port`] as OS/400 V2 drives it.
//!
//! V2R1's 2625 runs the same LLC and MAC as the 2617, and most of its records are the 2617's:
//! the activation's configurations, the port's status, the link stations, unit data sent and
//! received.  Where V2R1 sends a record of its own, the port answers it here:
//!
//! * One program, `a0100048`, activated once for each layer: the activation's name tells them
//!   apart, the MAC's beginning `ETHMAC` (EBCDIC), any other the LLC's.
//! * `0x0c0d` opens one SAP a request: a 0x0e-byte block naming a 0x46-byte record, the SAP at
//!   record `+0x18`, its type at `+0x17` (inferred from the values V2R1 sends: SAP 04 type 03,
//!   SAP 00 type 01); the system's own number for the SAP at block `+8`.  An open of a SAP
//!   already open halts the run (V2R1 never sends one; it would drop the SAP's registration).
//! * `0x0c04` registers the sending connection for a SAP: block `+0x0c` 0000 for its unit data,
//!   8000 for its station events (the 2617's `0x0c0f` bits 0x20 and 0x40); any other value is
//!   refused with `0x33002040`, as `0x0c05` refuses it.  The block's `+8` would name the SAP's
//!   handle, but V2R1 sends 0 there: the SAP the sending connection opened last.  The reply blob
//!   carries the system's number for the SAP, a fullword at `+8`, which the system indexes its
//!   SAP table by.  The card keeps each registration's connection apart; V2R1 registers both
//!   from the connection that opened the SAP, and a registration from another connection on a
//!   SAP one already holds halts the run (not modelled).
//! * `0x0c05` undoes a `0x0c04` (ENDSBS QTCP sends it): the same block, `+0x0c` 0000 for the
//!   unit data, 8000 for the station events; handle 0 names the SAP on which the sending
//!   connection holds that registration; a named handle whose registration another connection
//!   holds halts the run.  The 2625's program (its `0x0c05` handler, decoded)
//!   checks the block and the SAP's handle as `0x0c04`'s does, clears the registration the
//!   block names, and ends with status `0x33002aab` when it is not registered, `0x33002040` for
//!   any other `+0x0c`; the reply's blob is `0x0c04`'s with `0xcc05`.
//! * `0x0c0e` closes one SAP (a line's vary-off sends it): a 0x0c-byte block, the SAP's handle at
//!   `+8` (V2R1 sends 0: the port takes the SAP the sending connection opened first that is
//!   still open), no DATA-OUT.  The 2625's program (its `0x0c0e` handler, decoded) checks the
//!   handle as `0x0c04`'s does, closes the SAP's link stations, tells a connection other than
//!   the sender that holds a registration (event `0x4d1a`), and ends with status `0x13002abc`
//!   when the SAP still held a registration, else 0; the blob is `0xcc0e` with a zero fullword.
//!   The port closes the SAP and its link stations; a registration another connection holds
//!   halts the run (that event is not decoded).
//! * `0x0c31` asks 0x70 bytes of MAC configuration; the answer is 0x2c bytes, the frame size at
//!   `+2` (inferred) and the station address at `+6` (the system sends its ARP replies from it).
//!   A DATA-IN shorter than the answer halts the run, as the 2617's `0x0c31` does.
//! * `0x0442`, `0x0444` and `0x0445` complete with status 0 and nothing done: what they ask is
//!   not decoded, and the line runs without it.
//!
//! A handle-0 command from a connection with no SAP that fits ends with a status (`0x0c05`:
//! `0x33002aab`; `0x0c04`, `0x0c0e`: the port's `0x33002aa9`, no SAP open); with no SAP open at
//! all, or more than one that fits, the run halts.
//!
//! Unit data the system sends names handle 0, as its registration did: the port sends it on the
//! SAP the sending connection holds unit data for ([`super::port::unit_data_frames`]); a
//! connection holding unit data on more than one SAP halts the run.
//!
//! What the port runs over the 2625 is OS/400 V2's TCP/IP on an `*ETHV2` line.  The SAPs open
//! with no LLC type 2 flags, so SNA over the 2625 (an APPC controller's link stations) does not
//! connect yet.

use solstice_bus::ioa::{Command, Outcome, Reply};
use solstice_bus::rrcb::DataIn;

use super::port::{hex, mac_text, sap_results, AcmePort, AcmeSap, CLOSE_SAPS, OPEN_SAPS, READ_MAC_CONFIG, SAP_NOT_OPEN};
use crate::lan::link::STATUS_SAP_CLOSED;

/// The 2625's one program, the LLC and the MAC both.
pub const ETH_PROGRAM: u32 = 0xa010_0048;
/// The MAC's activation name begins `ETHMAC` (EBCDIC).
const MAC_NAME: [u8; 6] = [0xc5, 0xe3, 0xc8, 0xd4, 0xc1, 0xc3];
/// V2R1's `0x0c0d`: its block's length and its record's.
const OPEN_SAP_BLOCK_LEN: u16 = 0x0e;
const OPEN_SAP_RECORD_LEN: u16 = 0x46;
/// V2R1's SAP registration.
pub const REGISTER_SAP: u16 = 0x0c04;
/// V2R1's deregistration, `0x0c04` undone.
pub const DEREGISTER_SAP: u16 = 0x0c05;
/// `0x0c04`'s block `+0x0c`: the station events' registration, else unit data's.
const REGISTER_EVENTS: u16 = 0x8000;
const REGISTER_UNIT_DATA: u16 = 0x0000;
/// V2R1's `0x0c0e`: its block's length, and the 2625's status for a SAP closed with a
/// registration on it (from its program's `0x0c0e` handler).
const CLOSE_SAP_BLOCK_LEN: usize = 0x0c;
const CLOSED_REGISTERED: u32 = 0x1300_2abc;
/// The 2625's statuses for a `0x0c05` that clears nothing, and for a block `+0x0c` it does not
/// take (both from its program's `0x0c05` handler).
const NOT_REGISTERED: u32 = 0x3300_2aab;
const BAD_REGISTRATION: u32 = 0x3300_2040;
/// The registrations, as the 2617's `0x0c0f` bits.
const UNIT_DATA: u8 = 0x20;
const STATION_EVENTS: u8 = 0x40;
/// V2R1's `0x0c31`: the bytes it asks, and the 2625's answer.
const MAC_CONFIG_ASKED: u16 = 0x70;
const MAC_CONFIG_LEN: usize = 0x2c;
/// The frame size in the answer (inferred: Ethernet's 1500).
const FRAME_SIZE: u16 = 1500;
/// The commands completed with nothing done.
const UNDECODED_OK: [u16; 3] = [0x0442, 0x0444, 0x0445];

/// The layer an Activate of the 2625's program starts: the 2617's program for it, by the
/// activation's name.
pub fn activated_program(data_out: &[u8]) -> u32 {
    if data_out.starts_with(&MAC_NAME) {
        super::ETHERNET_MAC_PROGRAM
    } else {
        super::LLC_PROGRAM
    }
}

/// The 2625's MAC configuration: the frame size at `+2`, the station address at `+6`.
fn mac_config(mac: &[u8; 6]) -> [u8; MAC_CONFIG_LEN] {
    let mut c = [0u8; MAC_CONFIG_LEN];
    c[2..4].copy_from_slice(&FRAME_SIZE.to_be_bytes());
    c[6..12].copy_from_slice(mac);
    c
}

/// The reply blob for a command: its code with C0 set at `+6`, `n` at `+8` as a fullword.
fn blob(code: u16, n: u32) -> [u8; 16] {
    crate::lan::response_blob(code, [(n >> 16) as u16, n as u16, 0])
}

/// The SAP a command naming handle 0 means (V2R1 learns no handle), as the sending
/// connection holds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unnamed {
    /// `0x0c04`: the SAP the connection opened last.
    LastOpened,
    /// `0x0c05`: the SAP on which the connection holds these registrations.
    Holding(u8),
    /// `0x0c0e`: the SAP the connection opened first that is still open.
    FirstOpened,
}

impl AcmePort {
    /// The SAP `handle` names for connection `conn` (by its index in the open SAPs); `Ok(None)`
    /// when handle 0 means none of the connection's (the command is refused with a status),
    /// `Err` when the port cannot tell: a handle naming no open SAP, handle 0 with no SAP open,
    /// or handle 0 meaning more than one.
    fn v2_sap(&self, handle: u32, conn: u32, unnamed: Unnamed) -> Result<Option<usize>, String> {
        if handle != 0 {
            let k = self.saps.iter().position(|s| super::port::SAP_HANDLE_PREFIX.value() | u32::from(s.sap) == handle);
            return k.map(Some).ok_or_else(|| format!("names handle {handle:#010x}, no open SAP's"));
        }
        if self.saps.is_empty() {
            return Err("names handle 0 with no SAP open".to_string());
        }
        let mine = || self.saps.iter().enumerate().filter(|(_, s)| s.conn == conn).map(|(k, _)| k);
        Ok(match unnamed {
            Unnamed::LastOpened => mine().next_back(),
            Unnamed::FirstOpened => mine().next(),
            Unnamed::Holding(bits) => {
                let held: Vec<usize> = self.saps.iter().enumerate().filter(|(_, s)| s.registered & bits != 0 && s.reg_conn == conn).map(|(k, _)| k).collect();
                if held.len() > 1 {
                    let saps: Vec<String> = held.iter().map(|&k| format!("{:02x}", self.saps[k].sap)).collect();
                    return Err(format!("names handle 0, and connection {conn} holds {bits:#04x} on SAPs {}: which one it means is not decoded", saps.join(" and ")));
                }
                held.first().copied()
            }
        })
    }

    /// A command in V2R1's form on the LLC's connections; `None` for one the 2617's records
    /// answer.
    pub fn v2_command(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Option<Outcome> {
        match cmd.code {
            OPEN_SAPS if cmd.u16_at(0) == Some(OPEN_SAP_BLOCK_LEN) && cmd.u16_at(4) == Some(OPEN_SAP_RECORD_LEN) => Some(self.v2_open_sap(cmd)),
            REGISTER_SAP => Some(self.v2_register(cmd)),
            DEREGISTER_SAP => Some(self.v2_deregister(cmd)),
            CLOSE_SAPS if cmd.block.len() == CLOSE_SAP_BLOCK_LEN && cmd.data_out.is_empty() => Some(self.v2_close_sap(cmd)),
            READ_MAC_CONFIG if cmd.block.len() == 0x0c && cmd.u16_at(4) == Some(MAC_CONFIG_ASKED) => Some(self.v2_mac_config(cmd, data_in)),
            c if UNDECODED_OK.contains(&c) => {
                self.notes.push(format!("ACME| step {} command {c:#06x} completed, nothing done (not decoded): block {}", cmd.step, hex(cmd.block)));
                Some(Outcome::Complete { status: 0 })
            }
            _ => None,
        }
    }

    fn v2_open_sap(&mut self, cmd: &Command<'_>) -> Outcome {
        let Some(rec) = cmd.data_out.get(..usize::from(OPEN_SAP_RECORD_LEN)) else {
            return Outcome::Halt(format!("the 2625's 0x0c0d: a {:#x}-byte record, not {OPEN_SAP_RECORD_LEN:#x}: block {}", cmd.data_out.len(), hex(cmd.block)));
        };
        let s = AcmeSap { sap: rec[0x18], kind: rec[0x17], flags: 0, correlator: cmd.u32_at(8).unwrap_or(0), conn: cmd.conn, registered: 0, reg_conn: 0 };
        if let Some(o) = self.saps.iter().find(|o| o.sap == s.sap) {
            // a second open would drop the SAP's registration and move it in the open order the
            // handle-0 rules read; V2R1 never sends one
            return Outcome::Halt(format!(
                "the 2625's 0x0c0d opens SAP {:02x} on connection {}, already open on connection {} (registered {:#04x}): a second open is not decoded: block {}",
                s.sap,
                cmd.conn,
                o.conn,
                o.registered,
                hex(cmd.block)
            ));
        }
        self.notes.push(format!("ACME| step {} SAP {:02x} open on connection {}: type {:#04x}, the system's SAP {}", cmd.step, s.sap, s.conn, s.kind, s.correlator));
        self.saps.push(s);
        let (_, blob) = sap_results(&[s]);
        Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob) }
    }

    /// `0x0c04` and `0x0c05`'s block `+0x0c`: the registration it names, or `None` for any
    /// other value (or a block too short to hold one).
    fn v2_registration(cmd: &Command<'_>) -> Option<u8> {
        match cmd.u16_at(0x0c) {
            Some(REGISTER_UNIT_DATA) => Some(UNIT_DATA),
            Some(REGISTER_EVENTS) => Some(STATION_EVENTS),
            _ => None,
        }
    }

    fn v2_register(&mut self, cmd: &Command<'_>) -> Outcome {
        let Some(bits) = Self::v2_registration(cmd) else {
            self.notes.push(format!("ACME| ! step {} 0x0c04: block +0x0c not 0000 or 8000, refused: block {}", cmd.step, hex(cmd.block)));
            return Outcome::CompleteWith { status: BAD_REGISTRATION, reply: Reply::Blob(blob(REGISTER_SAP, 0)) };
        };
        let handle = cmd.u32_at(8).unwrap_or(0);
        let k = match self.v2_sap(handle, cmd.conn, Unnamed::LastOpened) {
            Ok(Some(k)) => k,
            Ok(None) => {
                self.notes.push(format!("ACME| ! step {} 0x0c04 names handle 0, and connection {} has no SAP open: refused {:#010x}", cmd.step, cmd.conn, SAP_NOT_OPEN.value()));
                return Outcome::CompleteWith { status: SAP_NOT_OPEN.value(), reply: Reply::Blob(blob(REGISTER_SAP, 0)) };
            }
            Err(why) => return Outcome::Halt(format!("the 2625's 0x0c04 {why}: block {}", hex(cmd.block))),
        };
        let s = &mut self.saps[k];
        if s.registered != 0 && s.reg_conn != cmd.conn {
            // the card keeps each registration's connection apart (its SAP's +0x10 and +0x14);
            // V2R1 registers both from the connection that opened the SAP
            return Outcome::Halt(format!(
                "the 2625's 0x0c04 registers {bits:#04x} on SAP {:02x} for connection {}, which connection {} holds {:#04x} on: a second connection's registration is not modelled: block {}",
                s.sap,
                cmd.conn,
                s.reg_conn,
                s.registered,
                hex(cmd.block)
            ));
        }
        s.registered |= bits;
        s.reg_conn = cmd.conn;
        let number = s.correlator;
        self.notes.push(format!("ACME| step {} SAP {:02x}: registered {:#04x} (connection {})", cmd.step, s.sap, s.registered, s.reg_conn));
        Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob(REGISTER_SAP, number)) }
    }

    fn v2_deregister(&mut self, cmd: &Command<'_>) -> Outcome {
        let Some(bits) = Self::v2_registration(cmd) else {
            self.notes.push(format!("ACME| ! step {} 0x0c05: block +0x0c not 0000 or 8000, refused: block {}", cmd.step, hex(cmd.block)));
            return Outcome::CompleteWith { status: BAD_REGISTRATION, reply: Reply::Blob(blob(DEREGISTER_SAP, 0)) };
        };
        let handle = cmd.u32_at(8).unwrap_or(0);
        let k = match self.v2_sap(handle, cmd.conn, Unnamed::Holding(bits)) {
            Ok(Some(k)) => k,
            Ok(None) => {
                self.notes.push(format!("ACME| ! step {} 0x0c05 of {bits:#04x} names handle 0, and connection {} holds it on no SAP: not registered", cmd.step, cmd.conn));
                return Outcome::CompleteWith { status: NOT_REGISTERED, reply: Reply::Blob(blob(DEREGISTER_SAP, 0)) };
            }
            Err(why) => return Outcome::Halt(format!("the 2625's 0x0c05 {why}: block {}", hex(cmd.block))),
        };
        let s = &mut self.saps[k];
        let number = s.correlator;
        if s.registered & bits == 0 {
            self.notes.push(format!("ACME| ! step {} SAP {:02x}: 0x0c05 of {bits:#04x}, not registered (registered {:#04x})", cmd.step, s.sap, s.registered));
            return Outcome::CompleteWith { status: NOT_REGISTERED, reply: Reply::Blob(blob(DEREGISTER_SAP, number)) };
        }
        if s.reg_conn != cmd.conn {
            // only a named handle gets here (handle 0 finds the sender's own registration)
            return Outcome::Halt(format!(
                "the 2625's 0x0c05 of {bits:#04x} on SAP {:02x} from connection {}, which connection {} holds: a deregistration by another connection is not modelled: block {}",
                s.sap,
                cmd.conn,
                s.reg_conn,
                hex(cmd.block)
            ));
        }
        s.registered &= !bits;
        if s.registered == 0 {
            s.reg_conn = 0;
        }
        self.notes.push(format!("ACME| step {} SAP {:02x}: deregistered {bits:#04x}, registered {:#04x} (connection {})", cmd.step, s.sap, s.registered, s.reg_conn));
        Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob(DEREGISTER_SAP, number)) }
    }

    fn v2_close_sap(&mut self, cmd: &Command<'_>) -> Outcome {
        let handle = cmd.u32_at(8).unwrap_or(0);
        let k = match self.v2_sap(handle, cmd.conn, Unnamed::FirstOpened) {
            Ok(Some(k)) => k,
            Ok(None) => {
                self.notes.push(format!("ACME| ! step {} 0x0c0e names handle 0, and connection {} has no SAP open: refused {:#010x}", cmd.step, cmd.conn, SAP_NOT_OPEN.value()));
                return Outcome::CompleteWith { status: SAP_NOT_OPEN.value(), reply: Reply::Blob(blob(CLOSE_SAPS, 0)) };
            }
            Err(why) => return Outcome::Halt(format!("the 2625's 0x0c0e {why}: block {}", hex(cmd.block))),
        };
        let s = self.saps[k];
        if s.registered != 0 && s.reg_conn != cmd.conn {
            return Outcome::Halt(format!(
                "the 2625's 0x0c0e closes SAP {:02x} on connection {}, registered {:#04x} by connection {}: the event the card sends that connection is not decoded: block {}",
                s.sap,
                cmd.conn,
                s.registered,
                s.reg_conn,
                hex(cmd.block)
            ));
        }
        self.saps.remove(k);
        // the SAP's link stations close with it, as the card's 0x0c0e handler closes them
        let gone = self.stations.close_on_sap(s.sap, STATUS_SAP_CLOSED.value());
        if !gone.is_empty() {
            self.notes.push(format!("ACME| step {} SAP {:02x} closed with its stations {gone:#010x?}: what waited on them ends {:#010x}", cmd.step, s.sap, STATUS_SAP_CLOSED.value()));
        }
        let status = if s.registered != 0 { CLOSED_REGISTERED } else { 0 };
        self.notes.push(format!("ACME| step {} SAP {:02x} closed (registered {:#04x}): status {status:#010x}", cmd.step, s.sap, s.registered));
        self.saps_closed(cmd.step);
        Outcome::CompleteWith { status, reply: Reply::Blob(blob(CLOSE_SAPS, 0)) }
    }

    fn v2_mac_config(&mut self, cmd: &Command<'_>, data_in: &mut DataIn<'_>) -> Outcome {
        if data_in.capacity() < MAC_CONFIG_LEN {
            return Outcome::Halt(format!("the 2625's 0x0c31: DATA-IN {:#x} for the {MAC_CONFIG_LEN:#x}-byte configuration", data_in.capacity()));
        }
        let c = mac_config(&self.link.mac);
        data_in.put(&c);
        self.notes.push(format!("ACME| step {} the MAC's configuration: {:#x} bytes of {:#x} asked, station {}", cmd.step, c.len(), MAC_CONFIG_ASKED, mac_text(&self.link.mac)));
        Outcome::CompleteWith { status: 0, reply: Reply::Blob(blob(READ_MAC_CONFIG, 0)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acme::LanCard;
    use solstice_bus::cisc::CiscRequest;
    use solstice_bus::ipcf::ServiceSelector;
    use solstice_bus::mem::FlatMemory;

    const MAC: [u8; 6] = [0x02, 0x04, 0xac, 0x0f, 0xf1, 0x7d];

    fn command<'a>(code: u16, block: &'a [u8], data_out: &'a [u8], conn: u32) -> Command<'a> {
        Command { code, block, data_out, conn, selector: ServiceSelector::IOP_CONTROL, activation: 0, request_id: 1, step: 0 }
    }

    fn port() -> AcmePort {
        let mut p = AcmePort::new(MAC, 0);
        p.card = LanCard::C2625;
        p
    }

    /// V2R1's 0x0c0d for SAP `sap` of type `kind`, the system's SAP `n`, on connection `conn`.
    fn open_on(p: &mut AcmePort, sap: u8, kind: u8, n: u32, conn: u32) -> Outcome {
        let mut block = vec![0, 0x0e, 0x0c, 0x0d, 0, 0x46, 0, 0];
        block.extend_from_slice(&n.to_be_bytes());
        block.extend_from_slice(&[0, 1]);
        let mut rec = vec![0u8; 0x46];
        rec[0x15] = 0x30;
        rec[0x17] = kind;
        rec[0x18] = sap;
        p.v2_open_sap(&command(OPEN_SAPS, &block, &rec, conn))
    }

    fn open(p: &mut AcmePort, sap: u8, kind: u8, n: u32) -> Outcome {
        open_on(p, sap, kind, n, 5)
    }

    /// `0x0c04` (`code` REGISTER_SAP) or `0x0c05` with handle 0 and `+0x0c` = `which`00.
    fn registration(p: &mut AcmePort, code: u16, which: u8, conn: u32) -> Outcome {
        let block = [0, 0x0e, (code >> 8) as u8, code as u8, 0, 0, 0, 0, 0, 0, 0, 0, which, 0];
        let c = command(code, &block, &[], conn);
        if code == REGISTER_SAP {
            p.v2_register(&c)
        } else {
            p.v2_deregister(&c)
        }
    }

    fn register(p: &mut AcmePort, which: u8) -> Outcome {
        registration(p, REGISTER_SAP, which, 5)
    }

    fn deregister(p: &mut AcmePort, which: u8) -> Outcome {
        registration(p, DEREGISTER_SAP, which, 5)
    }

    fn close_on(p: &mut AcmePort, conn: u32) -> Outcome {
        let block = [0, 0x0c, 0x0c, 0x0e, 0, 0, 0, 0, 0, 0, 0, 0];
        p.v2_close_sap(&command(CLOSE_SAPS, &block, &[], conn))
    }

    fn close(p: &mut AcmePort) -> Outcome {
        close_on(p, 5)
    }

    fn status(o: &Outcome) -> Option<u32> {
        match o {
            Outcome::CompleteWith { status, .. } | Outcome::Complete { status } => Some(*status),
            _ => None,
        }
    }

    fn sap(p: &AcmePort, sap: u8) -> AcmeSap {
        *p.saps.iter().find(|s| s.sap == sap).unwrap()
    }

    /// V2R1's vary-on: SAP 04 (type 03) and SAP 00 (type 01) opened on one connection, unit
    /// data then station events registered on SAP 00 from it.
    fn varied_on() -> AcmePort {
        let mut p = port();
        open(&mut p, 0x04, 0x03, 1);
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        register(&mut p, 0x80);
        p
    }

    #[test]
    fn the_activation_name_tells_the_layers_apart() {
        assert_eq!(activated_program(&[0xc5, 0xe3, 0xc8, 0xd4, 0xc1, 0xc3, 0xc7, 0xc3]), super::super::ETHERNET_MAC_PROGRAM);
        assert_eq!(activated_program(&[0xc5, 0xe3, 0xc8, 0xd3, 0xd3, 0xc3]), super::super::LLC_PROGRAM);
    }

    #[test]
    fn the_blob_is_the_lan_response_blob() {
        assert_eq!(&blob(REGISTER_SAP, 0x0001_0002)[..], &[0, 0, 0, 0, 0, 0, 0xcc, 0x04, 0, 1, 0, 2, 0, 0, 0, 0][..]);
    }

    #[test]
    fn a_registration_names_the_last_sap_opened_by_its_number() {
        let mut p = port();
        assert!(matches!(open(&mut p, 0x04, 0x03, 1), Outcome::CompleteWith { status: 0, .. }));
        assert!(matches!(open(&mut p, 0x00, 0x01, 2), Outcome::CompleteWith { status: 0, .. }));
        let Outcome::CompleteWith { status: 0, reply: Reply::Blob(b) } = register(&mut p, 0) else { panic!("not completed") };
        assert_eq!(&b[6..12], &[0xcc, 0x04, 0, 0, 0, 2]);
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (UNIT_DATA, 5));
        register(&mut p, 0x80);
        assert_eq!(sap(&p, 0).registered, UNIT_DATA | STATION_EVENTS);
        assert_eq!(sap(&p, 4).registered, 0);
    }

    /// Handle 0 is the sending connection's: a SAP another connection opened later takes
    /// neither its registration nor its deregistration.
    #[test]
    fn handle_0_names_the_sending_connections_sap() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        open_on(&mut p, 0x04, 0x03, 1, 7);
        assert_eq!(status(&register(&mut p, 0)), Some(0));
        assert_eq!((sap(&p, 0).registered, sap(&p, 4).registered), (UNIT_DATA, 0));
        assert_eq!(status(&deregister(&mut p, 0)), Some(0));
        assert_eq!(sap(&p, 0).registered, 0);
        // a connection with no SAP of its own: refused, nothing registered
        assert_eq!(status(&registration(&mut p, REGISTER_SAP, 0, 9)), Some(SAP_NOT_OPEN.value()));
        assert!(p.saps.iter().all(|s| s.registered == 0));
    }

    /// `0x0c04` takes 0000 and 8000 only, as `0x0c05` does; any other `+0x0c`, or a block too
    /// short to hold one, is refused with the card's status and registers nothing.
    #[test]
    fn a_registration_other_than_unit_data_or_events_is_refused() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        assert_eq!(status(&register(&mut p, 0x40)), Some(BAD_REGISTRATION));
        let short = [0, 0x0c, 0x0c, 0x04, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(status(&p.v2_register(&command(REGISTER_SAP, &short, &[], 5))), Some(BAD_REGISTRATION));
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (0, 0));
    }

    /// A second connection's registration on a SAP another holds halts: the card keeps one
    /// connection for each kind, and the port does not model the second.
    #[test]
    fn a_second_connections_registration_halts() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        let mut c = [0, 0x0e, 0x0c, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0].to_vec();
        c[8..12].copy_from_slice(&(super::super::port::SAP_HANDLE_PREFIX.value()).to_be_bytes());
        assert!(matches!(p.v2_register(&command(REGISTER_SAP, &c, &[], 7)), Outcome::Halt(_)));
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (UNIT_DATA, 5));
    }

    /// A deregistration naming the handle of a SAP another connection holds the registration
    /// on halts, as that connection's registration would.
    #[test]
    fn a_named_deregistration_by_another_connection_halts() {
        let mut p = varied_on();
        let mut c = [0, 0x0e, 0x0c, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].to_vec();
        c[8..12].copy_from_slice(&(super::super::port::SAP_HANDLE_PREFIX.value()).to_be_bytes());
        assert!(matches!(p.v2_deregister(&command(DEREGISTER_SAP, &c, &[], 7)), Outcome::Halt(_)));
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (UNIT_DATA | STATION_EVENTS, 5));
        assert_eq!(status(&p.v2_deregister(&command(DEREGISTER_SAP, &c, &[], 5))), Some(0));
        assert_eq!(sap(&p, 0).registered, STATION_EVENTS);
    }

    /// A second open of a SAP already open halts and leaves the SAP, its registration and the
    /// open order as they were.
    #[test]
    fn a_second_open_of_an_open_sap_halts() {
        let mut p = varied_on();
        assert!(matches!(open(&mut p, 0x04, 0x03, 3), Outcome::Halt(_)));
        assert!(matches!(open_on(&mut p, 0x00, 0x01, 3, 7), Outcome::Halt(_)));
        assert_eq!(p.saps.iter().map(|s| s.sap).collect::<Vec<_>>(), [0x04, 0x00]);
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn, sap(&p, 0).correlator), (UNIT_DATA | STATION_EVENTS, 5, 2));
    }

    #[test]
    fn a_deregistration_undoes_the_registration_it_names() {
        let mut p = varied_on();
        // ENDSBS QTCP's: 000e0c05 00000000 00000000 8000
        let Outcome::CompleteWith { status: 0, reply: Reply::Blob(b) } = deregister(&mut p, 0x80) else { panic!("not completed") };
        assert_eq!(&b[6..12], &[0xcc, 0x05, 0, 0, 0, 2]);
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (UNIT_DATA, 5));
        deregister(&mut p, 0);
        assert_eq!((sap(&p, 0).registered, sap(&p, 0).reg_conn), (0, 0));
    }

    #[test]
    fn a_deregistration_of_nothing_registered_ends_with_the_cards_status() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        assert_eq!(status(&deregister(&mut p, 0x80)), Some(NOT_REGISTERED));
        assert_eq!(status(&deregister(&mut p, 0x40)), Some(BAD_REGISTRATION));
        assert_eq!(p.saps[0].registered, UNIT_DATA);
        assert!(matches!(deregister(&mut port(), 0), Outcome::Halt(_)));
    }

    /// Handle 0 with the connection's registration on two SAPs: which one it means is not
    /// known, and the run halts.
    #[test]
    fn a_deregistration_held_on_two_saps_halts() {
        let mut p = port();
        open(&mut p, 0x04, 0x03, 1);
        register(&mut p, 0);
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        assert!(matches!(deregister(&mut p, 0), Outcome::Halt(_)));
    }

    /// V2R1's vary-off (MEASURED order: 0c0e, 0c05 unit data, 0c0e): the first close takes
    /// the SAP the connection opened first (04), the deregistration finds SAP 00's unit data,
    /// and SAP 00 closes with nothing registered: every status 0.
    #[test]
    fn the_vary_off_closes_the_first_opened_and_every_status_is_0() {
        let mut p = varied_on();
        deregister(&mut p, 0x80);
        let Outcome::CompleteWith { status, reply: Reply::Blob(b) } = close(&mut p) else { panic!("not completed") };
        assert_eq!((status, &b[6..12]), (0, &[0xcc, 0x0e, 0, 0, 0, 0][..]));
        assert_eq!(p.saps.iter().map(|s| s.sap).collect::<Vec<_>>(), vec![0x00]);
        assert_eq!(status_of(deregister(&mut p, 0)), 0);
        assert_eq!(status_of(close(&mut p)), 0);
        assert!(p.saps.is_empty());
        assert!(matches!(close(&mut p), Outcome::Halt(_)));
    }

    fn status_of(o: Outcome) -> u32 {
        status(&o).expect("completed")
    }

    #[test]
    fn a_close_of_a_sap_still_registered_ends_13002abc() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        assert_eq!(status_of(close(&mut p)), CLOSED_REGISTERED);
    }

    /// A close from a connection with no SAP while another's are open is refused; a close
    /// of a SAP another connection holds a registration on halts.
    #[test]
    fn a_close_finds_the_sending_connections_sap() {
        let mut p = port();
        open(&mut p, 0x00, 0x01, 2);
        register(&mut p, 0);
        assert_eq!(status_of(close_on(&mut p, 7)), SAP_NOT_OPEN.value());
        let mut named = [0, 0x0c, 0x0c, 0x0e, 0, 0, 0, 0, 0, 0, 0, 0];
        named[8..12].copy_from_slice(&(super::super::port::SAP_HANDLE_PREFIX.value()).to_be_bytes());
        assert!(matches!(p.v2_close_sap(&command(CLOSE_SAPS, &named, &[], 7)), Outcome::Halt(_)));
        assert_eq!(p.saps.len(), 1);
    }

    /// A SAP's link stations close with it.
    #[test]
    fn a_close_takes_the_saps_link_stations() {
        use crate::lan::llc2::{param_off, LinkStation, LsParams, PortDefaults};
        let mut p = port();
        open(&mut p, 0x04, 0x03, 1);
        let mut b = vec![0u8; 0x40];
        b[param_off::REMOTE_MAC..param_off::REMOTE_MAC + 6].copy_from_slice(&[0x02, 0, 0, 0, 0, 9]);
        b[param_off::REMOTE_SAP] = 0x04;
        b[param_off::T1] = 10;
        b[param_off::N2] = 10;
        b[param_off::TW] = 2;
        b[param_off::NW] = 1;
        let params = LsParams::decode(&b, 0, PortDefaults::default()).unwrap();
        p.stations.list.push(LinkStation::new(0x1001, 0x2001, 0x04, 5, params.clone()));
        p.stations.list.push(LinkStation::new(0x1002, 0x2002, 0x08, 5, params));
        assert_eq!(status_of(close(&mut p)), 0);
        assert_eq!(p.stations.list.iter().map(|s| s.handle).collect::<Vec<_>>(), vec![0x1002]);
    }

    #[test]
    fn a_registration_with_no_sap_open_halts() {
        assert!(matches!(register(&mut port(), 0), Outcome::Halt(_)));
    }

    #[test]
    fn the_mac_configuration_holds_the_station_at_six() {
        let c = mac_config(&MAC);
        assert_eq!(&c[2..4], &1500u16.to_be_bytes());
        assert_eq!(&c[6..12], &MAC);
    }

    /// `0x0c31` answers 0x2c bytes into a DATA-IN that holds them, and halts on a shorter one,
    /// as the 2617's does.
    #[test]
    fn a_mac_configuration_into_a_short_data_in_halts() {
        let block = [0, 0x0c, 0x0c, 0x31, 0, 0x70, 0, 0, 0, 0, 0, 0];
        let c = command(READ_MAC_CONFIG, &block, &[], 5);
        let mut mem = FlatMemory::new();
        let mut p = port();
        let o = p.v2_mac_config(&c, &mut CiscRequest::data_in_over(&[(0x1000, 0x70)], &mut mem));
        assert_eq!(status(&o), Some(0));
        for room in [0, 0x0b, 0x2b] {
            let mut di = CiscRequest::data_in_over(&[(0x1000, room)], &mut mem);
            assert!(matches!(p.v2_mac_config(&c, &mut di), Outcome::Halt(_)), "{room:#x}");
        }
    }
}
