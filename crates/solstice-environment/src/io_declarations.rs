//! What the I/O hardware tells the processor about itself during IPL, delivered where the image
//! reads it.
//!
//! On hardware the bus and its IOPs present these facts to the system as it configures I/O;
//! here the environment delivers what the chassis topology declares, each fact into the
//! guest's own storage at the instruction that reads or stores it, found in the placed image
//! through the image profile (`solstice_media::profile`), which reads the register and field
//! each delivery uses off the reader's own code:
//!
//! * **the IOP's VPD entry** -- the count of bus units on the base bus and, for each, a 12-byte
//!   entry: valid (u32), DMA line length in bytes, bus priority, capability bits, a pad byte,
//!   and the CCIN (u32, four characters).  Delivered once, into the VPD area the reader's object
//!   points at (role `io_vpd.entry_read`: the object in the role's register, the area's pointer
//!   at the role's field offset), and only when the area is still empty.  A machine that declares
//!   no IOP does not arm the reader;
//! * **the I/O presence latch** -- that this partition's I/O has been set up.  One doubleword
//!   with two readers (roles `io_presence.gate_sba`, `io_presence.gate_spd`); delivered once, at
//!   whichever reader comes first, into the cell that reader loads (its pointer is in the role's
//!   register), and only when the cell still reads zero.  A machine that declares no I/O arms
//!   neither reader.
//!
//! These deliveries are the simulator environment's: the readers are in the code the image runs
//! under the simulator firmware, and under the hardware environment none is armed.
//!
//! Each delivery returns a [`Delivery`] record; a cell that does not translate, or already holds
//! a value the machine did not put there, is refused and said so, never overwritten.

use solstice_machine_ppcas::PowerPcMachine;
use std::collections::{BTreeMap, BTreeSet};

use solstice_machine_ppcas::machine::{Machine, Register};
use solstice_media::profile::ProfileError;
use solstice_media::site_rules::Site;

pub const PRESENCE_ROLES: [&str; 2] = ["io_presence.gate_sba", "io_presence.gate_spd"];
pub const VPD_ROLE: &str = "io_vpd.entry_read";

/// The IOP's entry in the I/O VPD, repeated for `units` bus units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IopVpdEntry {
    /// The CCIN as a u32 of four characters.
    pub ccin: u32,
    /// DMA line length in bytes.
    pub line_length: u32,
    pub bus_priority: u32,
    pub capability: u32,
    pub units: u32,
}

impl IopVpdEntry {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.units.to_be_bytes().to_vec();
        for _ in 0..self.units {
            out.extend_from_slice(&1u32.to_be_bytes());
            out.extend_from_slice(&[self.line_length as u8, self.bus_priority as u8, self.capability as u8, 0]);
            out.extend_from_slice(&self.ccin.to_be_bytes());
        }
        out
    }
}

/// Which fact a delivery carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    Presence,
    Vpd,
}

impl Fact {
    pub fn name(self) -> &'static str {
        match self {
            Fact::Presence => "presence",
            Fact::Vpd => "vpd",
        }
    }
}

/// One declaration delivered (or refused) at a site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub fact: Fact,
    /// The real address of the instruction.
    pub site: u64,
    pub register: u32,
    /// The register's value.
    pub pointer: u64,
    /// The real address written (or refused).
    pub cell: Option<u64>,
    /// What the cell held before.
    pub was: Option<u64>,
    /// What was delivered.
    pub value: u64,
    pub written: bool,
    /// Why nothing was written.
    pub refused: Option<String>,
    /// Why the cell could not be read or written.
    pub error: Option<String>,
}

/// The guest as a delivery sees it.
pub trait View {
    /// A general register.
    fn register(&self, n: u32) -> u64;
    /// The real address `ea` translates to, when it does.
    fn to_real(&mut self, ea: u64) -> Option<u64>;
    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String>;
    /// The machine's one host write.
    fn write_real(&mut self, real: u64, data: &[u8]) -> Result<(), String>;
}

/// The guest as the deliveries see it: the machine.
pub struct MachineView<'a>(pub &'a mut Machine);

impl View for MachineView<'_> {
    fn register(&self, n: u32) -> u64 {
        self.0.read(Register::Gpr(n as u8))
    }

    fn to_real(&mut self, ea: u64) -> Option<u64> {
        self.0.translate(ea, false)
    }

    fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
        self.0.read_real(real, n).map_err(|e| e.message)
    }

    fn write_real(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
        self.0.write_real(real, data, None).map(|_| ()).map_err(|e| e.message)
    }
}

fn dw(view: &dyn View, real: u64) -> Result<u64, String> {
    let b = view.read_real(real, 8)?;
    match <[u8; 8]>::try_from(b.as_slice()) {
        Ok(b) => Ok(u64::from_be_bytes(b)),
        Err(_) => Err(format!("a doubleword at real {real:#x} read as {} bytes", b.len())),
    }
}

/// How often the instruction at one site was its own code when crossed, and what the
/// crossings delivered or refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crossings {
    pub crossed: u64,
    pub delivered: u64,
    pub refused: u64,
}

/// The two facts, for one machine.
#[derive(Clone, Debug)]
pub struct IoDeclarations {
    /// The latch's value (`None`: no I/O declared, neither reader armed).
    pub presence: Option<u64>,
    /// The IOP's entry (`None`: no IOP declared).
    pub vpd: Option<IopVpdEntry>,
    /// site -> the register that holds the latch's pointer there.
    presence_sites: Vec<(u64, u32)>,
    /// The VPD reader's site, register and field (read only when an entry is declared).
    vpd_site: u64,
    vpd_register: u32,
    vpd_field: u64,
    pub presence_done: Option<Delivery>,
    pub vpd_done: Option<Delivery>,
    /// site -> its crossings in this run (the run's own: not saved).
    crossings: BTreeMap<u64, Crossings>,
}

impl IoDeclarations {
    /// `sites` is role -> the site derived from the placed image, with the register and field
    /// its rule read there.
    pub fn new(sites: &[(String, Site)], presence: Option<u64>, vpd: Option<IopVpdEntry>) -> Result<IoDeclarations, ProfileError> {
        let site = |role: &str| {
            sites
                .iter()
                .find(|(name, _)| name == role)
                .map(|(_, s)| s)
                .ok_or_else(|| ProfileError(format!("the role {role} was not derived from the placed image")))
        };
        let register = |role: &str| {
            site(role)?.register.ok_or_else(|| ProfileError(format!("the role {role}'s site names no register")))
        };
        let mut presence_sites = Vec::new();
        if presence.is_some() {
            for role in PRESENCE_ROLES {
                presence_sites.push((site(role)?.real, register(role)?));
            }
        }
        // the VPD reader, only when an entry is declared
        let (vpd_site, vpd_register, vpd_field) = match vpd {
            None => (0, 0, 0),
            Some(_) => {
                let field = site(VPD_ROLE)?.field.ok_or_else(|| ProfileError(format!("the role {VPD_ROLE}'s site names no field")))?;
                (site(VPD_ROLE)?.real, register(VPD_ROLE)?, field as u64)
            }
        };
        Ok(IoDeclarations {
            presence,
            vpd,
            presence_sites,
            vpd_site,
            vpd_register,
            vpd_field,
            presence_done: None,
            vpd_done: None,
            crossings: BTreeMap::new(),
        })
    }

    /// The VPD reader's site, when an entry is declared.
    fn vpd_reader(&self) -> Option<u64> {
        self.vpd.map(|_| self.vpd_site)
    }

    /// Every armed site.
    pub fn sites(&self) -> BTreeSet<u64> {
        self.presence_sites.iter().map(|(site, _)| *site).chain(self.vpd_reader()).collect()
    }

    /// The roles of the armed sites, with each site's real address and its crossings.
    pub fn crossings(&self) -> Vec<(&'static str, u64, Crossings)> {
        let presence = PRESENCE_ROLES.iter().zip(&self.presence_sites).map(|(role, (site, _))| (*role, *site));
        presence
            .chain(self.vpd_reader().map(|site| (VPD_ROLE, site)))
            .map(|(role, site)| (role, site, self.crossings.get(&site).copied().unwrap_or_default()))
            .collect()
    }

    /// The end-of-run lines: every armed site and its crossings.
    pub fn report_lines(&self) -> Vec<String> {
        let sites = self.crossings();
        let mut out = vec![format!("-- DECLARE: {} I/O site(s) armed", sites.len())];
        for (role, site, c) in sites {
            out.push(format!(
                "   {role:<34} real {site:#010x}: crossed x{}, delivered x{}, refused x{}",
                c.crossed, c.delivered, c.refused
            ));
        }
        out
    }

    /// A crossing of the site at `ra` (its own code): both deliveries tried there, counted.
    pub fn cross(&mut self, ra: u64, view: &mut dyn View) -> (Option<Delivery>, Result<Option<Delivery>, String>) {
        let presence = self.deliver_presence(ra, view);
        let vpd = self.deliver_vpd(ra, view);
        if self.sites().contains(&ra) {
            let c = self.crossings.entry(ra).or_default();
            c.crossed += 1;
            let delivered = presence.iter().chain(vpd.as_ref().ok().and_then(Option::as_ref));
            for d in delivered {
                if d.written {
                    c.delivered += 1;
                } else {
                    c.refused += 1;
                }
            }
            c.refused += u64::from(vpd.is_err());
        }
        (presence, vpd)
    }

    // -- the deliveries: each fires once, at its site ----------------------------------------

    /// The presence latch, at whichever of its readers `ra` is.
    pub fn deliver_presence(&mut self, ra: u64, view: &mut dyn View) -> Option<Delivery> {
        if self.presence_done.is_some() {
            return None;
        }
        let presence = self.presence?;
        let (_, reg) = *self.presence_sites.iter().find(|(site, _)| *site == ra)?;
        let pointer = view.register(reg);
        let mut d = Delivery {
            fact: Fact::Presence,
            site: ra,
            register: reg,
            pointer,
            cell: view.to_real(pointer),
            was: None,
            value: presence,
            written: false,
            refused: None,
            error: None,
        };
        // a cell at real zero is no cell: it is neither read nor written
        let outcome = match d.cell.filter(|cell| *cell != 0) {
            None => Ok(None),
            Some(cell) => dw(view, cell).map(Some),
        };
        match outcome {
            Err(e) => d.error = Some(e),
            Ok(was) => {
                d.was = was;
                match (d.cell, was) {
                    (Some(cell), Some(0)) => match view.write_real(cell, &presence.to_be_bytes()) {
                        Ok(()) => d.written = true,
                        Err(e) => d.error = Some(e),
                    },
                    _ => d.refused = Some("the cell does not translate or does not read 0".to_string()),
                }
            }
        }
        self.presence_done = Some(d.clone());
        Some(d)
    }

    /// The IOP's VPD entry, at its reader.  An area that cannot be read is the caller's failure,
    /// not a refusal.
    pub fn deliver_vpd(&mut self, ra: u64, view: &mut dyn View) -> Result<Option<Delivery>, String> {
        let Some(vpd) = self.vpd else { return Ok(None) };
        if self.vpd_done.is_some() || ra != self.vpd_site {
            return Ok(None);
        }
        let obj = view.register(self.vpd_register);
        let mut d = Delivery {
            fact: Fact::Vpd,
            site: ra,
            register: self.vpd_register,
            pointer: obj,
            cell: None,
            was: None,
            value: vpd.units as u64,
            written: false,
            refused: None,
            error: None,
        };
        self.vpd_done = Some(d.clone());
        let slot = view.to_real(obj.wrapping_add(self.vpd_field)).filter(|slot| *slot != 0);
        d.cell = match slot {
            Some(slot) => view.to_real(dw(view, slot)?),
            None => None,
        };
        let done = |decl: &mut IoDeclarations, d: Delivery| {
            decl.vpd_done = Some(d.clone());
            Ok(Some(d))
        };
        let Some(cell) = d.cell else {
            d.refused = Some("the area's pointer does not translate".to_string());
            return done(self, d);
        };
        let head = view.read_real(cell, 4)?;
        let was = match <[u8; 4]>::try_from(head.as_slice()) {
            Ok(b) => u32::from_be_bytes(b) as u64,
            Err(_) => return Err(format!("a word at real {cell:#x} read as {} bytes", head.len())),
        };
        d.was = Some(was);
        if was != 0 {
            d.refused = Some("the area already declares units".to_string());
            return done(self, d);
        }
        view.write_real(cell, &vpd.encode())?;
        d.written = true;
        done(self, d)
    }
}


// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(IopVpdEntry { ccin, line_length, bus_priority, capability, units });
solstice_formats::state_enum!(Fact { Presence, Vpd });
solstice_formats::state_struct!(Delivery { fact, site, register, pointer, cell, was, value, written, refused, error });
solstice_formats::state_struct!(IoDeclarations { presence, vpd, presence_sites, vpd_site, vpd_register, vpd_field, presence_done, vpd_done } skip { crossings = BTreeMap::new() });

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A guest of a few registers and some real storage, addressed as it is (EA = real) below
    /// 0x10000 and untranslated above.
    #[derive(Default)]
    struct Guest {
        registers: HashMap<u32, u64>,
        storage: HashMap<u64, u8>,
        writes: Vec<(u64, usize)>,
        unreadable: Option<u64>,
    }

    impl Guest {
        fn put(&mut self, real: u64, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                self.storage.insert(real + i as u64, *b);
            }
        }

        fn get(&self, real: u64, n: usize) -> Vec<u8> {
            (0..n as u64).map(|i| *self.storage.get(&(real + i)).unwrap_or(&0)).collect()
        }
    }

    impl View for Guest {
        fn register(&self, n: u32) -> u64 {
            *self.registers.get(&n).unwrap_or(&0)
        }

        fn to_real(&mut self, ea: u64) -> Option<u64> {
            (ea < 0x10000).then_some(ea)
        }

        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            if self.unreadable == Some(real) {
                return Err(format!("real {real:#x} is not in main store"));
            }
            Ok(self.get(real, n))
        }

        fn write_real(&mut self, real: u64, data: &[u8]) -> Result<(), String> {
            self.writes.push((real, data.len()));
            self.put(real, data);
            Ok(())
        }
    }

    const SBA: u64 = 0x100;
    const SPD: u64 = 0x200;
    const VPD: u64 = 0x300;

    /// The registers and the field the derived sites name.
    const SBA_REG: u32 = 30;
    const SPD_REG: u32 = 24;
    const VPD_REG: u32 = 3;
    const VPD_FIELD: i64 = 0x290;

    fn site(role: &str, real: u64, rule: &'static str, register: u32, field: Option<i64>) -> (String, Site) {
        (role.to_string(), Site { role: role.to_string(), real, rule, register: Some(register), field, ..Site::default() })
    }

    fn sites() -> Vec<(String, Site)> {
        vec![
            site(PRESENCE_ROLES[0], SBA, "null_tested_global", SBA_REG, None),
            site(PRESENCE_ROLES[1], SPD, "null_tested_global", SPD_REG, None),
            site(VPD_ROLE, VPD, "vpd_reader", VPD_REG, Some(VPD_FIELD)),
        ]
    }

    fn entry() -> IopVpdEntry {
        IopVpdEntry { ccin: u32::from_be_bytes(*b"6756"), line_length: 0x120, bus_priority: 2, capability: 0x1c1, units: 2 }
    }

    fn declarations() -> IoDeclarations {
        IoDeclarations::new(&sites(), Some(1), Some(entry())).unwrap()
    }

    /// The registers and the field the derived sites name.
    fn registers() -> (u32, u32, u32, u64) {
        (SBA_REG, SPD_REG, VPD_REG, VPD_FIELD as u64)
    }

    #[test]
    fn the_vpd_entry_is_a_count_and_twelve_bytes_a_unit() {
        assert_eq!(
            entry().encode(),
            [&[0, 0, 0, 2][..], &[0, 0, 0, 1, 0x20, 2, 0xc1, 0], b"6756", &[0, 0, 0, 1, 0x20, 2, 0xc1, 0], b"6756"].concat()
        );
        assert_eq!(IopVpdEntry { units: 0, ..entry() }.encode(), [0, 0, 0, 0]);
    }

    #[test]
    fn the_latch_is_delivered_once_at_whichever_reader_comes_first() {
        let (sba, spd, _, _) = registers();
        let mut io = declarations();
        assert_eq!(io.sites().into_iter().collect::<Vec<_>>(), [SBA, SPD, VPD]);
        let mut g = Guest::default();
        g.registers.insert(spd, 0x4000);
        g.registers.insert(sba, 0x5000);
        assert!(io.deliver_presence(0x999, &mut g).is_none(), "not a reader");
        let d = io.deliver_presence(SPD, &mut g).unwrap();
        assert_eq!((d.fact.name(), d.site, d.register, d.pointer, d.cell, d.was, d.value), ("presence", SPD, spd, 0x4000, Some(0x4000), Some(0), 1));
        assert!(d.written && d.refused.is_none() && d.error.is_none());
        assert_eq!(g.get(0x4000, 8), 1u64.to_be_bytes());
        assert!(io.deliver_presence(SBA, &mut g).is_none(), "the other reader finds it delivered");
        assert_eq!(g.writes, [(0x4000, 8)]);
    }

    #[test]
    fn a_cell_that_does_not_translate_or_is_not_zero_is_refused_never_overwritten() {
        let (sba, ..) = registers();
        for (pointer, held) in [(0x4000u64, Some(7u64)), (0x20000, None), (0, None)] {
            let mut io = declarations();
            let mut g = Guest::default();
            g.registers.insert(sba, pointer);
            if let Some(v) = held {
                g.put(pointer, &v.to_be_bytes());
            }
            let d = io.deliver_presence(SBA, &mut g).unwrap();
            assert_eq!(d.refused.as_deref(), Some("the cell does not translate or does not read 0"), "{pointer:#x}");
            assert!(!d.written && g.writes.is_empty());
            assert_eq!(d.was, held);
            assert!(io.deliver_presence(SBA, &mut g).is_none(), "refused once, not tried again");
        }
        // a cell that cannot be read is reported, not raised
        let mut io = declarations();
        let mut g = Guest { unreadable: Some(0x4000), ..Guest::default() };
        g.registers.insert(sba, 0x4000);
        let d = io.deliver_presence(SBA, &mut g).unwrap();
        assert_eq!(d.error.as_deref(), Some("real 0x4000 is not in main store"));
        assert!(!d.written && d.refused.is_none());
    }

    #[test]
    fn a_machine_that_declares_no_io_arms_neither_reader() {
        let mut io = IoDeclarations::new(&sites(), None, None).unwrap();
        assert!(io.sites().is_empty());
        assert_eq!(io.report_lines(), ["-- DECLARE: 0 I/O site(s) armed"]);
        let mut g = Guest::default();
        assert!(io.deliver_presence(SBA, &mut g).is_none());
        assert_eq!(io.deliver_vpd(VPD, &mut g), Ok(None));
        let missing = IoDeclarations::new(&sites()[..2], Some(1), Some(entry())).unwrap_err();
        assert!(missing.0.contains("io_vpd.entry_read was not derived"));
        let mut no_field = sites();
        no_field[2].1.field = None;
        assert!(IoDeclarations::new(&no_field, Some(1), Some(entry())).unwrap_err().0.contains("site names no field"));
        let missing = IoDeclarations::new(&sites()[2..], Some(1), Some(entry())).unwrap_err();
        assert!(missing.0.contains("io_presence.gate_sba was not derived"));
        let mut no_register = sites();
        no_register[0].1.register = None;
        assert!(IoDeclarations::new(&no_register, Some(1), None).unwrap_err().0.contains("io_presence.gate_sba's site names no register"));
        assert!(IoDeclarations::new(&no_register, None, None).is_ok(), "no I/O declared: the readers are not armed");
    }

    #[test]
    fn a_declared_iop_without_a_vpd_entry_needs_no_vpd_reader() {
        // the reader not derived, or derived without its field: neither is required
        let mut no_field = sites();
        no_field[2].1.field = None;
        for derived in [sites()[..2].to_vec(), no_field] {
            let mut io = IoDeclarations::new(&derived, Some(1), None).unwrap();
            assert_eq!(io.sites().into_iter().collect::<Vec<_>>(), [SBA, SPD]);
            let mut g = Guest::default();
            g.registers.insert(VPD_REG, 0x1000);
            let (presence, vpd) = io.cross(VPD, &mut g);
            assert!(presence.is_none() && vpd == Ok(None) && g.writes.is_empty());
            let roles: Vec<&str> = io.crossings().into_iter().map(|(role, _, _)| role).collect();
            assert_eq!(roles, PRESENCE_ROLES);
        }
        // an entry declared: the reader is armed
        let io = IoDeclarations::new(&sites(), None, Some(entry())).unwrap();
        assert_eq!(io.sites().into_iter().collect::<Vec<_>>(), [VPD]);
    }

    #[test]
    fn each_crossing_of_a_site_is_counted_with_what_it_delivered_or_refused() {
        let (sba, spd, reg, field) = registers();
        let mut io = declarations();
        let mut g = Guest::default();
        g.registers.insert(sba, 0x4000);
        g.registers.insert(spd, 0x4000);
        // the latch delivered at its first reader, then crossed again with nothing to deliver
        assert!(io.cross(SBA, &mut g).0.unwrap().written);
        assert!(io.cross(SBA, &mut g).0.is_none());
        assert!(io.cross(SPD, &mut g).0.is_none());
        // the VPD reader: a pointer that does not translate is refused
        g.registers.insert(reg, 0x8000u64.wrapping_sub(field));
        g.put(0x8000, &0x9_0000u64.to_be_bytes());
        let (_, vpd) = io.cross(VPD, &mut g);
        assert_eq!(vpd.unwrap().unwrap().refused.as_deref(), Some("the area's pointer does not translate"));
        // a crossing off every site is no site's
        let _ = io.cross(0x999, &mut g);
        let counted = |io: &IoDeclarations| {
            io.crossings().into_iter().map(|(_, site, c)| (site, c.crossed, c.delivered, c.refused)).collect::<Vec<_>>()
        };
        assert_eq!(counted(&io), [(SBA, 2, 1, 0), (SPD, 1, 0, 0), (VPD, 1, 0, 1)]);
        assert_eq!(
            io.report_lines(),
            [
                "-- DECLARE: 3 I/O site(s) armed",
                "   io_presence.gate_sba               real 0x00000100: crossed x2, delivered x1, refused x0",
                "   io_presence.gate_spd               real 0x00000200: crossed x1, delivered x0, refused x0",
                "   io_vpd.entry_read                  real 0x00000300: crossed x1, delivered x0, refused x1",
            ]
        );
        // storage the VPD reader cannot read is counted as refused
        let mut io = declarations();
        g.unreadable = Some(0x8000);
        assert!(io.cross(VPD, &mut g).1.is_err());
        assert_eq!(counted(&io)[2], (VPD, 1, 0, 1));
        // a cell the latch cannot read is refused, and a delivered VPD entry counted
        let mut io = declarations();
        g.unreadable = Some(0x4000);
        g.put(0x8000, &0x6000u64.to_be_bytes());
        assert!(io.cross(SPD, &mut g).0.unwrap().error.is_some());
        g.unreadable = None;
        assert!(io.cross(VPD, &mut g).1.unwrap().unwrap().written);
        assert_eq!(counted(&io), [(SBA, 0, 0, 0), (SPD, 1, 0, 1), (VPD, 1, 1, 0)]);
    }

    #[test]
    fn the_crossings_are_the_runs_own_and_the_saved_declarations_keep_their_shape() {
        use solstice_formats::state::{Reader, State, Writer};
        let mut io = declarations();
        let mut g = Guest::default();
        let _ = io.cross(SBA, &mut g);
        let mut w = Writer::default();
        io.put(&mut w);
        let bytes = w.into_bytes();
        let back = IoDeclarations::get(&mut Reader::new(&bytes, "IO")).unwrap();
        assert_eq!((back.sites(), back.presence_done.clone()), (io.sites(), io.presence_done.clone()));
        assert!(back.crossings().iter().all(|(_, _, c)| *c == Crossings::default()));
        let mut w = Writer::default();
        back.put(&mut w);
        assert_eq!(w.into_bytes(), bytes, "saved again as read");
    }

    #[test]
    fn the_vpd_entry_goes_into_the_area_the_readers_object_points_at() {
        let (_, _, reg, field) = registers();
        let mut io = declarations();
        let mut g = Guest::default();
        // the object at 0x1000 carries, at the role's field, the pointer to the area at 0x6000;
        // the field is past this guest's translated range for the shipped table, so place the
        // object where object + field translates
        let obj = 0x8000u64.wrapping_sub(field);
        g.registers.insert(reg, obj);
        g.put(0x8000, &0x6000u64.to_be_bytes());
        assert_eq!(io.deliver_vpd(0x999, &mut g), Ok(None));
        let d = io.deliver_vpd(VPD, &mut g).unwrap().unwrap();
        assert_eq!((d.fact, d.pointer, d.cell, d.was, d.value, d.written), (Fact::Vpd, obj, Some(0x6000), Some(0), 2, true));
        assert_eq!(g.get(0x6000, 28), entry().encode());
        assert_eq!(io.deliver_vpd(VPD, &mut g), Ok(None), "once");
        assert_eq!(io.vpd_done.as_ref().map(|d| d.written), Some(true));

        // an area that already declares units is left as it is
        let mut io = declarations();
        g.writes.clear();
        let d = io.deliver_vpd(VPD, &mut g).unwrap().unwrap();
        assert_eq!((d.was, d.refused.as_deref(), d.written), (Some(2), Some("the area already declares units"), false));
        assert!(g.writes.is_empty());

        // a pointer that does not translate
        let mut io = declarations();
        g.put(0x8000, &0x9_0000u64.to_be_bytes());
        let d = io.deliver_vpd(VPD, &mut g).unwrap().unwrap();
        assert_eq!((d.cell, d.refused.as_deref()), (None, Some("the area's pointer does not translate")));

        // storage that cannot be read is the caller's failure
        let mut io = declarations();
        g.unreadable = Some(0x8000);
        assert_eq!(io.deliver_vpd(VPD, &mut g), Err("real 0x8000 is not in main store".to_string()));
    }
}
