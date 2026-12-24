//! The PowerPC AS machine as the system holds it: [`Machine`], the generic machine
//! (`solstice_machine::Machine`) over the PowerPC AS processor and its model, and
//! [`PowerPcMachine`], what is particular to it -- the registers by name, the translation probe,
//! the callout sites and the data watch, the clock's PowerPC cells, the interrupt controller's
//! register block in the processor's MMIO dispatch, and the model's declarations.
//!
//! Everything the generic machine has -- the bus, the service processor, the scheduler, the
//! idle service, the state file -- is reached through the glob below as before.

pub use solstice_machine::machine::*;

use solstice_cpu_ppcas::callout::CalloutWhy;
use solstice_cpu_ppcas::probes::{EaEvent, SystemCallRecord};
use solstice_cpu_ppcas::{Cpu, HotSite};
use solstice_machine::error::{MachineError, MachineResult};

pub use crate::model::{PowerPcAs, TrapRecord};

/// The PowerPC AS machine: the generic machine over the PowerPC AS processor and its model.
pub type Machine = solstice_machine::Machine<Cpu, PowerPcAs>;

/// A register the system reads or writes by name: `r0`..`r31`, `f0`..`f31`, `spr0`..`spr1023`
/// (a special-purpose register by its number), and the named ones.  `Gpr` and `Fpr` take
/// 0..32, `Spr` 0..1024; a number outside those is the caller's error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Register {
    Gpr(u8),
    Fpr(u8),
    Spr(u16),
    Pc,
    Lr,
    Ctr,
    Xer,
    Cr,
    Msr,
    Fpscr,
}

impl std::str::FromStr for Register {
    type Err = MachineError;

    /// The spellings `Display` writes, and `nip` for the program counter.
    fn from_str(name: &str) -> MachineResult<Register> {
        let number = |s: &str, max: u32| -> Option<u32> {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u32>().ok()).flatten().filter(|n| *n < max)
        };
        if let Some(n) = name.strip_prefix("spr").and_then(|s| number(s, 1024)) {
            return Ok(Register::Spr(n as u16));
        }
        if let Some(n) = name.strip_prefix('r').and_then(|s| number(s, 32)) {
            return Ok(Register::Gpr(n as u8));
        }
        if let Some(n) = name.strip_prefix('f').and_then(|s| number(s, 32)) {
            return Ok(Register::Fpr(n as u8));
        }
        Ok(match name {
            "pc" | "nip" => Register::Pc,
            "lr" => Register::Lr,
            "ctr" => Register::Ctr,
            "xer" => Register::Xer,
            "cr" => Register::Cr,
            "msr" => Register::Msr,
            "fpscr" => Register::Fpscr,
            _ => return Err(MachineError::new(format!("no register {name:?}"))),
        })
    }
}

impl std::fmt::Display for Register {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Register::Gpr(n) => write!(f, "r{n}"),
            Register::Fpr(n) => write!(f, "f{n}"),
            Register::Spr(n) => write!(f, "spr{n}"),
            Register::Pc => f.write_str("pc"),
            Register::Lr => f.write_str("lr"),
            Register::Ctr => f.write_str("ctr"),
            Register::Xer => f.write_str("xer"),
            Register::Cr => f.write_str("cr"),
            Register::Msr => f.write_str("msr"),
            Register::Fpscr => f.write_str("fpscr"),
        }
    }
}

/// What is particular to the PowerPC AS machine: its methods beside the generic machine's.
/// Implemented for [`Machine`] only; bring it into scope to call them.
pub trait PowerPcMachine {
    /// A machine with `main_store_bytes` of main storage.  The external line is delivered
    /// through the interrupt controller (`take_external`); the decrementer by the processor.
    fn new(main_store_bytes: u64) -> Self;

    /// A machine that publishes into the cells `shared` names: the next IPL of a chassis whose
    /// consoles and front panel already hold them.  The counts start again at zero.
    fn sharing(main_store_bytes: u64, shared: &Shared) -> Self;

    /// Declare whether the processor recognises the hardware idle loop.
    fn declare_idle_recognition(&mut self, r: solstice_cpu_ppcas::idle::IdleRecognition);

    /// Declare the data-cache line `dcbz` zeroes, in bytes: the line the machine presents in
    /// the processor's cache description.  A line `dcbz` cannot zero is refused
    /// (`solstice_cpu_ppcas::cpu::DCBZ_LINES`).
    fn declare_data_cache_line(&mut self, bytes: u32) -> Result<(), String>;

    /// The data-cache line `dcbz` zeroes, in bytes.
    fn data_cache_line(&self) -> u64;

    /// The hint-spin idle's two ledgers: the processor's recognitions and the machine's
    /// services.
    fn hint_spin_report(&self) -> (solstice_cpu_ppcas::idle::IdleRecognition, solstice_cpu_ppcas::idle::HintSpinLedger, HintSpinService);

    /// A register's value.
    fn read(&self, r: Register) -> u64;

    /// Set a register.  The condition register and the FPSCR take the low 32 bits.
    fn write(&mut self, r: Register, value: u64);

    // ------------------------------------------------------------ the clock's cells
    // The processor keeps every clock; the system declares the cells below and reads them back
    // when it wants them.

    /// The time of day at the first instruction.
    fn tod_base(&self) -> u64;

    fn set_tod_base(&mut self, v: u64);

    /// Retired instructions per time-base tick.
    fn tb_div(&self) -> u64;

    /// What a native `mfspr 1021` would read, WITHOUT counting the read: a system-side peek
    /// (the stop dump, a test) must not move `sit_reads`.
    fn sit_peek(&self) -> u64;

    /// Mirror an arming of the interval timer the system did on the processor's behalf
    /// (`Clock::mirror_sit_value`): 0 disarms it.
    fn mirror_sit_value(&mut self, v: u64);

    /// The other half of `mirror_sit_value`: the time of day the system armed at.
    fn mirror_sit_armed_tod(&mut self, tod: u64);

    /// Use caller-owned memory as the guest RAM at real 0.  The tag store follows: it covers
    /// the RAM, always.
    ///
    /// # Safety
    /// `ptr` must be valid for reads and writes of `len` bytes for the life of this machine,
    /// and nothing else may read or write those bytes while the machine runs.
    unsafe fn attach_main_store(&mut self, ptr: *mut u8, len: u64);

    /// Add caller-owned memory at real [lo, lo+len).
    ///
    /// # Safety
    /// As [`PowerPcMachine::attach_main_store`].
    unsafe fn attach_storage(&mut self, lo: u64, ptr: *mut u8, len: u64);

    // ------------------------------------------------- the system's callout sites
    // The machine declares the hot real addresses and the step deadline it needs control
    // at, and `run` calls the system's handler only when one fires.

    /// Replace the set of sites the machine depends on (REAL addresses).
    fn set_callout_addresses(&mut self, hot: Vec<u64>);

    /// How many quadwords the tag-provenance ledger holds.  It grows with every tagged
    /// quadword ever overwritten, so a slow run should say whether this is why.
    fn tag_loss_len(&self) -> usize;

    fn add_callout_address(&mut self, real: u64);

    /// The REAL addresses the processor's callout filter holds: (the machine's own sites, the
    /// observers').
    fn real_arms(&self) -> (usize, usize);

    /// Arm points keyed on the EFFECTIVE address, for code whose frame is not stable.
    fn hot_ea_add(&mut self, ea: u64);
    /// The instruction at the PC was called out for and has not executed: the next run
    /// executes it without calling out again and without counting it again.
    fn pending_callout(&self) -> bool;

    /// A host debugger's register write: `write`, keeping what the processor derives from the
    /// register true.  The XER, LR and CTR by their SPR numbers are those registers; a clock's
    /// SPR (the decrementer, the time base, the interval timer, the time of day) and SPR 259
    /// are not cells and are refused, as is a number out of range or a value wider than a
    /// 32-bit register.  Moving the PC off a pending callout's instruction abandons it, uncounted
    /// (it never executed); a write to the MSR or an SPR flushes the translation cache.
    fn debugger_write(&mut self, r: Register, value: u64) -> Result<(), String>;

    // ------------------------------------------------ the observers' arms
    // An observation site has a finite budget (`BUDGET_EVERY` for one that should never go
    // quiet), so the machine's own arming and retiring, which act only on the sites it depends
    // on, never take it; a site armed both ways stays the machine's.  Each site counts every
    // execution whether or not it called out (`site_hits`).

    /// Arm the REAL address `real` for observation with `budget` callouts.
    fn arm_observed(&mut self, real: u64, budget: u32);

    /// Retire an observation site at `real`; a site the machine depends on stays.
    fn disarm_observed(&mut self, real: u64);

    /// Arm the EFFECTIVE address `ea` for observation with `budget` callouts.
    fn hot_ea_arm(&mut self, ea: u64, budget: u32);

    /// Retire an observation site at `ea`; a site the machine depends on stays.
    fn hot_ea_disarm(&mut self, ea: u64);

    /// The site at REAL `real` as it stands: its budget left and its executions.
    fn site_hits(&self, real: u64) -> Option<HotSite>;

    /// The site at EFFECTIVE address `ea` as it stands.
    fn ea_site_hits(&self, ea: u64) -> Option<HotSite>;

    /// The per-instruction stream: every instruction (`all`), and every instruction whose
    /// stack pointer lies in the 16 MB-aligned segment `segment` (0 = off) from step `from`.
    /// Either one holds every callout for the system.
    fn set_stream(&mut self, all: bool, segment: u64, from: u64);

    // ------------------------------------------------ the data watch
    // Keyed by default on the EFFECTIVE address before translation, so it follows a datum
    // through demand paging and a mid-run re-map; the REAL is reported per event.  A range
    // can be keyed on the REAL instead (`on_real`) for the cases where the frame is what is
    // known -- a PTEG the walker named, a zero page, a DMA target.  Guest-issued loads and
    // stores only: host writes and DMA have no EA; device registers are not memory;
    // instruction fetches are the hot-EA channel.
    //
    //  One watch serves both keys: a real-keyed range gets the label, the old value, the pc's
    //  own frame and the kind filter an EA-keyed one has.

    /// Watch loads and stores in `[addr, addr + len)`, keyed on the REAL address when
    /// `on_real`, else on the effective address; returns the range's index, which each event
    /// carries.
    fn watch_add(&mut self, addr: u64, len: u64, label: String, on_real: bool) -> usize;

    /// As [`PowerPcMachine::watch_add`], the range recording only one kind of access (0 loads, 1
    /// stores; `None` both) over the steps `[from, to]`: its owner's filters, so another
    /// range's accesses never fill the log in its place.
    #[allow(clippy::too_many_arguments)]
    fn watch_add_filtered(&mut self, addr: u64, len: u64, label: String, on_real: bool, kind: Option<u8>, from: u64, to: u64) -> usize;

    /// The watch's filters: one kind of access (0 loads, 1 stores; `None` both), the step
    /// window `[from, to]` and the log's cap.
    fn watch_filter(&mut self, kind: Option<u8>, from: u64, to: u64, cap: usize);

    /// Drop every watched range and every recorded access.
    fn watch_clear(&mut self);

    /// The accesses recorded since the last call, and how many the cap dropped meanwhile, per
    /// range (by the index `watch_add` returned); the ranges stay armed.
    fn watch_take(&mut self) -> (Vec<EaEvent>, Vec<u64>);

    /// The processor's ledgers, read-only, for a report that reads what no curated read
    /// carries (the tag ledger, `txer`, the clock trace, the last `lq`, the translation
    /// cache's counters).  Nothing reached through it can change the machine.
    fn ledgers(&self) -> crate::Ledgers<'_>;

    // ------------------------------------------------ the tag-test ledger and tag store

    /// Count executions inside [from, to] separately, per site.
    fn set_tag_sel_window(&mut self, from: u64, to: u64);

    /// A HOST PROBE's EA -> real: a FRESH hashed search, writing nothing (no Referenced or
    /// Changed bit, no cache fill).  `forced` is the diagnostic-dump form -- walk even in
    /// real mode.  The form rules are the probe's, not the guest's (`solstice_cpu_ppcas::mmu::probe`).
    fn translate(&self, ea: u64, forced: bool) -> Option<u64>;

    /// `n` bytes at an effective address through a fresh search per page (`translate`);
    /// `None` when a page does not translate.
    fn read_ea(&self, ea: u64, n: u64) -> Option<Vec<u8>>;

    /// A write of `data` by effective address: every page searched, the write split at page
    /// boundaries, and nothing written unless every page translates.
    fn write_ea(&mut self, ea: u64, data: &[u8]) -> bool;

    /// (hits, misses, flushes) of the translation cache.
    fn tlb_stats(&self) -> (u64, u64, u64);

    /// Keep the per-quadword tag-provenance ledger.  The loss counts are exact either way.
    fn set_tag_provenance(&mut self, on: bool);

    /// Make a tagged `stq` also set the page-table entry's Tag Set bit.
    fn set_tag_ts_hw(&mut self, on: bool);

    /// Why each callout happened, charged to the first test that fired in
    /// `CalloutLink::wants_callout` -- the cheap tests come first, so this is also the order the
    /// run pays for.
    fn callout_why(&self) -> CalloutWhy;

    /// Declare the stop policy once: stop on an interrupt with no delivery vector (else run
    /// past it).  Every storage fault and every trap instruction is the guest's.
    fn configure_stops(&mut self, stop_on_unvectored: bool);

    /// Put the controller behind real `[base, base+size)` and serve it from Rust.
    ///
    /// The handler closure holds the model directly, so a guest XIRR read costs no crossing
    /// to the system -- and, more to the point, the accept it performs clears the CPU's own
    /// wake-up flag on the spot.  That is the event the flag could not previously be cleared
    /// by, because it happens with the CPU borrowed.
    fn install_interrupt_controller(&mut self, base: u64, size: u64);

    /// `(delivered, masked)` from the CPU's own decrementer ledger.
    fn dec_native_stats(&self) -> (u64, u64);

    fn set_dec_edge(&mut self, on: bool);

    /// Retired instructions per time-base tick (1 = one tick per instruction).
    fn set_tb_div(&mut self, k: u64);

    // ------------------------------------------------------- the direct-store service

    /// The direct-store addresses whose read answers the machine's time of day (the bus
    /// controller's TOD register).
    fn declare_clock_registers(&mut self, eas: Vec<u64>);

    /// Every store to a clock register: (step, time of day before, value).
    fn tod_sets(&self) -> &[(u64, u64, u64)];

    /// Declare the direct-store service: `model` services E=DS accesses at all; `fail`
    /// answers every one with the direct-store error interrupt, which the environment raises;
    /// `read_allow` is the addresses a read may be answered at; `log_keep` is the ledger's
    /// rolling tail.
    fn declare_direct_store(&mut self, model: bool, fail: bool, read_allow: Vec<u64>, log_keep: usize);

    /// Declare the bus registers the direct-store service keeps: `constants`, addresses whose
    /// read answers a fixed value; `ports`, store addresses that AND or OR into a register.
    fn declare_bus_registers(&mut self, constants: Vec<(u64, u64)>, ports: Vec<(u64, crate::services::Port)>);

    /// The reserved-opcode census (`crate::services::EscapeCensus`): every site and word met,
    /// and the words serviced inside the machine.
    fn escape_census(&self) -> crate::EscapeCensus;

    /// The instruction after a hot one calls out too (for a range's leave).
    fn hot_prev(&self) -> bool;

    fn set_hot_prev(&mut self, on: bool);

    /// Hand back, instead of delivering, an `sc` issued with `code` in r3 (`None`: deliver
    /// every one).  The machine's orderly power-off is such a call.
    fn stop_on_system_call(&mut self, code: Option<u64>);

    /// Every `sc` the guest issued, by call code in code order
    /// (`solstice_cpu_ppcas::probes::SystemCallRecord`).
    fn system_calls(&self) -> std::collections::BTreeMap<u64, SystemCallRecord>;

    /// Declare the clock: whether the decrementer counts time-base ticks rather than retired
    /// instructions, and how many time-of-day units one time-base tick is.
    fn configure_clock(&mut self, decrementer_on_time_base: Option<bool>, tod_units_per_tick: Option<u64>);
}

impl PowerPcMachine for Machine {
    fn new(main_store_bytes: u64) -> Machine {
        let mut cpu = Cpu::new(main_store_bytes);
        cpu.host.delivers_ext = true;
        cpu.host.delivers_dec = false;
        // Share the CPU's own wake-up flag, so the system can clear it from inside an MMIO
        // handler -- where the CPU is already borrowed and unreachable.
        let ext_armed = cpu.host.ext_armed.clone();
        Machine::assemble(cpu, PowerPcAs::default(), ext_armed)
    }

    fn sharing(main_store_bytes: u64, shared: &Shared) -> Machine {
        let mut m = <Machine as PowerPcMachine>::new(main_store_bytes);
        m.share(shared);
        m
    }

    fn declare_idle_recognition(&mut self, r: solstice_cpu_ppcas::idle::IdleRecognition) {
        self.processor_mut().watch.mode = r;
    }

    fn declare_data_cache_line(&mut self, bytes: u32) -> Result<(), String> {
        self.processor_mut().set_dcbz_line(u64::from(bytes))
    }

    fn data_cache_line(&self) -> u64 {
        self.processor().dcbz_line
    }

    fn hint_spin_report(&self) -> (solstice_cpu_ppcas::idle::IdleRecognition, solstice_cpu_ppcas::idle::HintSpinLedger, HintSpinService) {
        let cpu = self.processor();
        (cpu.watch.mode, cpu.watch.ledger.clone(), self.hint_spin_service().clone())
    }

    fn read(&self, r: Register) -> u64 {
        use solstice_cpu_ppcas::regs::spr;
        let cpu = self.processor();
        let regs = &cpu.regs;
        match r {
            Register::Gpr(n) => regs.gpr[n as usize],
            Register::Fpr(n) => regs.fpr[n as usize],
            // a clock's register is the clock's, not a cell: read as mfspr reads it, without
            // counting the read (or a counted-out interval timer) as the guest's
            Register::Spr(n) => match u32::from(n) {
                spr::TBL_READ => cpu.tb(),
                spr::TBU_READ => cpu.tb() >> 32,
                spr::DEC => cpu.dec(),
                spr::TOD => cpu.tod(),
                spr::SIT => cpu.clock.sit_peek(cpu.steps),
                _ => regs.spr[n as usize],
            },
            Register::Pc => regs.pc,
            Register::Lr => regs.lr,
            Register::Ctr => regs.ctr,
            Register::Xer => regs.xer,
            Register::Cr => regs.cr as u64,
            Register::Msr => regs.msr,
            Register::Fpscr => regs.fpscr as u64,
        }
    }

    fn write(&mut self, r: Register, value: u64) {
        let regs = &mut self.processor_mut().regs;
        match r {
            Register::Gpr(n) => regs.gpr[n as usize] = value,
            Register::Fpr(n) => regs.fpr[n as usize] = value,
            Register::Spr(n) => regs.spr[n as usize] = value,
            Register::Pc => regs.pc = value,
            Register::Lr => regs.lr = value,
            Register::Ctr => regs.ctr = value,
            Register::Xer => regs.xer = value,
            Register::Cr => regs.cr = value as u32,
            Register::Msr => regs.msr = value,
            Register::Fpscr => regs.fpscr = value as u32,
        }
    }

    fn tod_base(&self) -> u64 {
        self.processor().clock.tod_base
    }

    fn set_tod_base(&mut self, v: u64) {
        self.processor_mut().clock.tod_base = v;
    }

    fn tb_div(&self) -> u64 {
        self.processor().clock.tb_div
    }

    fn sit_peek(&self) -> u64 {
        let cpu = self.processor();
        cpu.clock.sit_peek(cpu.steps)
    }

    fn mirror_sit_value(&mut self, v: u64) {
        self.processor_mut().clock.mirror_sit_value(v);
    }

    fn mirror_sit_armed_tod(&mut self, tod: u64) {
        self.processor_mut().clock.mirror_sit_armed_tod(tod);
    }

    unsafe fn attach_main_store(&mut self, ptr: *mut u8, len: u64) {
        self.processor_mut().attach_ram(ptr, len)
    }

    unsafe fn attach_storage(&mut self, lo: u64, ptr: *mut u8, len: u64) {
        self.processor_mut().mem.attach_region(lo, ptr, len)
    }

    fn set_callout_addresses(&mut self, hot: Vec<u64>) {
        self.processor_mut().host.set_armed(hot);
    }

    fn tag_loss_len(&self) -> usize {
        self.processor().tags.provenance_len()
    }

    fn add_callout_address(&mut self, real: u64) {
        self.processor_mut().host.arm(real);
    }

    fn real_arms(&self) -> (usize, usize) {
        self.processor().host.real_arms()
    }

    fn hot_ea_add(&mut self, ea: u64) {
        self.processor_mut().host.hot_ea.insert(ea);
    }
    fn pending_callout(&self) -> bool {
        let cpu = self.processor();
        cpu.host.pending_callout() == Some(cpu.regs.pc)
    }

    fn debugger_write(&mut self, r: Register, value: u64) -> Result<(), String> {
        use solstice_cpu_ppcas::regs::spr;
        let r = match r {
            Register::Gpr(n) | Register::Fpr(n) if n >= 32 => return Err(format!("{r}: no such register")),
            Register::Spr(n) if n >= 1024 => return Err(format!("{r}: no such register")),
            Register::Spr(n) if u32::from(n) == spr::XER => Register::Xer,
            Register::Spr(n) if u32::from(n) == spr::LR => Register::Lr,
            Register::Spr(n) if u32::from(n) == spr::CTR => Register::Ctr,
            Register::Spr(n) if matches!(u32::from(n), spr::DEC | spr::TBL_READ | spr::TBU_READ | spr::TBL_WRITE | spr::TBU_WRITE | spr::SIT | spr::TOD) => {
                return Err(format!("{r}: a clock's register, served by the clock, not a cell"));
            }
            Register::Spr(259) => return Err(format!("{r}: the read-only alias of spr{}", spr::SPRG3)),
            Register::Cr | Register::Fpscr if value > u64::from(u32::MAX) => return Err(format!("{r} is 32 bits; {value:#x} is wider")),
            r => r,
        };
        if r == Register::Pc && value != self.read(Register::Pc) {
            let cpu = self.processor_mut();
            if cpu.host.pending_callout() == Some(cpu.regs.pc) && cpu.host.abandon_pending() {
                cpu.steps -= 1;
            }
        }
        self.write(r, value);
        if matches!(r, Register::Msr | Register::Spr(_)) {
            self.processor_mut().tlb.flush();
        }
        Ok(())
    }

    fn arm_observed(&mut self, real: u64, budget: u32) {
        self.processor_mut().host.arm_observed(real, budget);
    }

    fn disarm_observed(&mut self, real: u64) {
        self.processor_mut().host.disarm_observed(real);
    }

    fn hot_ea_arm(&mut self, ea: u64, budget: u32) {
        self.processor_mut().host.hot_ea.arm_observed(ea, budget);
    }

    fn hot_ea_disarm(&mut self, ea: u64) {
        self.processor_mut().host.hot_ea.disarm_observed(ea);
    }

    fn site_hits(&self, real: u64) -> Option<HotSite> {
        self.processor().host.hot.get(&real).copied()
    }

    fn ea_site_hits(&self, ea: u64) -> Option<HotSite> {
        self.processor().host.hot_ea.get(&ea).copied()
    }

    fn set_stream(&mut self, all: bool, segment: u64, from: u64) {
        let h = &mut self.processor_mut().host;
        h.trace_all = all;
        h.trace_r1_seg = segment & 0xFFFF_FFFF_FF00_0000;
        h.trace_r1_from = from;
    }

    fn watch_add(&mut self, addr: u64, len: u64, label: String, on_real: bool) -> usize {
        self.processor_mut().probes.ea.add(addr, len, label, on_real)
    }

    fn watch_add_filtered(&mut self, addr: u64, len: u64, label: String, on_real: bool, kind: Option<u8>, from: u64, to: u64) -> usize {
        self.processor_mut().probes.ea.add_filtered(addr, len, label, on_real, kind, from, to)
    }

    fn watch_filter(&mut self, kind: Option<u8>, from: u64, to: u64, cap: usize) {
        let w = &mut self.processor_mut().probes.ea;
        w.kind = kind;
        w.from = from;
        w.to = to;
        w.cap = cap;
    }

    fn watch_clear(&mut self) {
        self.processor_mut().probes.ea.clear();
    }

    fn watch_take(&mut self) -> (Vec<EaEvent>, Vec<u64>) {
        let w = &mut self.processor_mut().probes.ea;
        w.dropped = 0;
        let lost = w.dropped_by.iter_mut().map(|d| std::mem::replace(d, 0)).collect();
        (std::mem::take(&mut w.log), lost)
    }

    fn ledgers(&self) -> crate::Ledgers<'_> {
        crate::Ledgers::new(self.processor())
    }

    fn set_tag_sel_window(&mut self, from: u64, to: u64) {
        self.processor_mut().probes.tags.sel_window = (from, to);
    }

    fn translate(&self, ea: u64, forced: bool) -> Option<u64> {
        let c = self.processor();
        solstice_cpu_ppcas::mmu::probe(&c.regs, &c.mem, ea, forced)
    }

    fn read_ea(&self, ea: u64, n: u64) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(n as usize);
        let mut o = 0;
        while o < n {
            let pa = ea.wrapping_add(o);
            let take = (n - o).min(0x1000 - (pa & 0xFFF));
            let real = self.translate(pa, false)?;
            out.extend_from_slice(&self.read_real(real, take as usize).ok()?);
            o += take;
        }
        Some(out)
    }

    fn write_ea(&mut self, ea: u64, data: &[u8]) -> bool {
        let mut parts = Vec::new();
        let mut o = 0usize;
        while o < data.len() {
            let pa = ea.wrapping_add(o as u64);
            let take = (data.len() - o).min((0x1000 - (pa & 0xFFF)) as usize);
            match self.translate(pa, false) {
                Some(r) => parts.push((r, o, take)),
                None => return false,
            }
            o += take;
        }
        for (r, o, take) in parts {
            let _ = self.write_real(r, &data[o..o + take], None);
        }
        true
    }

    fn tlb_stats(&self) -> (u64, u64, u64) {
        let c = self.processor();
        (c.tlb.hits, c.tlb.misses, c.tlb.flushes)
    }

    fn set_tag_provenance(&mut self, on: bool) {
        self.processor_mut().tags.set_provenance(on);
    }

    fn set_tag_ts_hw(&mut self, on: bool) {
        self.processor_mut().tags.record_tag_set = on;
    }

    fn callout_why(&self) -> CalloutWhy {
        self.processor().host.why
    }

    fn configure_stops(&mut self, stop_on_unvectored: bool) {
        self.model_mut().policy = crate::Policy { stop_on_intr: stop_on_unvectored };
    }

    fn install_interrupt_controller(&mut self, base: u64, size: u64) {
        let Some((pres, armed, native)) = self.install_presentation() else { return };
        {
            let cpu = self.processor_mut();
            cpu.mmio.ranges.push((base, base + size));
            cpu.mmio.handler = Some(Box::new(move |real, size, is_store, value, steps, pc| {
                let v = pres.borrow_mut().access(steps, pc, real - base, size, is_store, value);
                if native.get() {
                    armed.set(pres.borrow().armed());
                }
                v
            }));
        }
        self.refresh_ext_arm();
    }

    fn dec_native_stats(&self) -> (u64, u64) {
        let cpu = self.processor();
        (cpu.clock.stats.dec_delivered, cpu.clock.stats.dec_masked)
    }

    fn set_dec_edge(&mut self, on: bool) {
        self.processor_mut().clock.dec_edge_triggered = on;
    }

    fn set_tb_div(&mut self, k: u64) {
        self.processor_mut().clock.tb_div = k.max(1);
    }

    fn declare_clock_registers(&mut self, eas: Vec<u64>) {
        self.model_mut().ds.clock_registers = eas.into_iter().collect();
    }

    fn tod_sets(&self) -> &[(u64, u64, u64)] {
        &self.model().ds.tod_sets
    }

    fn declare_direct_store(&mut self, model: bool, fail: bool, read_allow: Vec<u64>, log_keep: usize) {
        let ds = &mut self.model_mut().ds;
        ds.model = model;
        ds.fail = fail;
        ds.read_allow = read_allow.into_iter().collect();
        ds.log.keep = log_keep;
    }

    fn declare_bus_registers(&mut self, constants: Vec<(u64, u64)>, ports: Vec<(u64, crate::services::Port)>) {
        let ds = &mut self.model_mut().ds;
        ds.constants = constants.into_iter().collect();
        ds.ports = ports.into_iter().collect();
    }

    fn escape_census(&self) -> crate::EscapeCensus {
        self.model().esc.clone()
    }

    fn hot_prev(&self) -> bool {
        self.processor().host.hot_prev
    }

    fn set_hot_prev(&mut self, on: bool) {
        self.processor_mut().host.hot_prev = on;
    }

    fn stop_on_system_call(&mut self, code: Option<u64>) {
        self.model_mut().stop_on_call = code;
    }

    fn system_calls(&self) -> std::collections::BTreeMap<u64, SystemCallRecord> {
        self.processor().probes.sc.by_code.clone()
    }

    fn configure_clock(&mut self, decrementer_on_time_base: Option<bool>, tod_units_per_tick: Option<u64>) {
        let c = self.processor_mut();
        if let Some(on) = decrementer_on_time_base {
            c.clock.dec_counts_time_base = on;
        }
        if let Some(units) = tod_units_per_tick {
            c.clock.tod_per_tick = units;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Machine, PowerPcMachine, Register};

    #[test]
    fn the_declared_data_cache_line_is_the_line_dcbz_zeroes() {
        let mut m = Machine::new(0);
        assert_eq!(m.data_cache_line(), solstice_cpu_ppcas::cpu::DCBZ_LINE);
        m.declare_data_cache_line(128).unwrap();
        assert_eq!((m.data_cache_line(), m.processor().dcbz_line), (128, 128));
        assert!(m.declare_data_cache_line(96).unwrap_err().contains("not 96"));
        assert_eq!(m.data_cache_line(), 128);
    }

    /// A machine with its bus attached.
    fn with_bus() -> Machine {
        let mut m = Machine::new(0x10000);
        m.attach_bus(0, solstice_bus::BusUnit::new(1).unwrap(), "6756").unwrap();
        m
    }

    #[test]
    fn a_bus_saved_at_version_1_reads_back_and_saves_again_as_it_was_read() {
        use solstice_formats::state::{File, Parsed};
        let m = with_bus();
        let mut v1 = File::new();
        m.save_state_as(&mut v1, 1).unwrap();
        let bus = |f: &File| f.sections.iter().find(|s| s.tag == "BUS_").map(|s| (s.version, s.payload.clone())).unwrap();
        assert_eq!(bus(&v1).0, 1);
        let bytes = v1.to_bytes();
        let mut back = with_bus();
        back.load_state(&Parsed::parse(&bytes).unwrap()).unwrap();
        let mut again = File::new();
        back.save_state_as(&mut again, 1).unwrap();
        assert_eq!(bus(&again), bus(&v1), "saved again at version 1, byte for byte");
        let mut v2 = File::new();
        back.save_state(&mut v2).unwrap();
        assert_eq!(bus(&v2).0, solstice_bus::bus::STATE_VERSION);
    }

    /// A debugger's read of a clock's register is the clock's, as mfspr reads it -- not the
    /// cell, which the clock never writes -- and the guest's read counters do not count it.
    #[test]
    fn a_debugger_reads_a_clocks_register_from_the_clock() {
        let mut m = Machine::new(0x10000);
        m.processor_mut().arm_dec(500);
        m.processor_mut().arm_sit(0x1000);
        m.processor_mut().steps = (5 << 32) + 100;
        let reads = |m: &Machine| {
            let s = &m.processor().clock.stats;
            (s.tb_reads, s.dec_reads, s.tod_reads, s.sit_reads, s.sit_expired)
        };
        let before = reads(&m);
        let cpu = m.processor();
        let (tb, dec, tod, sit) = (cpu.tb(), cpu.dec(), cpu.tod(), cpu.clock.sit_peek(cpu.steps));
        assert_eq!(tb, (5 << 32) + 100, "one tick an instruction");
        assert_eq!(m.read(Register::Spr(268)), tb);
        assert_eq!(m.read(Register::Spr(269)), 5);
        assert_eq!(m.read(Register::Spr(22)), dec);
        assert_eq!(m.read(Register::Spr(1022)), tod);
        assert_eq!(m.read(Register::Spr(1021)), sit);
        assert_eq!(reads(&m), before, "a debugger's read is not the guest's");
    }

    /// A debugger's register write: the XER, LR and CTR by number are those registers; a
    /// clock's register, SPR 259, a number out of range and a too-wide CR are refused; an SPR
    /// or MSR write flushes the translation cache; moving the PC off a pending callout's
    /// instruction abandons it, uncounted.
    #[test]
    fn a_debugger_write_keeps_the_processor_consistent() {
        let mut m = Machine::new(0x10000);
        m.debugger_write(Register::Spr(8), 0x1234).unwrap();
        m.debugger_write(Register::Spr(9), 7).unwrap();
        m.debugger_write(Register::Spr(1), 0x2000_0000).unwrap();
        assert_eq!((m.read(Register::Lr), m.read(Register::Ctr), m.read(Register::Xer)), (0x1234, 7, 0x2000_0000));
        for (r, v, why) in [
            (Register::Spr(22), 1, "a clock's register"),
            (Register::Spr(268), 1, "a clock's register"),
            (Register::Spr(1021), 1, "a clock's register"),
            (Register::Spr(259), 1, "read-only alias"),
            (Register::Spr(1024), 1, "no such register"),
            (Register::Gpr(32), 1, "no such register"),
            (Register::Cr, 1 << 32, "is 32 bits"),
        ] {
            let e = m.debugger_write(r, v).unwrap_err();
            assert!(e.contains(why), "{r}: {e}");
        }
        let flushes = m.tlb_stats().2;
        m.debugger_write(Register::Spr(25), 0x10_0000).unwrap();
        m.debugger_write(Register::Msr, 0).unwrap();
        assert_eq!(m.tlb_stats().2, flushes + 2);
        // a callout pending at 0x1004: moving the PC abandons it, uncounted
        for (i, w) in [0x3860_0001u32, 0x3880_0002, 0x38A0_0003].iter().enumerate() {
            m.write_real(0x1000 + 4 * i as u64, &w.to_be_bytes(), None).unwrap();
        }
        m.processor_mut().regs.pc = 0x1000;
        m.processor_mut().host.arm(0x1004);
        assert!(matches!(m.processor_mut().run(10), solstice_cpu_ppcas::Exit::Callout { ea: 0x1004, .. }));
        assert!(m.pending_callout());
        assert_eq!(m.instructions_retired(), 2);
        m.debugger_write(Register::Pc, 0x1004).unwrap();
        assert!(m.pending_callout(), "the same PC keeps it");
        m.debugger_write(Register::Pc, 0x1008).unwrap();
        assert!(!m.pending_callout());
        assert_eq!(m.instructions_retired(), 1, "the abandoned instruction is not counted");
    }

    #[test]
    fn a_bus_saved_at_every_earlier_version_reads_back_and_saves_again_as_it_was_read() {
        use solstice_formats::state::{File, Parsed};
        let bus = |f: &File| f.sections.iter().find(|s| s.tag == "BUS_").map(|s| (s.version, s.payload.clone())).unwrap();
        for &version in solstice_bus::bus::STATE_VERSIONS_READ {
            let mut saved = File::new();
            with_bus().save_state_as(&mut saved, version).unwrap();
            let mut back = with_bus();
            back.load_state(&Parsed::parse(&saved.to_bytes()).unwrap()).unwrap_or_else(|e| panic!("version {version}: {e:?}"));
            let mut again = File::new();
            back.save_state_as(&mut again, version).unwrap();
            assert_eq!(bus(&again), bus(&saved), "version {version}, byte for byte");
        }
    }

    /// A processor state of every version this engine reads loads, and saves again as it was read,
    /// byte for byte: the snapshot loader's check that a resumed machine holds what it read.
    #[test]
    fn a_processor_saved_at_every_earlier_version_reads_back_and_saves_again_as_it_was_read() {
        use solstice_formats::state::{File, Parsed};
        let cpu = |f: &File| f.sections.iter().find(|s| s.tag == "CPU_").map(|s| (s.version, s.payload.clone())).unwrap();
        for &version in solstice_cpu_ppcas::cpu::STATE_VERSIONS_READ {
            let mut m = with_bus();
            m.processor_mut().regs.slb.move_to_entry(0x77 << 12, (3 << 28) | solstice_cpu_ppcas::slb::V).unwrap();
            let mut saved = File::new();
            m.save_state_versions(&mut saved, version, solstice_bus::bus::STATE_VERSION).unwrap();
            assert_eq!(cpu(&saved).0, version);
            let mut back = with_bus();
            back.load_state(&Parsed::parse(&saved.to_bytes()).unwrap()).unwrap_or_else(|e| panic!("version {version}: {e:?}"));
            let mut again = File::new();
            back.save_state_versions(&mut again, version, solstice_bus::bus::STATE_VERSION).unwrap();
            assert_eq!(cpu(&again), cpu(&saved), "version {version}, byte for byte");
            assert_eq!(back.processor().regs.slb.valid_entries(), usize::from(version >= 2), "version {version}");
        }
    }

    #[test]
    fn a_register_is_named_as_it_is_written() {
        for (name, r) in [
            ("r0", Register::Gpr(0)),
            ("r31", Register::Gpr(31)),
            ("f7", Register::Fpr(7)),
            ("spr0", Register::Spr(0)),
            ("spr1023", Register::Spr(1023)),
            ("pc", Register::Pc),
            ("lr", Register::Lr),
            ("ctr", Register::Ctr),
            ("xer", Register::Xer),
            ("cr", Register::Cr),
            ("msr", Register::Msr),
            ("fpscr", Register::Fpscr),
        ] {
            assert_eq!(name.parse::<Register>().unwrap(), r, "{name}");
            assert_eq!(r.to_string(), name);
        }
        assert_eq!("nip".parse::<Register>().unwrap(), Register::Pc);
        for bad in ["r32", "f32", "spr1024", "r", "r-1", "tod", "steps", "reserve", ""] {
            assert_eq!(bad.parse::<Register>().unwrap_err().message, format!("no register {bad:?}"), "{bad}");
        }
    }
}
