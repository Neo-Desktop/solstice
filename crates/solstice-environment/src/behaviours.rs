//! The behaviours the machine supplies because the image runs in its simulator-firmware
//! environment mode.
//!
//! The image reads an environment-mode byte from the boot control block at IPL.  Mode 0 says
//! the image is running under its simulator firmware, and in that mode the image leaves to the
//! environment some services that hardware would perform itself: the service processor's
//! message path and DMA window are method calls on an interface object the environment
//! implements, the service tools' log is not built, the static directory's microcode gate
//! asks the environment whether it has laid the licensed internal code onto the load source
//! already, and the main-store heap keeps the simulator firmware's own area out of the heap
//! (after asserting that the loaded objects end below it).  This module names each behaviour, where in the placed image it is answered (a role
//! of the image profile), and what it stands in for; the answers themselves need the whole
//! machine and are [`crate::Environment`]'s.

use std::collections::BTreeMap;

use solstice_media::profile::Resolver;
use solstice_media::site_rules::Site;

use crate::io_declarations::View;

/// The environment-mode byte that says the image runs under its simulator firmware.
pub const SIMULATOR_FIRMWARE_MODE: u8 = 0;

/// One behaviour of the set: the roles it is answered at, and what it stands in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Behaviour {
    pub key: &'static str,
    pub title: &'static str,
    pub roles: &'static [&'static str],
    pub stands_in_for: &'static str,
    /// Answered inside the processor, not at a site.
    pub by_processor: bool,
    /// Its sites are in the code the link loader pages in, not in a placed object: derived on
    /// the installed load source and answered by declared patches.
    pub linked: bool,
}

pub const BEHAVIOURS: [Behaviour; 8] = [
    Behaviour {
        key: "sp-messages",
        title: "service-processor message path",
        roles: &["sp.mailbox.send", "sp.mailbox.send_resident", "sp.mailbox.ack_sync", "sp.mailbox.ack_async", "sp.pure_virtual"],
        stands_in_for: "the service processor's message path over the bus: each method of the guest's interface object \
                        is answered by the service processor at its entry and returns to the caller; the \
                        abstract-method trap is the control that nothing went around them",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "sp-dma",
        title: "service-processor DMA window",
        roles: &["sp.dma_to_sp"],
        stands_in_for: "the service processor's DMA window: a transfer into its storage is taken by the service \
                        processor and returns to the caller",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "service-log",
        title: "service-tools log accommodation",
        roles: &["sp.service_log_add"],
        stands_in_for: "the service tools' log object, which the image does not build in this mode: an append to the \
                        absent log returns to the caller",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "sp-interface",
        title: "service-processor interface object",
        roles: &["sp.interface_init"],
        stands_in_for: "the implementation of the service-processor interface the image leaves to the environment \
                        when no bus unit is named: the object is given the abstract base's method table, and the \
                        methods are answered at their entries",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "static-directory",
        title: "static-directory microcode gate",
        roles: &["storage.static_directory_gate"],
        stands_in_for: "a load source the environment has already laid the licensed internal code onto: on a D-mode \
                        IPL the gate is answered as the hardware mode answers it, so the static directory's microcode \
                        section is built empty",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "heap-check",
        title: "simulator-mode heap check",
        roles: &["storage.heap_simulator_check"],
        stands_in_for: "the simulator firmware's own area in main store, which the main-store heap keeps out of the \
                        heap in this mode after asserting that the load table's third object ends below it: for a \
                        copy whose object does not (the guest's own check would trap), at the heap's test of the \
                        environment mode the register tested is given the hardware mode's answer, and the heap \
                        neither asserts nor keeps the area out.  A copy that passes the check is not answered: the \
                        guest runs it as it is.  Every other reader of the mode still sees 0",
        by_processor: false,
        linked: false,
    },
    Behaviour {
        key: "ide-console",
        title: "service tools' console choice",
        roles: &["ide.console_choice"],
        stands_in_for: "the simulator's console, which the service tools build in this mode and whose display calls go \
                        through an import the image leaves unbound: at the tools' test of the environment mode the \
                        register tested is given the hardware mode's answer, so they take the console the hardware \
                        resource table names (the twinax display on the workstation controller).  Every other reader \
                        of the mode still sees 0",
        by_processor: false,
        linked: true,
    },
    Behaviour {
        key: "reserved-opcode",
        title: "reserved-opcode service",
        roles: &["processor.reserved_opcode"],
        stands_in_for: "the environment's request channel: the processor answers each word of the reserved primary \
                        opcode (an idle request, a log record, a halt)",
        by_processor: true,
        linked: false,
    },
];

/// The behaviour a role belongs to.
pub fn behaviour_of(role: &str) -> Option<&'static Behaviour> {
    BEHAVIOURS.iter().find(|b| b.roles.contains(&role))
}

/// The set, for one machine.  `mode` is the environment-mode byte the machine presents.
#[derive(Clone, Debug)]
pub struct EnvironmentBehaviours {
    pub mode: u8,
    pub armed: bool,
    /// role -> real, armed or not.
    pub sites: BTreeMap<String, u64>,
    /// behaviour key -> sites reached.
    pub reached: BTreeMap<&'static str, u64>,
    /// real -> (behaviour, role) at every armed site.
    at: BTreeMap<u64, (&'static Behaviour, String)>,
    /// role -> why a site found in the placed image is not armed (it needs no answer in this
    /// copy).
    pub unarmed: BTreeMap<String, String>,
    /// linked role -> the effective addresses its declared patches are at.
    pub linked: BTreeMap<String, Vec<u64>>,
    /// linked role -> why it is not armed.
    pub linked_unarmed: BTreeMap<String, String>,
}

impl EnvironmentBehaviours {
    pub fn new(mode: u8) -> EnvironmentBehaviours {
        EnvironmentBehaviours {
            mode,
            armed: mode == SIMULATOR_FIRMWARE_MODE,
            sites: BTreeMap::new(),
            reached: BTreeMap::new(),
            at: BTreeMap::new(),
            unarmed: BTreeMap::new(),
            linked: BTreeMap::new(),
            linked_unarmed: BTreeMap::new(),
        }
    }

    /// Arm every behaviour's sites: `sites` role -> real (derived from the placed image),
    /// `unarmed` role -> why a site found there is not armed (it needs no answer in this copy).
    /// In any mode but 0 the sites are recorded and nothing is armed.
    pub fn arm(&mut self, sites: &[(String, u64)], unarmed: &[(String, String)]) -> Result<(), String> {
        self.at.clear();
        self.unarmed = unarmed.iter().cloned().collect();
        for b in &BEHAVIOURS {
            if b.by_processor || b.linked {
                continue;
            }
            for role in b.roles {
                let Some((_, real)) = sites.iter().find(|(name, _)| name == role) else {
                    // a role not derived in this copy, with why it is not armed
                    if self.unarmed.contains_key(*role) {
                        continue;
                    }
                    return Err(format!("behaviour {}: no site resolved for {role}", b.key));
                };
                self.sites.insert(role.to_string(), *real);
                if self.armed && !self.unarmed.contains_key(*role) {
                    self.at.insert(*real, (b, role.to_string()));
                }
            }
        }
        Ok(())
    }

    /// The roles whose sites are in the code the link loader pages in: the caller derives them
    /// on the installed load source and arms them as declared patches, in mode 0 only.
    pub fn linked_roles(&self) -> Vec<&'static str> {
        BEHAVIOURS.iter().filter(|b| b.linked).flat_map(|b| b.roles.iter().copied()).collect()
    }

    /// Record a linked role: the effective addresses its declared patches are at.
    pub fn arm_linked(&mut self, role: &str, eas: &[u64]) {
        self.linked_unarmed.remove(role);
        self.linked.insert(role.to_string(), eas.to_vec());
    }

    /// Record a linked role as not armed, and why.
    pub fn unarm_linked(&mut self, role: &str, why: &str) {
        self.linked.remove(role);
        self.linked_unarmed.insert(role.to_string(), why.to_string());
    }

    /// (placed real, label) of every armed site; the processor arms each at its effective
    /// addresses (`crate::sites`).
    pub fn hot_sites(&self) -> Vec<(u64, String)> {
        self.at.iter().map(|(real, (b, _))| (*real, format!("the environment set: {}", b.title))).collect()
    }

    /// The role armed at `real`, counted against its behaviour.
    pub fn reach(&mut self, real: u64) -> Option<String> {
        let (b, role) = self.at.get(&real)?;
        *self.reached.entry(b.key).or_insert(0) += 1;
        Some(role.clone())
    }

    pub fn role_at(&self, real: u64) -> Option<&str> {
        self.at.get(&real).map(|(_, role)| role.as_str())
    }

    /// The set on one line of the configuration banner.
    pub fn banner_line(&self) -> String {
        if !self.armed {
            return format!(
                "environment: mode {:#04x} -- the simulator-firmware behaviours are NOT armed (they are supplied in \
                 mode {SIMULATOR_FIRMWARE_MODE} only; the processor's reserved-opcode service is its own and answers \
                 in every mode)",
                self.mode
            );
        }
        let mut armed = 0;
        let parts: Vec<String> = BEHAVIOURS
            .iter()
            .map(|b| {
                if b.by_processor {
                    armed += 1;
                    return format!("{} (the processor's)", b.title);
                }
                if b.linked {
                    let n: usize = b.roles.iter().map(|r| self.linked.get(*r).map_or(0, Vec::len)).sum();
                    if n > 0 {
                        armed += 1;
                        return format!("{} ({n} declared patch{})", b.title, if n == 1 { "" } else { "es" });
                    }
                    let why = self.why_unarmed(b);
                    return format!("{} (not armed{})", b.title, if why.is_empty() { String::new() } else { format!(": {why}") });
                }
                let n = self.at.values().filter(|(bb, _)| std::ptr::eq(*bb, b)).count();
                if n > 0 {
                    armed += 1;
                    return format!("{} ({n} site{})", b.title, if n == 1 { "" } else { "s" });
                }
                let why = self.why_unarmed(b);
                format!("{} (not armed{})", b.title, if why.is_empty() { String::new() } else { format!(": {why}") })
            })
            .collect();
        format!(
            "environment: mode {:#04x} (simulator firmware) -- {armed} of {} behaviours armed: {}",
            self.mode,
            BEHAVIOURS.len(),
            parts.join("; ")
        )
    }

    /// Why the behaviour's sites are not armed, joined; empty when none says.
    fn why_unarmed(&self, b: &Behaviour) -> String {
        b.roles
            .iter()
            .filter_map(|r| self.unarmed.get(*r).or_else(|| self.linked_unarmed.get(*r)).cloned())
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// The end-of-run ledger: each behaviour, its sites and how often it was reached.
    /// `processor_answered` is the count of reserved-opcode words the processor answered.
    pub fn report_lines(&self, processor_answered: u64) -> Vec<String> {
        let mut out = vec![format!(
            "-- ENVIRONMENT MODE {:#04x}: the behaviours the machine supplies in the simulator-firmware mode ({})",
            self.mode,
            if self.armed { "ARMED" } else { "not armed" }
        )];
        for b in &BEHAVIOURS {
            if b.by_processor {
                out.push(format!("   {:<36} answered by the processor x{processor_answered}", b.title));
                continue;
            }
            if b.linked {
                for r in b.roles {
                    match (self.linked_unarmed.get(*r), self.linked.get(*r)) {
                        (Some(why), _) => out.push(format!("   {:<36} not armed: {why}", b.title)),
                        (None, Some(eas)) if !eas.is_empty() => {
                            let shown: Vec<String> = eas.iter().map(|ea| format!("{ea:#x}")).collect();
                            out.push(format!(
                                "   {:<36} declared patch(es) at EA {} (applied: the patch ledger)",
                                b.title,
                                shown.join(", ")
                            ));
                        }
                        _ => out.push(format!("   {:<36} not armed", b.title)),
                    }
                }
                continue;
            }
            let where_: Vec<String> =
                b.roles.iter().filter_map(|r| self.sites.get(*r).map(|real| format!("{r} {real:#x}"))).collect();
            let why = self.why_unarmed(b);
            if !why.is_empty() {
                out.push(format!("   {:<36} not armed: {why} (site {})", b.title, where_.join(", ")));
                continue;
            }
            out.push(format!(
                "   {:<36} reached x{:<8} at {}",
                b.title,
                self.reached.get(b.key).copied().unwrap_or(0),
                if where_.is_empty() { "(no site)".to_string() } else { where_.join(", ") }
            ));
        }
        out
    }
}

/// The signed displacement of a DS-form `ld`/`std`.
pub fn ds_displacement(w: u32) -> i64 {
    let d = (w & 0xFFFC) as i64;
    if d & 0x8000 != 0 {
        d - 0x10000
    } else {
        d
    }
}

const M64: u64 = 0xFFFF_FFFF_FFFF_FFFF;

/// The table-of-contents value a `lis r2,IMM` sets, scanning back from `near`; `None` if none
/// is found within 32 instructions.
pub fn toc_of(read: &dyn Fn(u64, usize) -> Option<Vec<u8>>, near: u64) -> Option<u64> {
    let mut a = near & !3;
    for _ in 0..32 {
        let b = read(a, 4)?;
        let w = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        if (w >> 26) == 15 && ((w >> 21) & 0x1F) == 2 {
            return Some((0xFFFF_FFFF_0000_0000 | ((w & 0xFFFF) as u64) << 16) & M64);
        }
        a = a.wrapping_sub(4);
    }
    None
}

/// The interface object's method table: this many slots, after a zero first doubleword.
pub const INTERFACE_SLOTS: usize = 5;
/// The farthest apart the two concrete method tables may be for the abstract base's to be
/// looked for between them.
pub const INTERFACE_TABLE_SPAN: u64 = 0x4000;

/// The service-processor interface object the image leaves to the environment when no bus unit
/// is named: at the site where the image would call its constructor, the machine gives the
/// object the abstract base's method table and steps past the call.
///
/// The object's table-of-contents slot and the two concrete method tables' slots are derived
/// from the placed image's own code at placement ([`InterfaceObject::derive`]); their values
/// are read when the site is reached.  The abstract base's table is the one table between the
/// two concrete ones whose first doubleword is zero and whose [`INTERFACE_SLOTS`] slots are
/// identical and non-zero (every one the abstract-method trap); none, or more than one, stops
/// the run.
#[derive(Clone, Debug, Default)]
pub struct InterfaceObject {
    pub object_slot: Option<u64>,
    pub table_slots: Option<(u64, u64)>,
    pub supplied: u64,
    pub first: Option<u64>,
    pub table: Option<u64>,
    pub object: Option<u64>,
}

impl InterfaceObject {
    /// Find the operands in the placed image: the global the site's guard tests (its
    /// table-of-contents slot, derived with the site) is the object's slot; each concrete
    /// constructor's `ld rX,DS(r2)` -> `std rX,0(rY)` names a method table's slot.
    pub fn derive(&mut self, site: &Site, resolver: &mut Resolver<'_>) -> Result<(u64, (u64, u64)), String> {
        let read = |real: u64, n: usize| resolver.read(real, n);
        let toc = toc_of(&read, site.real);
        let (Some(slot), Some(toc)) = (site.toc_slot, toc) else {
            return Err(format!(
                "the interface object's site {:#x} has no table-of-contents slot or no TOC load ahead of it: its slot \
                 cannot be derived",
                site.real
            ));
        };
        let object_slot = toc.wrapping_add(slot as u64) & 0xFF_FFFF;
        let mut slots = Vec::new();
        for role in ["sp.interface_ctor.spd", "sp.interface_ctor.lp"] {
            let (lo, hi) = resolver.sole_function(role).map_err(|e| e.0)?;
            let read = |real: u64, n: usize| resolver.read(real, n);
            let ctoc = toc_of(&read, lo + 0x40);
            let mut loaded: BTreeMap<u32, u64> = BTreeMap::new();
            let mut found = None;
            let mut a = lo;
            while a < hi {
                let Some(b) = read(a, 4) else { break };
                let v = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                if (v >> 26) == 58 && ((v >> 16) & 0x1F) == 2 && v & 3 == 0 {
                    if let Some(ctoc) = ctoc {
                        loaded.insert((v >> 21) & 0x1F, ctoc.wrapping_add(ds_displacement(v) as u64) & 0xFF_FFFF);
                    }
                } else if (v >> 26) == 62 && v & 3 == 0 && ds_displacement(v) == 0 {
                    if let Some(got) = loaded.get(&((v >> 21) & 0x1F)) {
                        found = Some(*got);
                        break;
                    }
                }
                a += 4;
            }
            match found {
                Some(slot) => slots.push(slot),
                None => return Err(format!("no method-table install found in role {role}")),
            }
        }
        self.object_slot = Some(object_slot);
        self.table_slots = Some((slots[0], slots[1]));
        Ok((object_slot, (slots[0], slots[1])))
    }
}

/// Every method table strictly between the concrete tables `v1` and `v2` (effective addresses)
/// that reads as the abstract base's: a zero first doubleword, then [`INTERFACE_SLOTS`]
/// identical non-zero slots.  Tables farther apart than [`INTERFACE_TABLE_SPAN`], or that do
/// not translate, give none.
pub fn abstract_tables(
    to_real: &dyn Fn(u64) -> Option<u64>, read: &dyn Fn(u64, usize) -> Option<Vec<u8>>, v1: u64, v2: u64,
) -> Vec<u64> {
    let (lo, hi) = if v1 & 0xFF_FFFF <= v2 & 0xFF_FFFF { (v1, v2) } else { (v2, v1) };
    let (Some(rlo), Some(rhi)) = (to_real(lo), to_real(hi)) else { return Vec::new() };
    if !(rhi > rlo && rhi - rlo <= INTERFACE_TABLE_SPAN) {
        return Vec::new();
    }
    let Some(data) = read(rlo, (rhi - rlo) as usize) else { return Vec::new() };
    let dws: Vec<u64> = data.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap_or([0; 8]))).collect();
    let n = dws.len();
    let mut found = Vec::new();
    for i in 1..n.saturating_sub(INTERFACE_SLOTS) {
        let slots = &dws[i + 1..i + 1 + INTERFACE_SLOTS];
        if dws[i] == 0 && slots[0] != 0 && slots.iter().all(|s| *s == slots[0]) {
            found.push(lo.wrapping_add(8 * i as u64));
        }
    }
    found
}

/// Every link of the IPL-type chain the system reads at the static-directory gate, followed the
/// way its own code follows it: the table-of-contents slot holds the ADDRESS of the global
/// IPL-parameters pointer; that pointer names the object; its byte at the type's offset, low two
/// bits, is the type.  A link that does not follow leaves the rest `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IplTypeChain {
    pub slot: Option<u64>,
    pub gptr: Option<u64>,
    pub greal: Option<u64>,
    pub parms: Option<u64>,
    pub preal: Option<u64>,
    pub raw: Option<u8>,
    pub ipl: Option<u8>,
}

impl IplTypeChain {
    /// The first link that does not translate or read: the slot, the global pointer or the IPL
    /// parameters.
    pub fn broken(&self) -> &'static str {
        if self.slot.is_none() || self.gptr.is_none() {
            "slot"
        } else if self.greal.is_none() || self.parms.is_none() {
            "global pointer"
        } else {
            "IPL parameters"
        }
    }
}

pub fn ipl_type_chain(view: &mut dyn View, r2: u64, toc_slot: i64, type_byte: u64) -> IplTypeChain {
    let mut out = IplTypeChain::default();
    let Some(slot) = view.to_real(r2.wrapping_add(toc_slot as u64) & M64) else { return out };
    out.slot = Some(slot);
    let Some(gptr) = read_dw(view, slot) else { return out };
    out.gptr = Some(gptr);
    let Some(greal) = view.to_real(gptr) else { return out };
    out.greal = Some(greal);
    let Some(parms) = read_dw(view, greal) else { return out };
    out.parms = Some(parms);
    let Some(preal) = view.to_real(parms) else { return out };
    out.preal = Some(preal);
    let Some(raw) = view.read_real(preal + type_byte, 1).ok().and_then(|b| b.first().copied()) else { return out };
    out.raw = Some(raw);
    out.ipl = Some(raw & 3);
    out
}

fn read_dw(view: &dyn View, real: u64) -> Option<u64> {
    view.read_real(real, 8).ok().and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok()).map(u64::from_be_bytes)
}

/// One visit to the static-directory gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateVisit {
    pub step: u64,
    pub env: u8,
    pub ipl: Option<u8>,
    pub did: String,
}

/// The static directory's microcode-section gate.  In the simulator-firmware mode the image
/// reads the environment-mode byte here to ask whether the environment has already laid the
/// licensed internal code onto the load source; on a D-mode IPL the machine presents the answer
/// the hardware mode gives (1, in the one register the test reads), so the section is built
/// empty.  Every other reader of the byte still sees 0.
///
/// The gate is as derived from the placed image ([`solstice_media::site_rules`]): the register
/// the test reads, the register naming the fixed area, the IPL parameters' table-of-contents
/// slot and the instructions matched.  The instructions must still be those and the pointer
/// register must name the fixed area, or the run stops.  The IPL type is read through the
/// system's own chain from the derived slot and checked against the machine's declaration; a
/// chain that does not follow when the answer depends on it stops the run (the slot is derived
/// per copy, so a chain that does not follow means the derivation is wrong for this copy).
#[derive(Clone, Debug, Default)]
pub struct StaticDirectoryGate {
    pub present: bool,
    pub site: u64,
    /// The first address of the instructions the rule matched, and their words.
    pub span: (u64, Vec<u32>),
    pub register: u32,
    pub pointer_register: u32,
    pub toc_slot: i64,
    /// The IPL type's byte in the IPL parameters.
    pub type_byte: u64,
    /// The fixed area the pointer register must name (real).
    pub fixed_area: u64,
    pub visits: Vec<GateVisit>,
    pub presented: u64,
}

impl StaticDirectoryGate {
    /// The gate at the derived `site`, reading the IPL type at `type_byte`, its pointer register
    /// naming `fixed_area`.
    pub fn new(site: &Site, type_byte: u64, fixed_area: u64) -> Result<StaticDirectoryGate, String> {
        let need = |v: Option<u32>, what: &str| v.ok_or_else(|| format!("the static-directory gate's site names no {what}"));
        Ok(StaticDirectoryGate {
            present: true,
            site: site.real,
            span: site.span.clone(),
            register: need(site.register, "register")?,
            pointer_register: need(site.pointer_register, "pointer register")?,
            toc_slot: site.toc_slot.ok_or("the static-directory gate's site names no table-of-contents slot")?,
            type_byte,
            fixed_area,
            visits: Vec::new(),
            presented: 0,
        })
    }
}

/// A test of the environment-mode byte answered as the hardware mode answers it: when the site
/// is reached, the register the test reads is given the value the rule read off the code (the
/// one under which the hardware mode's branch is taken), and the test runs on.  Every other
/// reader of the byte still sees 0.
///
/// The site is as derived from the placed image; its instructions must still be the ones
/// matched, or the run stops.  `title` names the behaviour in the trace.
#[derive(Clone, Debug, Default)]
pub struct HardwareModeAnswer {
    pub site: u64,
    pub span: (u64, Vec<u32>),
    pub register: u32,
    pub value: u64,
    pub title: String,
    pub presented: u64,
}

impl HardwareModeAnswer {
    pub fn new(site: &Site, title: &str) -> Result<HardwareModeAnswer, String> {
        let (Some(register), Some(value)) = (site.register, site.value) else {
            return Err(format!("the {title}'s site at {:#x} names no register or no value", site.real));
        };
        Ok(HardwareModeAnswer { site: site.real, span: site.span.clone(), register, value, title: title.to_string(), presented: 0 })
    }
}

/// The value a simulator-mode check holds to its limit, read the way the guest's own code reads
/// it from the placed image: the table-of-contents slot (`site.toc` + `site.toc_slot`) holds the
/// global's address, and the word at `site.field` past it, sign-extended, is the value.
/// `real_of_ea` is an effective address of the placed image as a real address.  `Err` says
/// which link does not translate or read.
pub fn checked_value(
    site: &Site, real_of_ea: &dyn Fn(u64) -> Option<u64>, read: &dyn Fn(u64, usize) -> Option<Vec<u8>>,
) -> Result<u64, String> {
    let (Some(toc), Some(slot), Some(field)) = (site.toc, site.toc_slot, site.field) else {
        return Err("the site names no table of contents, slot or field".to_string());
    };
    let at = toc.wrapping_add(slot as u64) & M64;
    let Some(slot_real) = real_of_ea(at) else {
        return Err(format!("the table-of-contents slot {at:#x} does not translate"));
    };
    let Some(ptr) = read(slot_real, 8).and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok()).map(u64::from_be_bytes) else {
        return Err(format!("the table-of-contents slot {at:#x} (real {slot_real:#x}) does not read"));
    };
    let ea = ptr.wrapping_add(field as u64) & M64;
    let Some(real) = real_of_ea(ea) else {
        return Err(format!("the global's address {ptr:#x} (slot real {slot_real:#x}) does not translate"));
    };
    match read(real, 4).and_then(|b| <[u8; 4]>::try_from(b.as_slice()).ok()) {
        Some(b) => Ok(i32::from_be_bytes(b) as i64 as u64),
        None => Err(format!("the value at {ea:#x} (real {real:#x}) does not read")),
    }
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_struct!(InterfaceObject { object_slot, table_slots, supplied, first, table, object });
solstice_formats::state_struct!(GateVisit { step, env, ipl, did });
solstice_formats::state_struct!(StaticDirectoryGate {
    present, site, span, register, pointer_register, toc_slot, type_byte, fixed_area, visits, presented
});
solstice_formats::state_struct!(HardwareModeAnswer { site, span, register, value, title, presented });

impl EnvironmentBehaviours {
    /// What the run reached; the sites are the placement's, found again by the build.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        w.u8(self.mode);
        w.bool(self.armed);
        w.put(&self.reached);
    }

    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.mode = r.u8()?;
        self.armed = r.bool()?;
        self.reached = r.get()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_sites() -> Vec<(String, u64)> {
        BEHAVIOURS
            .iter()
            .filter(|b| !b.by_processor && !b.linked)
            .flat_map(|b| b.roles.iter())
            .enumerate()
            .map(|(i, r)| (r.to_string(), 0x1000 + 0x10 * i as u64))
            .collect()
    }

    #[test]
    fn the_set_names_its_behaviours_and_arms_them_in_mode_zero_only() {
        let sites = all_sites();
        let mut env = EnvironmentBehaviours::new(0);
        env.arm(&sites, &[]).unwrap();
        assert!(env.armed);
        assert_eq!(env.hot_sites().len(), 10);
        assert!(env.banner_line().starts_with("environment: mode 0x00 (simulator firmware) -- 7 of 8 behaviours armed: service-processor message path (5 sites); service-processor DMA window (1 site); "), "{}", env.banner_line());
        let real = sites.iter().find(|(r, _)| r == "sp.dma_to_sp").unwrap().1;
        assert_eq!(env.reach(real).as_deref(), Some("sp.dma_to_sp"));
        assert_eq!(env.reach(real).as_deref(), Some("sp.dma_to_sp"));
        assert_eq!(env.reach(0x9), None);
        assert_eq!(env.reached.get("sp-dma"), Some(&2));
        let report = env.report_lines(7);
        assert_eq!(report[0], "-- ENVIRONMENT MODE 0x00: the behaviours the machine supplies in the simulator-firmware mode (ARMED)");
        assert!(report[2].starts_with("   service-processor DMA window         reached x2        at sp.dma_to_sp 0x"));
        assert_eq!(report[7], "   service tools' console choice        not armed");
        assert_eq!(report[8], "   reserved-opcode service              answered by the processor x7");

        let mut other = EnvironmentBehaviours::new(1);
        other.arm(&sites, &[]).unwrap();
        assert!(!other.armed && other.hot_sites().is_empty() && other.sites.len() == 10);
        assert!(other.banner_line().starts_with("environment: mode 0x01 -- the simulator-firmware behaviours are NOT armed"));
        assert!(EnvironmentBehaviours::new(0).arm(&sites[1..], &[]).unwrap_err().contains("no site resolved for sp.mailbox.send"));
        assert_eq!(behaviour_of("sp.pure_virtual").map(|b| b.key), Some("sp-messages"));
        assert_eq!(behaviour_of("storage.heap_simulator_check").map(|b| b.key), Some("heap-check"));
    }

    #[test]
    fn a_copy_that_passes_the_check_is_not_answered_and_one_that_fails_is() {
        let role = "storage.heap_simulator_check";
        let sites = all_sites();
        let real = sites.iter().find(|(r, _)| r == role).unwrap().1;
        let why = "the copy passes the check (0xeff000, at most 0xf00000)";
        let mut env = EnvironmentBehaviours::new(0);
        env.arm(&sites, &[(role.to_string(), why.to_string())]).unwrap();
        assert_eq!(env.role_at(real), None, "not armed");
        assert_eq!(env.sites.get(role), Some(&real), "but its site is recorded");
        let banner = env.banner_line();
        assert!(banner.contains("-- 6 of 8 behaviours armed:"), "{banner}");
        assert!(banner.contains("simulator-mode heap check (not armed: the copy passes the check (0xeff000, at most 0xf00000))"), "{banner}");
        let report = env.report_lines(0);
        assert!(report.iter().any(|l| l.contains("simulator-mode heap check") && l.contains(&format!("not armed: {why} (site {role} {real:#x})"))), "{report:?}");

        let mut env = EnvironmentBehaviours::new(0);
        env.arm(&sites, &[]).unwrap();
        assert_eq!(env.role_at(real), Some(role));
        assert!(env.banner_line().contains("simulator-mode heap check (1 site)"));
    }

    #[test]
    fn a_check_not_derived_in_the_copy_is_not_armed_and_says_why_and_nothing_else_may_be_missing() {
        let role = "storage.heap_simulator_check";
        let sites: Vec<(String, u64)> = all_sites().into_iter().filter(|(r, _)| r != role).collect();
        let why = "not derived from the copy: no candidate";
        let mut env = EnvironmentBehaviours::new(0);
        env.arm(&sites, &[(role.to_string(), why.to_string())]).unwrap();
        assert_eq!(env.sites.get(role), None);
        assert!(env.banner_line().contains("-- 6 of 8 behaviours armed:"), "{}", env.banner_line());
        assert!(env.banner_line().contains(&format!("simulator-mode heap check (not armed: {why})")), "{}", env.banner_line());
        let report = env.report_lines(0);
        assert!(report.iter().any(|l| l.contains("simulator-mode heap check") && l.contains(&format!("not armed: {why}"))), "{report:?}");
        // only a role with a reason may be missing
        let e = EnvironmentBehaviours::new(0).arm(&sites, &[]).unwrap_err();
        assert!(e.contains("no site resolved for storage.heap_simulator_check"), "{e}");
    }

    #[test]
    fn a_linked_behaviour_is_armed_by_its_declared_patches_or_says_why_not() {
        let role = "ide.console_choice";
        assert_eq!(behaviour_of(role).map(|b| (b.key, b.linked)), Some(("ide-console", true)));
        let mut env = EnvironmentBehaviours::new(0);
        assert_eq!(env.linked_roles(), [role]);
        env.arm(&all_sites(), &[]).unwrap();
        assert!(!env.sites.contains_key(role), "a linked role has no site in the placed image");
        env.arm_linked(role, &[0xFFFF_FFFF_C5CA_E080, 0xFFFF_FFFF_C627_2950]);
        let banner = env.banner_line();
        assert!(banner.contains("-- 8 of 8 behaviours armed:"), "{banner}");
        assert!(banner.contains("service tools' console choice (2 declared patches)"), "{banner}");
        let report = env.report_lines(0);
        assert!(report.contains(&"   service tools' console choice        declared patch(es) at EA 0xffffffffc5cae080, 0xffffffffc6272950 (applied: the patch ledger)".to_string()), "{report:?}");

        let why = "this IPL places the medium's objects, so the exerciser's code on the load source is not the code that runs";
        env.unarm_linked(role, why);
        let banner = env.banner_line();
        assert!(banner.contains("-- 7 of 8 behaviours armed:"), "{banner}");
        assert!(banner.contains(&format!("service tools' console choice (not armed: {why})")), "{banner}");
        assert!(env.report_lines(0).contains(&format!("   service tools' console choice        not armed: {why}")));
    }

    struct Store(BTreeMap<u64, u64>);

    impl View for Store {
        fn register(&self, _n: u32) -> u64 {
            0
        }
        fn to_real(&mut self, ea: u64) -> Option<u64> {
            (ea & 0xFFFF < 0x8000).then_some(ea & 0xFFFF)
        }
        fn read_real(&self, real: u64, n: usize) -> Result<Vec<u8>, String> {
            match (n, self.0.get(&real)) {
                (8, Some(v)) => Ok(v.to_be_bytes().to_vec()),
                (1, _) if real == 0x4016 => Ok(vec![0x43]),
                (1, _) if real == 0x4017 => Ok(vec![0x41]),
                _ => Err(format!("nothing at {real:#x}")),
            }
        }
        fn write_real(&mut self, _real: u64, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn the_ipl_type_is_followed_through_the_systems_own_chain() {
        let mut mem = Store([(0x2000, 0x8000_0000_0000_3000u64), (0x3000, 0x8000_0000_0000_4000)].into_iter().collect());
        let chain = ipl_type_chain(&mut mem, 0x1000, 0x1000, 0x16);
        assert_eq!(chain, IplTypeChain { slot: Some(0x2000), gptr: Some(0x8000_0000_0000_3000), greal: Some(0x3000), parms: Some(0x8000_0000_0000_4000), preal: Some(0x4000), raw: Some(0x43), ipl: Some(3) });
        assert_eq!(ipl_type_chain(&mut mem, 0x1000, 0x1000, 0x17).ipl, Some(1), "the type byte is the role's");
        let cut = ipl_type_chain(&mut mem, 0x1000, 0x1010, 0x16);
        assert_eq!((cut.slot, cut.gptr, cut.ipl, cut.broken()), (Some(0x2010), None, None, "slot"));
        // a negative slot, from the derived site
        let back = ipl_type_chain(&mut mem, 0x2010, -0x10, 0x16);
        assert_eq!(back.ipl, Some(3));
        let none = ipl_type_chain(&mut mem, 0x9000, 0, 0x16);
        assert_eq!((none.slot, none.broken()), (None, "slot"));
        mem.0.insert(0x2000, 0x8000_0000_0000_3000);
        mem.0.insert(0x3000, 0x8000_0000_0000_9000);
        assert_eq!(ipl_type_chain(&mut mem, 0x1000, 0x1000, 0x16).broken(), "IPL parameters");
        assert_eq!((ds_displacement(0xE862_FFF8), ds_displacement(0xE862_0010)), (-8, 16));
        let code = |real: u64, n: usize| {
            // lis r2,0x1234 at 0x100, then nops
            let w: u32 = if real == 0x100 { 0x3C40_1234 } else { 0x6000_0000 };
            Some(w.to_be_bytes()[..n].to_vec())
        };
        assert_eq!(toc_of(&code, 0x140), Some(0xFFFF_FFFF_1234_0000));
        assert_eq!(toc_of(&code, 0x300), None);
    }

    // ---- the abstract base's table, between the concrete ones ----------------------------------

    const BASE: u64 = 0x10000;
    const TRAP: u64 = 0xFFFF_FFFF_8043_9F20;

    /// Main store as doublewords.
    #[derive(Default)]
    struct Mem(BTreeMap<u64, u64>);

    impl Mem {
        fn put(&mut self, at: u64, dws: &[u64]) {
            for (i, d) in dws.iter().enumerate() {
                self.0.insert(at + 8 * i as u64, *d);
            }
        }
        /// A concrete class's table: a zero first doubleword, then five distinct methods.
        fn concrete(&mut self, at: u64, first: u64) {
            let mut t = vec![0];
            t.extend((0..INTERFACE_SLOTS as u64).map(|i| first + 0x100 * i));
            self.put(at, &t);
        }
        /// The abstract base's table: a zero first doubleword, then five slots all the trap.
        fn abstract_(&mut self, at: u64) {
            let mut t = vec![0];
            t.extend([TRAP; INTERFACE_SLOTS]);
            self.put(at, &t);
        }
        fn read(&self, real: u64, n: usize) -> Option<Vec<u8>> {
            Some((0..n as u64 / 8).flat_map(|i| self.0.get(&(real + 8 * i)).copied().unwrap_or(0).to_be_bytes()).collect())
        }
        fn tables(&self, v1: u64, v2: u64) -> Vec<u64> {
            abstract_tables(&|ea| Some(ea & 0xFF_FFFF), &|r, n| self.read(r, n), v1, v2)
        }
    }

    #[test]
    fn the_abstract_table_between_the_concrete_ones_is_found_in_either_order() {
        let mut s = Mem::default();
        s.concrete(BASE, 0x1000);
        s.abstract_(BASE + 0x30);
        s.concrete(BASE + 0x60, 0x2000);
        assert_eq!(s.tables(BASE, BASE + 0x60), [BASE + 0x30]);
        assert_eq!(s.tables(BASE + 0x60, BASE), [BASE + 0x30]);
    }

    #[test]
    fn the_abstract_table_among_code_between_the_concrete_ones_is_found() {
        let mut s = Mem::default();
        s.concrete(BASE, 0x1000);
        s.put(BASE + 0x30, &(0..16).map(|i| 0x3C40_8033_FBE1_FFF8 + i).collect::<Vec<u64>>()); // code, not a table
        s.abstract_(BASE + 0xB0);
        s.put(BASE + 0xE0, &(0..0x200).map(|i| 0x7C08_02A6_F801_0028 + i).collect::<Vec<u64>>());
        s.concrete(BASE + 0x1270, 0x2000);
        assert_eq!(s.tables(BASE, BASE + 0x1270), [BASE + 0xB0]);
    }

    #[test]
    fn no_abstract_table_or_two_or_tables_too_far_apart() {
        let mut s = Mem::default();
        s.concrete(BASE, 0x1000);
        s.concrete(BASE + 0x60, 0x2000);
        assert!(s.tables(BASE, BASE + 0x60).is_empty());
        let mut s = Mem::default();
        s.concrete(BASE, 0x1000);
        s.abstract_(BASE + 0x30);
        s.abstract_(BASE + 0x80);
        s.concrete(BASE + 0xC0, 0x2000);
        assert_eq!(s.tables(BASE, BASE + 0xC0), [BASE + 0x30, BASE + 0x80]);
        let mut s = Mem::default();
        s.concrete(BASE, 0x1000);
        s.abstract_(BASE + 0x30);
        s.concrete(BASE + INTERFACE_TABLE_SPAN + 8, 0x2000);
        assert!(s.tables(BASE, BASE + INTERFACE_TABLE_SPAN + 8).is_empty());
        // a table that does not translate
        assert!(abstract_tables(&|_| None, &|r, n| s.read(r, n), BASE, BASE + 0x60).is_empty());
    }

    // ---- the derived sites the answers take ----------------------------------------------------

    fn gate_site() -> Site {
        Site {
            role: "storage.static_directory_gate".into(),
            real: 0x2004,
            rule: "mode_gate",
            register: Some(28),
            pointer_register: Some(24),
            toc_slot: Some(0x40),
            span: (0x2000, vec![0x8B98_0078, 0x2C3C_0000]),
            ..Site::default()
        }
    }

    #[test]
    fn the_gate_takes_its_operands_from_the_derived_site() {
        let g = StaticDirectoryGate::new(&gate_site(), 0x16, 0x10000).unwrap();
        assert_eq!((g.site, g.register, g.pointer_register, g.toc_slot, g.type_byte, g.fixed_area), (0x2004, 28, 24, 0x40, 0x16, 0x10000));
        assert_eq!(g.span, (0x2000, vec![0x8B98_0078, 0x2C3C_0000]));
        for (cut, why) in [
            (Site { register: None, ..gate_site() }, "names no register"),
            (Site { pointer_register: None, ..gate_site() }, "names no pointer register"),
            (Site { toc_slot: None, ..gate_site() }, "names no table-of-contents slot"),
        ] {
            assert!(StaticDirectoryGate::new(&cut, 0x16, 0x10000).unwrap_err().contains(why), "{why}");
        }
    }

    fn check_site() -> Site {
        Site {
            role: "storage.heap_simulator_check".into(),
            real: 0x2004,
            rule: "simulator_mode_check",
            register: Some(29),
            pointer_register: Some(31),
            value: Some(1),
            field: Some(0x24),
            toc_slot: Some(0x1708),
            toc: Some(0xFFFF_FFFF_8040_0000),
            limit: Some(0xF0_0000),
            span: (0x2000, vec![0x8BBF_0078, 0x2C3D_0000, 0x4082_0040]),
        }
    }

    #[test]
    fn the_hardware_mode_answer_takes_its_register_and_value_from_the_derived_site() {
        let a = HardwareModeAnswer::new(&check_site(), "simulator-mode heap check").unwrap();
        assert_eq!((a.site, a.register, a.value, a.span.1.len()), (0x2004, 29, 1, 3));
        let e = HardwareModeAnswer::new(&Site { value: None, ..check_site() }, "simulator-mode heap check").unwrap_err();
        assert_eq!(e, "the simulator-mode heap check's site at 0x2004 names no register or no value");
    }

    #[test]
    fn the_checked_value_is_read_through_the_table_of_contents_slot() {
        let site = check_site();
        let mut mem: BTreeMap<u64, u8> = BTreeMap::new();
        let mut put = |at: u64, b: &[u8]| {
            for (i, x) in b.iter().enumerate() {
                mem.insert(at + i as u64, *x);
            }
        };
        put(0x1708, &0xFFFF_FFFF_8000_4000u64.to_be_bytes()); // the slot: the load table's address
        put(0x4024, &0x00FA_1000u32.to_be_bytes()); // entry 2's size
        let real_of_ea = |ea: u64| matches!(ea >> 16, 0xFFFF_FFFF_8040 | 0xFFFF_FFFF_8000).then_some(ea & 0xFFFF);
        let reader = |mem: &BTreeMap<u64, u8>| {
            let mem = mem.clone();
            move |r: u64, n: usize| -> Option<Vec<u8>> { (0..n as u64).map(|i| mem.get(&(r + i)).copied()).collect() }
        };
        assert_eq!(checked_value(&site, &real_of_ea, &reader(&mem)), Ok(0xFA_1000));
        mem.extend((0..4).map(|i| (0x4024 + i, [0x00, 0xEF, 0xF0, 0x00][i as usize])));
        assert_eq!(checked_value(&site, &real_of_ea, &reader(&mem)), Ok(0xEF_F000));
        // a word with its sign bit is sign-extended, as `lwa` loads it
        mem.extend((0..4).map(|i| (0x4024 + i, [0xFF, 0xFF, 0xFF, 0xF0][i as usize])));
        assert_eq!(checked_value(&site, &real_of_ea, &reader(&mem)), Ok(0xFFFF_FFFF_FFFF_FFF0));
        mem.extend((0..8).map(|i| (0x1708 + i, 0x1234u64.to_be_bytes()[i as usize])));
        let e = checked_value(&site, &real_of_ea, &reader(&mem)).unwrap_err();
        assert!(e.contains("0x1234") && e.contains("does not translate"), "{e}");
        let e = checked_value(&site, &|_| None, &reader(&mem)).unwrap_err();
        assert_eq!(e, "the table-of-contents slot 0xffffffff80401708 does not translate");
        let e = checked_value(&site, &real_of_ea, &|_, _| None).unwrap_err();
        assert!(e.contains("(real 0x1708) does not read"), "{e}");
        let e = checked_value(&Site { field: None, ..check_site() }, &real_of_ea, &reader(&mem)).unwrap_err();
        assert!(e.contains("names no table of contents, slot or field"), "{e}");
        let mut m2 = BTreeMap::new();
        for (i, b) in 0xFFFF_FFFF_8000_4000u64.to_be_bytes().iter().enumerate() {
            m2.insert(0x1708 + i as u64, *b);
        }
        let e = checked_value(&site, &real_of_ea, &reader(&m2)).unwrap_err();
        assert!(e.contains("the value at 0xffffffff80004024 (real 0x4024) does not read"), "{e}");
    }
}
