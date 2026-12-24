//! The in-place services: an access the processor could not complete that the MACHINE answers
//! without vectoring the guest.
//!
//! **Direct store.** An effective address in the `0x801` segment is a direct-store (E=DS)
//! reference: the architecture has it raise a Data Storage interrupt with DSISR's direct-store
//! bit, and on the machine this simulator models the I/O bus answers it instead.  Every write
//! in the window is a register store the bus decodes (the doorbell among them); a READ is the
//! guest asking the bus something, and there is no register the bus answers a read from, so a
//! read is REFUSED -- handed back to the host, which stops the run and names the address --
//! unless the host declared that exact address readable, in which case it reads back the last
//! value the guest wrote there.  The host can instead declare that every access FAILS: the host
//! then raises the direct-store error interrupt, which is how an I/O address that does not
//! answer is reported to the guest.
//!
//! The decode is the load/store forms the machine services and nothing else: D-form `lwz`,
//! `lbz`, `lhz`, `stw`, `stb`, `sth`; DS-form `ld` / `std` (the update forms are not
//! serviced); X-form `ldx`, `lwzx`, `lbzx`, `lhzx`, `stdx`, `stwx`, `stbx`, `sthx`.  Anything
//! else is handed back unserviced, and the host stops on it.
//!
//! Whatever the answer, a direct-store access leaves its effective address in DAR and DSISR
//! clear: a later handler saves DAR, so that write is part of what the machine does at the
//! access (the caller performs it, before routing).
//!
//! Every serviced access is ledgered, in issue order, in a window that keeps the first rows
//! whole and a rolling tail, and COUNTS what falls out of the middle.
//!
//! **The reserved-opcode service.**  Primary opcode 60 is reserved in the architecture; the
//! firmware this machine boots issues words of that family as requests to its environment
//! (the environment mode the machine declares), and the machine services them in place: every
//! one is counted by site, the processor steps past the word, and four are given a meaning --
//! the halt (the run stops: the host names where), the log record (handed to the host, which
//! keeps the machine's log), the idle request (the clock's declared idle behaviour,
//! `crate::sched`) and everything else, stepped over.

use std::collections::{BTreeMap, BTreeSet};

pub use solstice_machine::window::Window;

/// The primary opcode of the reserved family the machine services.
pub const ESCAPE_MAJOR: u32 = 60;
/// The halt: the machine stops where the word stands.
pub const ESCAPE_HALT: u32 = 0xF060_002F;
/// The idle request: "idle until the time base reaches r3" (r5 the time base at the request).
pub const ESCAPE_IDLE: u32 = 0xF000_0066;
/// The log record: r3 = the record, r4 = its length, r5 = a selector.  Output only.
pub const ESCAPE_LOG: u32 = 0xF064_285A;

/// What a reserved-opcode word asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escape {
    /// Stop the machine.  Handed back: the host stops the run and names the site.
    Halt,
    /// Idle until a deadline.  Serviced in place by the clock's declared idle behaviour.
    Idle,
    /// A log record for the environment.  Handed back: the host keeps the machine's log.
    Log,
    /// No declared meaning: counted and stepped over.
    Other,
}

impl Escape {
    /// Whether the host must see the word (the halt and the log record) rather than the
    /// machine answering it in place.
    pub fn handed_back(self) -> bool {
        matches!(self, Escape::Halt | Escape::Log)
    }
}

/// Decode a word of the reserved family by its primary opcode and full value.  `None` for a
/// word that is not of the family.
pub fn escape_of(word: u32) -> Option<Escape> {
    if word >> 26 != ESCAPE_MAJOR {
        return None;
    }
    Some(match word {
        ESCAPE_HALT => Escape::Halt,
        ESCAPE_IDLE => Escape::Idle,
        ESCAPE_LOG => Escape::Log,
        _ => Escape::Other,
    })
}

/// The census of the reserved-opcode words the machine met: by (real address, word), the
/// count and the step of the first, and how many were serviced without the host (every word
/// except a halt and an idle request answered by completing an owed bus operation).
#[derive(Clone, Debug, Default)]
pub struct EscapeCensus {
    pub sites: BTreeMap<(u64, u32), (u64, u64)>,
    pub serviced: u64,
}

impl EscapeCensus {
    /// One word met at real `real`, at `step`.
    pub fn note(&mut self, real: u64, word: u32, step: u64) {
        let e = self.sites.entry((real, word)).or_insert((0, step));
        e.0 += 1;
    }

    /// `(real, word, count, first step)`, in first-step order (a tie in real, word order).
    pub fn rows(&self) -> Vec<(u64, u32, u64, u64)> {
        let mut v: Vec<_> = self.sites.iter().map(|(&(r, w), &(n, f))| (r, w, n, f)).collect();
        v.sort_by_key(|&(r, w, _, f)| (f, r, w));
        v
    }
}

/// `ea >> 52` of a direct-store effective address.
pub const DS_SEGMENT: u64 = 0x801;

/// Whether an access reads or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Read,
    Write,
}

/// One decoded direct-store load or store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsAccess {
    pub ea: u64,
    /// Bytes: 1, 2, 4 or 8.
    pub size: u32,
    pub dir: Dir,
    /// The target (load) or source (store) register.
    pub rt: usize,
}

/// The D-form majors the machine services: `(major, size, direction)`.
const D_FORMS: [(u32, u32, Dir); 6] = [
    (32, 4, Dir::Read),  // lwz
    (34, 1, Dir::Read),  // lbz
    (40, 2, Dir::Read),  // lhz
    (36, 4, Dir::Write), // stw
    (38, 1, Dir::Write), // stb
    (44, 2, Dir::Write), // sth
];

/// The X-form (major 31) extended opcodes the machine services.
const X_FORMS: [(u32, u32, Dir); 8] = [
    (21, 8, Dir::Read),   // ldx
    (23, 4, Dir::Read),   // lwzx
    (87, 1, Dir::Read),   // lbzx
    (279, 2, Dir::Read),  // lhzx
    (149, 8, Dir::Write), // stdx
    (151, 4, Dir::Write), // stwx
    (215, 1, Dir::Write), // stbx
    (407, 2, Dir::Write), // sthx
];

fn sext16(v: u32) -> u64 {
    (v as u16) as i16 as i64 as u64
}

/// Decode `word` as a load or store the machine services and compute its effective address
/// from `gpr` (`ra` = 0 reads as 0).  `None` for any other instruction, including the update
/// forms of `ld`/`std`.
pub fn decode(word: u32, gpr: &[u64; 32]) -> Option<DsAccess> {
    let major = word >> 26;
    let rt = ((word >> 21) & 0x1F) as usize;
    let ra = ((word >> 16) & 0x1F) as usize;
    let base = if ra != 0 { gpr[ra] } else { 0 };
    let (ea, size, dir) = if major == 31 {
        let xo = (word >> 1) & 0x3FF;
        let (_, size, dir) = *X_FORMS.iter().find(|(x, _, _)| *x == xo)?;
        let rb = ((word >> 11) & 0x1F) as usize;
        (gpr[rb].wrapping_add(base), size, dir)
    } else if major == 58 || major == 62 {
        if word & 3 != 0 {
            return None; // ldu / stdu / lwa: not serviced
        }
        let dir = if major == 58 { Dir::Read } else { Dir::Write };
        (base.wrapping_add(sext16(word & 0xFFFC)), 8, dir)
    } else {
        let (_, size, dir) = *D_FORMS.iter().find(|(m, _, _)| *m == major)?;
        (base.wrapping_add(sext16(word & 0xFFFF)), size, dir)
    };
    Some(DsAccess { ea, size, dir, rt })
}

/// What a ledger row records the access as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Read,
    Write,
    /// A read the machine refused: the run stops on it.
    ReadStopped,
}

impl RowKind {
    /// The ledger's spelling: `r`, `w`, `r-STOPPED`.
    pub fn as_str(&self) -> &'static str {
        match self {
            RowKind::Read => "r",
            RowKind::Write => "w",
            RowKind::ReadStopped => "r-STOPPED",
        }
    }
}

/// One serviced access: the real address of the instruction, the EA, the size, what it was,
/// the value (none for a refused read) and the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsRow {
    pub pc: u64,
    pub ea: u64,
    pub size: u32,
    pub kind: RowKind,
    pub value: Option<u64>,
    pub step: u64,
}

/// What the machine must do with a direct-store access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Not a form the machine services, or not a direct-store address: hand the trap back.
    NotServiced,
    /// The host declared that direct-store accesses fail: hand it back for the error interrupt.
    Fail(DsAccess),
    /// A read of an address nobody declared readable: hand it back; the run stops.
    Refused(DsAccess),
    /// Answered: write `value` into `access.rt` and step past the instruction.
    Read { access: DsAccess, value: u64 },
    /// Taken: hand `value` to the bus and step past the instruction.
    Write { access: DsAccess, value: u64 },
    /// A store to a clock register sets the machine's time of day to `value` (the bus
    /// controller's TOD register is writable: V4R3 sets its time of day there at IPL); step
    /// past it.
    ClockSet { access: DsAccess, value: u64 },
}

/// What a store at one of a bus register's ports does to the register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortOp {
    /// The register keeps only the bits the value sets.
    And,
    /// The register gains the bits the value sets.
    Or,
}

/// A store address that changes a register the service answers: `op` of the value into the
/// register at `register`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Port {
    pub register: u64,
    pub op: PortOp,
}

/// The direct-store service: its declaration, the values the guest wrote, and the ledger.
#[derive(Clone, Debug)]
pub struct DirectStore {
    /// Service direct-store accesses at all.  Off, every one is handed back.
    pub model: bool,
    /// Every access fails with the direct-store error interrupt.
    pub fail: bool,
    /// The addresses a read may be answered at (the last value written there, else 0).
    pub read_allow: BTreeSet<u64>,
    /// The addresses whose read answers the machine's time of day -- the bus controller's TOD
    /// register, the clock SPR 1022 answers in another form.  Declared each run, not saved.
    pub clock_registers: BTreeSet<u64>,
    /// Every store to a clock register: (step, the time of day before, the value).  Not saved.
    pub tod_sets: Vec<(u64, u64, u64)>,
    /// Addresses whose read answers a fixed value (the bus status word, valid; the stuck-fault
    /// test register, 0).  Declared each run, not saved.
    pub constants: BTreeMap<u64, u64>,
    /// Store addresses that are a register's AND or OR port (the bus status register's).
    /// Declared each run, not saved.
    pub ports: BTreeMap<u64, Port>,
    /// The last value written at each address, and a ported register's value.
    pub mem: BTreeMap<u64, u64>,
    pub log: Window<DsRow>,
}

impl Default for DirectStore {
    fn default() -> Self {
        DirectStore {
            model: false,
            fail: false,
            read_allow: BTreeSet::new(),
            clock_registers: BTreeSet::new(),
            tod_sets: Vec::new(),
            constants: BTreeMap::new(),
            ports: BTreeMap::new(),
            mem: BTreeMap::new(),
            log: Window::new(24, 8192),
        }
    }
}

impl DirectStore {
    /// The bus set `bits` in the register at `ea` (the bus status register on a bus time-out).
    pub fn set_bits(&mut self, ea: u64, bits: u64) {
        *self.mem.entry(ea).or_insert(0) |= bits;
    }

    /// Route the access `word` made, the instruction fetched from real `pc`, at `step`; `tod`
    /// is the machine's time of day now, the answer at a clock register.
    /// Ledgers what it answers; the caller performs the register write or the bus store.
    pub fn route(&mut self, word: u32, gpr: &[u64; 32], pc: u64, step: u64, tod: u64) -> Route {
        let Some(a) = decode(word, gpr) else { return Route::NotServiced };
        if a.ea >> 52 != DS_SEGMENT {
            return Route::NotServiced;
        }
        if self.fail {
            return Route::Fail(a);
        }
        let mask = if a.size >= 8 { u64::MAX } else { (1u64 << (a.size * 8)) - 1 };
        match a.dir {
            Dir::Read => {
                if self.clock_registers.contains(&a.ea) {
                    self.log.push(DsRow { pc, ea: a.ea, size: a.size, kind: RowKind::Read, value: Some(tod), step });
                    return Route::Read { access: a, value: tod };
                }
                if let Some(&value) = self.constants.get(&a.ea) {
                    self.log.push(DsRow { pc, ea: a.ea, size: a.size, kind: RowKind::Read, value: Some(value), step });
                    return Route::Read { access: a, value };
                }
                if !self.read_allow.contains(&a.ea) {
                    self.log.push(DsRow {
                        pc, ea: a.ea, size: a.size, kind: RowKind::ReadStopped, value: None, step,
                    });
                    return Route::Refused(a);
                }
                let value = self.mem.get(&a.ea).copied().unwrap_or(0);
                self.log.push(DsRow { pc, ea: a.ea, size: a.size, kind: RowKind::Read, value: Some(value), step });
                Route::Read { access: a, value }
            }
            Dir::Write => {
                let value = gpr[a.rt] & mask;
                if self.clock_registers.contains(&a.ea) {
                    self.log.push(DsRow { pc, ea: a.ea, size: a.size, kind: RowKind::Write, value: Some(value), step });
                    self.tod_sets.push((step, tod, value));
                    return Route::ClockSet { access: a, value };
                }
                self.mem.insert(a.ea, value);
                if let Some(port) = self.ports.get(&a.ea).copied() {
                    let r = self.mem.entry(port.register).or_insert(0);
                    *r = match port.op {
                        PortOp::And => *r & value,
                        PortOp::Or => *r | value,
                    };
                }
                self.log.push(DsRow { pc, ea: a.ea, size: a.size, kind: RowKind::Write, value: Some(value), step });
                Route::Write { access: a, value }
            }
        }
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(EscapeCensus { sites, serviced });
solstice_formats::state_enum!(RowKind { Read, Write, ReadStopped });
solstice_formats::state_struct!(DsRow { pc, ea, size, kind, value, step });
solstice_formats::state_struct!(DirectStore { model, fail, read_allow, mem, log } skip { clock_registers = Default::default(), tod_sets = Default::default(), constants = Default::default(), ports = Default::default() });

#[cfg(test)]
mod tests {
    use super::*;

    const DS: u64 = 0x8010_0000_0003_0000;

    fn gpr(ra: usize, v: u64) -> [u64; 32] {
        let mut g = [0u64; 32];
        g[ra] = v;
        g
    }

    /// `op rt, d(ra)`.
    fn d(major: u32, rt: u32, ra: u32, disp: u16) -> u32 {
        major << 26 | rt << 21 | ra << 16 | disp as u32
    }

    /// `op rt, ra, rb` (major 31, extended opcode `xo`).
    fn x(xo: u32, rt: u32, ra: u32, rb: u32) -> u32 {
        31 << 26 | rt << 21 | ra << 16 | rb << 11 | xo << 1
    }

    #[test]
    fn every_d_form_the_machine_services() {
        let g = gpr(4, DS);
        for (major, size, dir) in D_FORMS {
            let a = decode(d(major, 5, 4, 0x18), &g).expect("serviced");
            assert_eq!((a.ea, a.size, a.dir, a.rt), (DS + 0x18, size, dir, 5), "major {major}");
        }
    }

    #[test]
    fn a_negative_displacement_is_sign_extended() {
        let a = decode(d(36, 5, 4, 0xFFF8), &gpr(4, DS)).unwrap();
        assert_eq!(a.ea, DS - 8);
    }

    #[test]
    fn ra_zero_reads_as_zero_not_r0() {
        let mut g = [0u64; 32];
        g[0] = 0x1234;
        let a = decode(d(32, 5, 0, 0x40), &g).unwrap();
        assert_eq!(a.ea, 0x40, "ra = 0 is the literal 0, not r0");
    }

    #[test]
    fn ds_form_ld_std_but_not_their_update_forms() {
        let g = gpr(4, DS);
        let ld = decode(d(58, 5, 4, 0x10), &g).unwrap();
        assert_eq!((ld.ea, ld.size, ld.dir), (DS + 0x10, 8, Dir::Read));
        let std = decode(d(62, 5, 4, 0x10), &g).unwrap();
        assert_eq!((std.ea, std.size, std.dir), (DS + 0x10, 8, Dir::Write));
        assert_eq!(decode(d(58, 5, 4, 0x11), &g), None, "ldu");
        assert_eq!(decode(d(62, 5, 4, 0x11), &g), None, "stdu");
        assert_eq!(decode(d(58, 5, 4, 0x12), &g), None, "lwa");
    }

    #[test]
    fn every_x_form_the_machine_services() {
        let mut g = [0u64; 32];
        g[3] = DS;
        g[7] = 0x20;
        for (xo, size, dir) in X_FORMS {
            let a = decode(x(xo, 5, 3, 7), &g).expect("serviced");
            assert_eq!((a.ea, a.size, a.dir, a.rt), (DS + 0x20, size, dir, 5), "xo {xo}");
        }
        let a = decode(x(151, 5, 0, 3), &g).unwrap();
        assert_eq!(a.ea, DS, "X-form ra = 0 is the literal 0");
    }

    #[test]
    fn anything_else_is_not_serviced() {
        let g = gpr(4, DS);
        assert_eq!(decode(d(33, 5, 4, 0), &g), None, "lwzu");
        assert_eq!(decode(d(37, 5, 4, 0), &g), None, "stwu");
        assert_eq!(decode(x(183, 5, 4, 3), &g), None, "stwux");
        assert_eq!(decode(x(662, 5, 4, 3), &g), None, "stwbrx");
        assert_eq!(decode(0x4E80_0020, &g), None, "blr");
    }

    #[test]
    fn a_write_is_masked_to_its_size_ledgered_and_remembered() {
        let mut s = DirectStore { model: true, ..Default::default() };
        let mut g = gpr(4, DS);
        g[5] = 0x1122_3344_5566_7788;
        let r = s.route(d(36, 5, 4, 8), &g, 0x1000, 77, 0);
        let a = DsAccess { ea: DS + 8, size: 4, dir: Dir::Write, rt: 5 };
        assert_eq!(r, Route::Write { access: a, value: 0x5566_7788 });
        assert_eq!(s.mem[&(DS + 8)], 0x5566_7788);
        assert_eq!(
            s.log.rows,
            vec![DsRow { pc: 0x1000, ea: DS + 8, size: 4, kind: RowKind::Write, value: Some(0x5566_7788), step: 77 }]
        );
    }

    #[test]
    fn a_read_is_refused_unless_declared_and_then_answers_the_last_write() {
        let mut s = DirectStore { model: true, ..Default::default() };
        let mut g = gpr(4, DS);
        let r = s.route(d(32, 5, 4, 8), &g, 0x2000, 5, 0);
        assert!(matches!(r, Route::Refused(a) if a.ea == DS + 8));
        assert_eq!(s.log.rows[0].kind, RowKind::ReadStopped);
        assert_eq!(s.log.rows[0].value, None);
        s.read_allow.insert(DS + 8);
        assert!(matches!(s.route(d(32, 5, 4, 8), &g, 0x2000, 6, 0), Route::Read { value: 0, .. }));
        g[5] = 0xAB;
        s.route(d(38, 5, 4, 8), &g, 0x2004, 7, 0);
        assert!(matches!(s.route(d(32, 6, 4, 8), &g, 0x2008, 8, 0), Route::Read { value: 0xAB, .. }));
    }

    #[test]
    fn a_ported_register_reads_what_the_bus_set_and_its_ports_left() {
        // the Sbsr at +0x00, its AND port at +0x10, its OR port at +0x18; the bus status word,
        // a fixed value, at +0x08
        let mut s = DirectStore { model: true, ..Default::default() };
        s.read_allow.insert(DS);
        s.constants.insert(DS + 8, 0x1000_0000_0000_0000);
        s.ports.insert(DS + 0x10, Port { register: DS, op: PortOp::And });
        s.ports.insert(DS + 0x18, Port { register: DS, op: PortOp::Or });
        let mut g = gpr(4, DS);
        let read = |s: &mut DirectStore, g: &[u64; 32], off: u16| match s.route(d(58, 5, 4, off), g, 0x3000, 1, 0) {
            Route::Read { value, .. } => value,
            other => panic!("{other:?}"),
        };
        // the bus's time-out bit
        s.set_bits(DS, 0x0800_0000);
        assert_eq!(read(&mut s, &g, 0), 0x0800_0000);
        assert_eq!(read(&mut s, &g, 8), 0x1000_0000_0000_0000, "a fixed value");
        // the OR port sets a bit, the AND port clears the time-out, each still a store for the bus
        g[5] = 0x1;
        assert!(matches!(s.route(d(62, 5, 4, 0x18), &g, 0x3004, 2, 0), Route::Write { .. }));
        assert_eq!(read(&mut s, &g, 0), 0x0800_0001);
        g[5] = !0x0800_0000;
        assert!(matches!(s.route(d(62, 5, 4, 0x10), &g, 0x3008, 3, 0), Route::Write { .. }));
        assert_eq!(read(&mut s, &g, 0), 0x1);
    }

    #[test]
    fn the_fail_declaration_comes_before_the_read_refusal_and_ledgers_nothing() {
        let mut s = DirectStore { model: true, fail: true, ..Default::default() };
        let g = gpr(4, DS);
        assert!(matches!(s.route(d(32, 5, 4, 8), &g, 0, 0, 0), Route::Fail(a) if a.dir == Dir::Read));
        assert!(matches!(s.route(d(36, 5, 4, 8), &g, 0, 0, 0), Route::Fail(a) if a.dir == Dir::Write));
        assert!(s.log.rows.is_empty() && s.mem.is_empty());
    }

    #[test]
    fn an_address_outside_the_direct_store_segment_is_not_serviced() {
        let mut s = DirectStore { model: true, ..Default::default() };
        let g = gpr(4, 0x8000_0000_0000_1000);
        assert_eq!(s.route(d(36, 5, 4, 0), &g, 0, 0, 0), Route::NotServiced);
        assert!(s.log.rows.is_empty());
    }

    #[test]
    fn the_reserved_family_is_decoded_by_its_primary_opcode() {
        assert_eq!(escape_of(ESCAPE_HALT), Some(Escape::Halt));
        assert_eq!(escape_of(ESCAPE_IDLE), Some(Escape::Idle));
        assert_eq!(escape_of(ESCAPE_LOG), Some(Escape::Log));
        assert_eq!(escape_of(0xF000_0014), Some(Escape::Other), "a word of the family with no meaning");
        assert_eq!(escape_of(0xF3FF_FFFF), Some(Escape::Other), "the family's last word");
        assert_eq!(escape_of(0xEC00_0000), None, "opcode 59");
        assert_eq!(escape_of(0xF400_0000), None, "opcode 61");
        assert_eq!(escape_of(0x4E80_0020), None, "blr");
        assert!(Escape::Halt.handed_back() && Escape::Log.handed_back());
        assert!(!Escape::Idle.handed_back() && !Escape::Other.handed_back());
    }

    #[test]
    fn the_census_counts_by_site_and_keeps_the_first_step() {
        let mut c = EscapeCensus::default();
        c.note(0x420d90, ESCAPE_IDLE, 500);
        c.note(0x7a62cc, 0xF000_0014, 100);
        c.note(0x420d90, ESCAPE_IDLE, 900);
        assert_eq!(c.sites[&(0x420d90, ESCAPE_IDLE)], (2, 500));
        assert_eq!(c.rows(), vec![(0x7a62cc, 0xF000_0014, 1, 100), (0x420d90, ESCAPE_IDLE, 2, 500)]);
    }
}
