//! The processor: its state, its memory paths, interrupt entry, and the step loops.
//!
//! [`Cpu`] owns the register file, the real memory, the clocks, the translation cache,
//! the tag store, the instruments and the host link.  The instruction semantics live in
//! [`crate::exec`]; this module is everything an instruction needs from the machine
//! around it.

use crate::clock::{Clock, ClockEventKind};
use crate::callout::CalloutLink;
use crate::mem::Memory;
use crate::mmu::{self, Real, Tlb, Translation, XlateCtx};
use crate::probes::Probes;
use crate::regs::{msr, spr, vector, Regs, PVR};
use crate::tags::{loss, TagStore};
use crate::trap::{Access, Exit, Interrupt, Trap};
use crate::word::Word;

/// The version of the state [`Cpu::save_state`] writes: 2 adds the segment lookaside buffer and the
/// translation cache's meter.
pub const STATE_VERSION: u16 = 2;
/// Every version [`Cpu::load_state_at`] reads.
pub const STATE_VERSIONS_READ: &[u16] = &[1, STATE_VERSION];

/// The `attn` word.
pub const ATTN: u32 = 0x0000_0200;
/// The primary opcode of the environment-escape family the machine interprets.
pub const ESCAPE_MAJOR: u32 = 60;

/// The MSR bits cleared on interrupt entry, per the architecture: its per-interrupt table
/// clears `IR`, `DR`, `FE0`, `FE1`, `EE` and `RI`, and its text clears `BE`, `FP`, `PMM`, `PR`
/// and `SE` as well.  `LE` is copied from
/// `ILE`, which this model does not implement and the guest never sets, so copying reduces
/// to clearing.
///
/// NOT altered, and so absent here: `TA` (the text says so), `ME` (the table's own column),
/// `US` (left alone in tags active mode) and `HV`, which nothing we have
/// establishes for AS.  `SF` is SET, by [`MSR_INTERRUPT_SET`].
///
/// The table gives this same row to Data Storage, Instruction Storage, External, Alignment,
/// Program, FP Unavailable, Decrementer and System Call.  System Reset, Machine Check and
/// System Call Vectored differ; this model delivers none of them.
///
/// Clearing `RI` matters: it is the bit the architecture's programming note tells the operating
/// system to read to decide whether the interrupt is recoverable.
pub const MSR_INTERRUPT_CLEAR: u64 = msr::IR
    | msr::DR
    | msr::EE
    | msr::PR
    | msr::FP
    | msr::FE0
    | msr::SE
    | msr::BE
    | msr::FE1
    | msr::PMM
    | msr::RI
    | msr::LE;

/// The MSR bits set on interrupt entry: `SF`.
pub const MSR_INTERRUPT_SET: u64 = msr::SF;

/// The cache line `dcbz` zeroes at reset, in bytes: the modelled processor's data-cache line.
pub const DCBZ_LINE: u64 = 32;
/// The cache lines `dcbz` can zero: a power of two from the doubleword it zeroes a line by to a
/// page, so that a line never crosses one.
pub const DCBZ_LINES: std::ops::RangeInclusive<u64> = 8..=crate::mem::PAGE_SIZE;

/// A memory-mapped I/O handler: `(real, size, is_store, value, step, pc real) -> load value`.
///
/// `pc real` is the real address of the instruction making the access -- the one executing,
/// not the last one the host was called out for.  A device that ledgers its accesses needs it
/// and cannot read it back: the handler runs inside the interpreter with the CPU borrowed.
pub type MmioHandler = Box<dyn FnMut(u64, u32, bool, u64, u64, u64) -> u64>;

/// Real address ranges whose loads and stores go to a handler instead of memory.
#[derive(Default)]
pub struct Mmio {
    /// `(lo, hi)` half-open ranges.
    pub ranges: Vec<(u64, u64)>,
    pub handler: Option<MmioHandler>,
}

impl Mmio {
    #[inline(always)]
    fn contains(&self, real: u64) -> bool {
        !self.ranges.is_empty() && self.ranges.iter().any(|&(lo, hi)| lo <= real && real < hi)
    }

    /// Whether any byte of `[real, real + len)` is device space.
    #[inline(always)]
    fn overlaps(&self, real: u64, len: u64) -> bool {
        let end = real.wrapping_add(len);
        !self.ranges.is_empty() && self.ranges.iter().any(|&(lo, hi)| lo < end && real < hi)
    }
}

/// The processor.
pub struct Cpu {
    pub regs: Regs,
    pub mem: Memory,
    /// The step count: incremented at the start of every step, including one pre-empted
    /// by an asynchronous interrupt or ended by a fault.  A step ended by an unmapped
    /// real address is not counted, since the machine maps the page and retries it.
    pub steps: u64,
    pub clock: Clock,
    pub tlb: Tlb,
    pub tags: TagStore,
    pub probes: Probes,
    pub host: CalloutLink,
    /// The external interrupt line.
    pub ext_pending: bool,
    pub mmio: Mmio,
    /// The cache line size `dcbz` zeroes, in bytes ([`Cpu::set_dcbz_line`]).
    pub dcbz_line: u64,
    /// The frame the executing instruction was fetched from, with the context that
    /// produced it.  Reported to the host with every trap so a dump can name the word
    /// that ran even after the page has moved.
    pub fetched: Real,
    /// The hint-spin idle recogniser (`crate::idle`); off unless declared.
    /// Not saved.
    pub watch: crate::idle::HintSpinWatch,
    /// The page the last fetch translated (not saved).
    code_page: CodePage,
    /// [`Cpu::run`]'s fast path: while `steps` is below this, every test the loop makes before
    /// an instruction is known to be false -- no stop, no resume, the budget not spent, no
    /// asynchronous interrupt due, no callout but a site's (`CodePage::quiet` answers that) --
    /// so the instruction is fetched and executed without them.  Set by
    /// [`Cpu::refresh_fast_path`]; anything inside a run that can make one of those tests true
    /// sets it to 0, which sends the next instruction down the full path (not saved).
    pub(crate) fast_until: u64,
}

/// The real page a fetch on `page` answers with while the MSR and the translation generation
/// are the ones it was found under: the forms that need no search, and a cached entry whose
/// fetch authority is recorded ([`mmu::fetch_page`]).  `hit`: the answer counts as a cache hit.
#[derive(Clone, Copy, Debug, Default)]
struct CodePage {
    valid: bool,
    hit: bool,
    /// No callout site on this effective page or its real page ([`CalloutLink::page_quiet`]).
    quiet: bool,
    gen: u32,
    page: u64,
    real: u64,
    msr: u64,
}

impl Cpu {
    /// A processor with `ram_size` bytes of RAM at real address 0, at reset.
    pub fn new(ram_size: u64) -> Cpu {
        let mut regs = Regs::new();
        regs.spr[spr::PVR as usize] = PVR;
        let mut cpu = Cpu {
            regs,
            mem: Memory::new(ram_size),
            steps: 0,
            clock: Clock::default(),
            tlb: Tlb::default(),
            tags: TagStore::default(),
            probes: Probes::default(),
            host: CalloutLink::default(),
            ext_pending: false,
            mmio: Mmio::default(),
            dcbz_line: DCBZ_LINE,
            fetched: Real::new(0, XlateCtx { gen: 0, form_bits: 0 }),
            watch: crate::idle::HintSpinWatch::default(),
            code_page: CodePage::default(),
            fast_until: 0,
        };
        cpu.size_tags();
        cpu
    }

    // ------------------------------------------------------------------ clocks

    /// The time base now.
    #[inline(always)]
    pub fn tb(&self) -> u64 {
        self.clock.tb(self.steps)
    }

    /// The time of day now.
    #[inline(always)]
    pub fn tod(&self) -> u64 {
        self.clock.tod(self.steps)
    }

    /// The decrementer now.
    #[inline(always)]
    pub fn dec(&self) -> u64 {
        self.clock.dec(self.steps)
    }

    /// `mtspr DEC`.
    pub fn arm_dec(&mut self, v: u64) {
        let steps = self.steps;
        self.clock.arm_dec(steps, v);
        self.fast_until = 0;
    }

    /// `mfspr SIT`.
    pub fn sit(&mut self) -> u64 {
        let steps = self.steps;
        self.clock.sit(steps)
    }

    /// `mtspr SIT`.
    pub fn arm_sit(&mut self, v: u64) {
        let steps = self.steps;
        self.clock.arm_sit(steps, v);
    }

    // ------------------------------------------------------------ the tag store

    /// Size the tag store over the attached RAM.  There is no off: PowerPC AS keeps a tag
    /// with every quadword of storage, so the only question the machine
    /// gets to answer is how much storage there is.  Called at reset and by
    /// [`Cpu::attach_ram`]; the bits already held are kept.
    pub fn size_tags(&mut self) {
        let ram = self.mem.ram_size();
        self.tags.resize(ram);
    }

    /// Use caller-owned memory as the RAM at real address 0, and cover it with tags.
    ///
    /// # Safety
    /// As for [`crate::mem::Memory::attach_ram`].
    pub unsafe fn attach_ram(&mut self, ptr: *mut u8, len: u64) {
        self.mem.attach_ram(ptr, len);
        self.size_tags();
    }

    /// A host write into real `[real, real + len)`: invalidates any cached translation
    /// the write may have changed and clears the tags it covers.  Returns how many
    /// tagged quadwords were cleared.  The host writes into `mem` itself; this is the
    /// notification that keeps the caches honest.
    pub fn foreign_wrote(&mut self, real: u64, len: u64) -> u64 {
        self.tlb.note_foreign_write(&self.regs, real, len);
        if self.probes.ea.is_armed() && !self.probes.ea.debug.is_empty() {
            // a debugger's real range sees the host's write (its bytes are not written yet)
            let (step, source) = (self.steps, u64::from(self.tags.foreign_source));
            let size = len.min(u64::from(u32::MAX)) as u32;
            self.probes.ea.note_debug(step, 0, 0, crate::probes::access::HOST, real, real, size, source, 0);
        }
        let steps = self.steps;
        self.tags.note_foreign_write(real, len, steps)
    }

    // ---------------------------------------------------------------- translation

    /// The context any translation taken now is valid in.
    #[inline(always)]
    pub fn xlate_ctx(&self) -> XlateCtx {
        XlateCtx::of(&self.regs, self.tlb.generation_for(&self.regs))
    }

    /// Translate `ea` for `access`, as a real address or the trap it raises.
    #[inline(always)]
    pub(crate) fn translate(&mut self, pc: u64, ea: u64, access: Access) -> Result<u64, Trap> {
        match mmu::translate_cached(&self.regs, &mut self.mem, &mut self.tlb, ea, access) {
            Translation::Real(r) => Ok(r),
            x => {
                if x == Translation::SegmentMiss {
                    self.regs.slb.stats.segment_faults += 1;
                }
                Err(mmu::fault(pc, ea, access, x))
            }
        }
    }

    // ---------------------------------------------------------------- loads

    /// Load `size` bytes (1, 2, 4 or 8) at effective address `ea`, zero-extended.
    #[inline(always)]
    pub(crate) fn load(&mut self, pc: u64, ea: u64, size: u32) -> Result<u64, Trap> {
        if size > 1 && (ea & 0xFFF) + size as u64 > 0x1000 {
            return self.load_crossing(pc, ea, size);
        }
        let real = self.translate(pc, ea, Access::Load)?;
        if self.mmio.contains(real) {
            let (steps, site) = (self.steps, self.fetched.addr());
            self.watch.mmio_accesses += 1;
            // a device may raise the external wake-up (`ext_armed`) from its handler
            self.fast_until = 0;
            return match self.mmio.handler.as_mut() {
                Some(h) => Ok(h(real, size, false, 0, steps, site)),
                None => Err(Trap::Unmapped { pc, ea, real, access: Access::Load }),
            };
        }
        let v = self
            .mem
            .read_sized(real, size)
            .map_err(|u| Trap::Unmapped { pc, ea: ea.wrapping_add(u.addr.wrapping_sub(real)), real: u.addr, access: Access::Load })?;
        if self.probes.ea.is_armed() {
            self.note_ea_access(pc, 0, ea, real, size, v, v);
        }
        Ok(v)
    }

    /// A load that crosses a page boundary: each byte is translated on its own, since
    /// two consecutive effective pages are two independent entries with unrelated frames.
    /// A crossing into device space is not modelled, and says so.
    #[cold]
    fn load_crossing(&mut self, pc: u64, ea: u64, size: u32) -> Result<u64, Trap> {
        let mut v: u64 = 0;
        for i in 0..size as u64 {
            let a = ea.wrapping_add(i);
            let real = match mmu::translate_cached(&self.regs, &mut self.mem, &mut self.tlb, a, Access::Load) {
                Translation::Real(r) => r,
                Translation::DirectStore => {
                    return Err(Trap::Unimplemented { pc, word: 0, what: "load crossing a page boundary into direct-store space" })
                }
                x => return Err(mmu::fault(pc, a, Access::Load, x)),
            };
            if self.mmio.contains(real) {
                return Err(Trap::Unimplemented { pc, word: 0, what: "load crossing a page boundary into memory-mapped I/O" });
            }
            let b = self.mem.read_u8(real).map_err(|u| Trap::Unmapped { pc, ea: a, real: u.addr, access: Access::Load })?;
            v = (v << 8) | b as u64;
        }
        if self.probes.ea.is_armed() {
            // reported once, against the first byte's frame, so the log stays one row
            // per instruction
            if let Translation::Real(r0) = mmu::translate_cached(&self.regs, &mut self.mem, &mut self.tlb, ea, Access::Load) {
                self.note_ea_access(pc, 0, ea, r0, size, v, v);
            }
        }
        Ok(v)
    }

    // ---------------------------------------------------------------- stores

    /// The one store choke point: every guest store, whatever its width, comes through
    /// here after translation.  A device range goes to its handler; anything else
    /// clears the tags it covers and writes memory.
    #[inline(always)]
    pub(crate) fn raw_store(&mut self, real: u64, size: u32, v: u64) -> Result<(), crate::mem::Unmapped> {
        if self.mmio.contains(real) {
            let (steps, site) = (self.steps, self.fetched.addr());
            self.watch.mmio_accesses += 1;
            self.fast_until = 0;
            return match self.mmio.handler.as_mut() {
                Some(h) => {
                    h(real, size, true, v, steps, site);
                    Ok(())
                }
                None => Err(crate::mem::Unmapped { addr: real }),
            };
        }
        let (steps, site) = (self.steps, self.fetched.addr());
        self.tags.clear_range(real, size as u64, loss::STORE, steps, site);
        self.mem.write_sized(real, size, v)
    }

    /// Store the low `size` bytes of `v` at effective address `ea`.
    ///
    /// A guest store into the page table does not invalidate the translation cache: the
    /// architecture requires the guest to issue `tlbie`, and every
    /// `tlbie`-class instruction flushes.
    #[inline(always)]
    pub(crate) fn store(&mut self, pc: u64, ea: u64, size: u32, v: u64) -> Result<(), Trap> {
        if size > 1 && (ea & 0xFFF) + size as u64 > 0x1000 {
            return self.store_crossing(pc, ea, size, v);
        }
        let real = self.translate(pc, ea, Access::Store)?;
        if self.probes.ea.is_armed() {
            self.note_ea_store(pc, ea, real, size, v);
        }
        self.raw_store(real, size, v)
            .map_err(|u| Trap::Unmapped { pc, ea: ea.wrapping_add(u.addr.wrapping_sub(real)), real: u.addr, access: Access::Store })
    }

    /// The store half of [`Cpu::load_crossing`].  Every byte is translated and checked
    /// before any is written, so a fault leaves memory as it was.
    #[cold]
    fn store_crossing(&mut self, pc: u64, ea: u64, size: u32, v: u64) -> Result<(), Trap> {
        let mut reals = [0u64; 8];
        for i in 0..size as u64 {
            let a = ea.wrapping_add(i);
            let real = match mmu::translate_cached(&self.regs, &mut self.mem, &mut self.tlb, a, Access::Store) {
                Translation::Real(r) => r,
                Translation::DirectStore => {
                    return Err(Trap::Unimplemented { pc, word: 0, what: "store crossing a page boundary into direct-store space" })
                }
                x => return Err(mmu::fault(pc, a, Access::Store, x)),
            };
            if self.mmio.contains(real) {
                return Err(Trap::Unimplemented { pc, word: 0, what: "store crossing a page boundary into memory-mapped I/O" });
            }
            self.mem.check(real, 1).map_err(|u| Trap::Unmapped { pc, ea: a, real: u.addr, access: Access::Store })?;
            reals[i as usize] = real;
        }
        if self.probes.ea.is_armed() && self.probes.ea.hits(self.steps, 1, ea, reals[0], size) {
            let mut old: u64 = 0;
            for &r in reals.iter().take(size as usize) {
                old = (old << 8) | self.mem.read_u8(r).unwrap_or(0) as u64;
            }
            self.note_ea_access(pc, 1, ea, reals[0], size, old, v);
        }
        for i in 0..size as u64 {
            let shift = 8 * (size as u64 - 1 - i);
            let b = (v >> shift) & 0xFF;
            self.raw_store(reals[i as usize], 1, b)
                .map_err(|u| Trap::Unmapped { pc, ea: ea.wrapping_add(i), real: u.addr, access: Access::Store })?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- byte strings

    /// Read `buf.len()` bytes at `ea` for a string instruction whose range
    /// [`Cpu::precheck`] has passed: one translation per page, not one per byte.  A page
    /// in device space, or an armed EA watch, takes the byte path, so a device and the
    /// watch see the same accesses as before.
    pub(crate) fn load_bytes(&mut self, pc: u64, ea: u64, buf: &mut [u8]) -> Result<(), Trap> {
        let mut done = 0;
        while done < buf.len() {
            let a = ea.wrapping_add(done as u64);
            let n = (buf.len() - done).min((0x1000 - (a & 0xFFF)) as usize);
            let real = self.translate(pc, a, Access::Load)?;
            if self.probes.ea.is_armed() || self.mmio.overlaps(real, n as u64) {
                for i in 0..n {
                    buf[done + i] = self.load(pc, a.wrapping_add(i as u64), 1)? as u8;
                }
            } else {
                self.mem
                    .read(real, &mut buf[done..done + n])
                    .map_err(|u| Trap::Unmapped { pc, ea: a.wrapping_add(u.addr.wrapping_sub(real)), real: u.addr, access: Access::Load })?;
            }
            done += n;
        }
        Ok(())
    }

    /// The store half of [`Cpu::load_bytes`]: per page, one translation, one tag clear
    /// over the range and one copy.
    pub(crate) fn store_bytes(&mut self, pc: u64, ea: u64, buf: &[u8]) -> Result<(), Trap> {
        let mut done = 0;
        while done < buf.len() {
            let a = ea.wrapping_add(done as u64);
            let n = (buf.len() - done).min((0x1000 - (a & 0xFFF)) as usize);
            let real = self.translate(pc, a, Access::Store)?;
            if self.probes.ea.is_armed() || self.mmio.overlaps(real, n as u64) {
                for i in 0..n {
                    self.store(pc, a.wrapping_add(i as u64), 1, buf[done + i] as u64)?;
                }
            } else {
                let (steps, site) = (self.steps, self.fetched.addr());
                self.tags.clear_range(real, n as u64, loss::STORE, steps, site);
                self.mem
                    .write(real, &buf[done..done + n])
                    .map_err(|u| Trap::Unmapped { pc, ea: a.wrapping_add(u.addr.wrapping_sub(real)), real: u.addr, access: Access::Store })?;
            }
            done += n;
        }
        Ok(())
    }

    /// Translate and check every byte of `[ea, ea + len)` for `access` before a
    /// multi-part instruction touches anything, so a fault leaves the machine as it was.
    pub(crate) fn precheck(&mut self, pc: u64, ea: u64, len: u64, access: Access) -> Result<(), Trap> {
        if len == 0 {
            return Ok(());
        }
        let mut a = ea;
        let end = ea.wrapping_add(len);
        loop {
            let real = self.translate(pc, a, access)?;
            let page_end = (a | 0xFFF).wrapping_add(1);
            let chunk_end = if page_end.wrapping_sub(ea) >= len { end } else { page_end };
            let n = chunk_end.wrapping_sub(a);
            if let Err(u) = self.mem.check(real, n) {
                return Err(Trap::Unmapped { pc, ea: a.wrapping_add(u.addr - real), real: u.addr, access });
            }
            if chunk_end == end {
                return Ok(());
            }
            a = chunk_end;
        }
    }

    // ------------------------------------------------------- the EA-keyed watch

    #[cold]
    #[allow(clippy::too_many_arguments)]
    fn note_ea_access(&mut self, pc: u64, kind: u8, ea: u64, real: u64, size: u32, old: u64, new: u64) {
        let (step, pc_real) = (self.steps, self.fetched.addr());
        self.probes.ea.note(step, pc, pc_real, kind, ea, real, size, old, new);
        if self.probes.ea.stop_due {
            // a debugger's stopping range: return before the next instruction
            self.probes.ea.stop_due = false;
            self.host.stop_requested = true;
            self.fast_until = 0;
        }
    }

    /// An `icbi` on `ea`: recorded for a debugger range that takes it.
    #[cold]
    pub(crate) fn note_icbi(&mut self, pc: u64, ea: u64) {
        // the data side's map, searched without the reference bit a guest access would set
        let real = match mmu::form(&self.regs, ea, Access::Load) {
            mmu::EaForm::Er(r) | mmu::EaForm::RealMode(r) => r,
            mmu::EaForm::Hashed | mmu::EaForm::Segmented => mmu::probe(&self.regs, &self.mem, ea, true).unwrap_or(u64::MAX),
            _ => u64::MAX,
        };
        self.note_ea_access(pc, crate::probes::access::ICBI, ea, real, 4, 0, 0);
    }

    /// The store half: read what is there now, then record old and new.  A device
    /// register is not read (that would be a phantom access with side effects).
    #[cold]
    fn note_ea_store(&mut self, pc: u64, ea: u64, real: u64, size: u32, v: u64) {
        if !self.probes.ea.hits(self.steps, 1, ea, real, size) {
            return;
        }
        let old = if self.mmio.contains(real) { 0 } else { self.mem.read_sized(real, size).unwrap_or(0) };
        self.note_ea_access(pc, 1, ea, real, size, old, v);
    }

    // ---------------------------------------------------------------- fetch

    /// Fetch the word at `pc` and record the frame it came from.
    #[inline(always)]
    pub(crate) fn fetch(&mut self, pc: u64) -> Result<(u32, u64), Trap> {
        let c = self.code_page;
        let real = if c.valid
            && c.page == pc >> 12
            && c.msr == self.regs.msr
            && c.gen == self.tlb.generation_for(&self.regs)
            && self.tlb.on
            && !self.tlb.verify
        {
            if c.hit {
                self.tlb.hits += 1;
            }
            c.real | (pc & 0xFFF)
        } else {
            let real = self.translate(pc, pc, Access::Fetch)?;
            self.code_page = match mmu::fetch_page(&self.regs, &self.tlb, pc) {
                Some((real, hit)) => CodePage {
                    valid: true,
                    hit,
                    quiet: self.host.page_quiet(pc >> 12, real >> 12),
                    gen: self.tlb.generation_for(&self.regs),
                    page: pc >> 12,
                    real,
                    msr: self.regs.msr,
                },
                None => CodePage::default(),
            };
            real
        };
        let w = self.mem.read_u32(real).map_err(|u| Trap::Unmapped { pc, ea: pc, real: u.addr, access: Access::Fetch })?;
        self.fetched = Real::new(real, self.xlate_ctx());
        Ok((w, real))
    }

    // ------------------------------------------------------------- interrupts

    /// Take `int`: `SRR0` receives `srr0`, `SRR1` the MSR plus any status
    /// bits, the MSR loses [`MSR_INTERRUPT_CLEAR`], and execution continues at the
    /// vector's E=R form ([`vector::entry`]).  Any reservation is left standing.
    pub fn deliver(&mut self, int: Interrupt, srr0: u64) {
        let old = self.regs.msr;
        let mut saved = old;
        let vec = match int {
            Interrupt::DataStorage { dar, dsisr } => {
                self.regs.spr[spr::DAR as usize] = dar;
                self.regs.spr[spr::DSISR as usize] = dsisr;
                vector::DSI
            }
            Interrupt::InstructionStorage { srr1_status } => {
                saved |= srr1_status;
                vector::ISI
            }
            Interrupt::External => vector::EXTERNAL,
            Interrupt::Alignment { dar } => {
                self.regs.spr[spr::DAR as usize] = dar;
                vector::ALIGNMENT
            }
            Interrupt::Program { srr1_status } => {
                saved |= srr1_status;
                vector::PROGRAM
            }
            Interrupt::FpUnavailable => vector::FP_UNAVAILABLE,
            Interrupt::Decrementer => vector::DECREMENTER,
            Interrupt::SystemCall => vector::SYSTEM_CALL,
        };
        self.regs.spr[spr::SRR0 as usize] = srr0;
        self.regs.spr[spr::SRR1 as usize] = saved;
        self.regs.msr = (old & !MSR_INTERRUPT_CLEAR) | MSR_INTERRUPT_SET;
        self.regs.pc = vector::entry(vec);
        self.fast_until = 0;
    }

    /// The asynchronous interrupts, decided before an instruction executes: the external
    /// line first, then the decrementer (interrupt priorities).  Returns
    /// `true` when one was taken; the step is counted and nothing executed.
    #[inline(always)]
    pub(crate) fn async_delivery(&mut self) -> bool {
        let ee = self.regs.msr & msr::EE != 0;
        if !self.host.delivers_ext && self.ext_pending && ee {
            self.ext_pending = false;
            let pc = self.regs.pc;
            self.deliver(Interrupt::External, pc);
            return true;
        }
        if !self.host.delivers_dec && self.clock.dec_requesting(self.steps) {
            if ee {
                let pc = self.regs.pc;
                if self.clock.trace.enabled {
                    let (d, lr, steps) = (self.dec(), self.regs.lr, self.steps);
                    self.clock.note(ClockEventKind::DecDelivered, d, pc, lr, steps);
                }
                self.clock.dec_delivered();
                self.deliver(Interrupt::Decrementer, pc);
                return true;
            }
            self.clock.stats.dec_masked += 1;
        }
        false
    }

    /// Return from interrupt: the program counter and MSR from a saved pair (`rfid`,
    /// `hrfid`, `rfscv`).  `POW` is never restored; reserved bits are written as zero; in
    /// tags inactive mode `US` reads as zero; a 32-bit-mode target is
    /// truncated; any reservation is lost.
    pub(crate) fn return_from_interrupt(&mut self, pc: u64, m: u64) {
        let mut m = m & !msr::POW & msr::WRITABLE;
        if m & msr::TAG == 0 {
            m &= !msr::US;
        }
        let pc = if m & msr::SF == 0 { pc as u32 as u64 } else { pc };
        self.regs.pc = pc & !3;
        self.regs.msr = m;
        self.fast_until = 0;
        self.regs.reservation = None;
        self.probes.rfi.note_return(self.steps, pc & !3, m);
        self.probes.sc.note_return(pc & !3, self.regs.gpr[3]);
    }

    /// `mtmsr` / `mtmsrd` with `L = 0`: reserved bits written as zero, `HV` kept from the
    /// old value, `US` reserved in tags inactive mode.
    pub(crate) fn write_msr(&mut self, v: u64) {
        let mut v = (v & msr::WRITABLE & !msr::HV) | (self.regs.msr & msr::HV);
        if v & msr::TAG == 0 {
            v &= !msr::US;
        }
        self.regs.msr = v;
        self.fast_until = 0;
    }

    // ---------------------------------------------------------------- stepping

    /// Execute one instruction.  On `Err`, nothing of the instruction has taken effect
    /// except where the variant says so, and `regs.pc` still names it.
    #[inline]
    pub fn step(&mut self) -> Result<(), Trap> {
        self.steps += 1;
        if self.async_delivery() {
            return Ok(());
        }
        let pc = self.regs.pc;
        let (w, _) = match self.fetch(pc) {
            Ok(v) => v,
            Err(t) => {
                // an unfetchable instruction is not a step
                self.steps -= 1;
                return Err(t);
            }
        };
        self.regs.pc = pc.wrapping_add(4) & self.regs.ea_mask();
        match self.execute(pc, Word(w)) {
            Ok(()) => Ok(()),
            Err(t) => {
                self.regs.pc = pc;
                if matches!(t, Trap::Unmapped { .. }) {
                    self.steps -= 1;
                }
                Err(t)
            }
        }
    }

    /// Run until the host is needed: up to `budget` steps, or until a callout condition,
    /// a stop request or a trap.  See [`crate::callout`] for the callout contract.
    pub fn run(&mut self, budget: u64) -> Exit {
        if self.watch.on() {
            self.watch_resume();
        }
        let exit = self.run_laps(budget);
        if self.watch.on() && !matches!(exit, Exit::Idle { .. }) {
            self.watch_leave(&exit);
        }
        exit
    }

    fn run_laps(&mut self, budget: u64) -> Exit {
        let start = self.steps;
        // The host changes the callout sites only between runs: decide the pages again if it did.
        if self.host.refresh_pages() {
            self.code_page = CodePage::default();
        }
        self.fast_until = 0;
        loop {
            if self.steps < self.fast_until {
                // The fast path: everything `full_step` tests before the instruction is false
                // (`refresh_fast_path`), but a site on this page, which only `wants_callout` knows.
                #[cfg(debug_assertions)]
                self.assert_fast_path(start, budget);
                self.steps += 1;
                let pc = self.regs.pc;
                let (w, real) = match self.fetch(pc) {
                    Ok(v) => v,
                    Err(t) => {
                        self.steps -= 1;
                        return Exit::Trapped(t);
                    }
                };
                if !self.code_page.quiet
                    && self.host.wants_callout(self.steps, pc, real, self.regs.gpr[1], self.regs.msr & msr::EE != 0)
                {
                    self.host.resuming = true;
                    self.host.callout_ea = pc;
                    return Exit::Callout { ea: pc, real };
                }
                debug_assert!(
                    !self.code_page.quiet || (!self.host.hot.contains_key(&real) && !self.host.hot_ea.contains(&pc)),
                    "a quiet code page holds a site: pc {pc:#x} real {real:#x}"
                );
                let seen = if self.watch.on() && (self.watch.recording() || w == crate::idle::HINT_LOW) {
                    match self.watch_before(pc, Word(w)) {
                        crate::idle::Before::Serve(deadline) => {
                            //  the hint at the anchor has NOT executed: it runs again, counted
                            //  afresh, once the machine has served the idle
                            self.steps -= 1;
                            let tb = self.tb();
                            self.watch.served_at(tb);
                            return Exit::Idle { pc, deadline };
                        }
                        crate::idle::Before::After(a) => Some(a),
                        crate::idle::Before::Nothing => None,
                    }
                } else {
                    None
                };
                self.regs.pc = pc.wrapping_add(4) & self.regs.ea_mask();
                if let Err(t) = self.execute(pc, Word(w)) {
                    self.regs.pc = pc;
                    if matches!(t, Trap::Unmapped { .. }) {
                        self.steps -= 1;
                    }
                    return Exit::Trapped(t);
                }
                if let Some(a) = seen {
                    self.watch_after(a);
                }
                continue;
            }
            if let Some(exit) = self.full_step(start, budget) {
                return exit;
            }
            self.refresh_fast_path(start, budget);
        }
    }

    /// One turn of the loop with every test made: the stop, the resume, the budget, the
    /// asynchronous interrupts, the callout, the idle watch.  `Some` ends the run.
    #[inline(always)]
    fn full_step(&mut self, start: u64, budget: u64) -> Option<Exit> {
        if self.host.stop_requested {
            self.host.stop_requested = false;
            return Some(Exit::Stopped);
        }
        let pc = self.regs.pc;
        let fresh = !(self.host.resuming && pc == self.host.callout_ea);
        if fresh {
            self.host.resuming = false;
            if self.steps - start >= budget {
                return Some(Exit::Done);
            }
            self.steps += 1;
            if self.async_delivery() {
                if self.watch.on() {
                    self.watch.abandon(crate::idle::Abandon::Interrupt);
                }
                return None;
            }
        }
        let pc = self.regs.pc;
        let (w, real) = match self.fetch(pc) {
            Ok(v) => v,
            Err(t) => {
                if fresh {
                    self.steps -= 1;
                }
                self.host.resuming = false;
                return Some(Exit::Trapped(t));
            }
        };
        if fresh
            && self.host.wants_callout(self.steps, pc, real, self.regs.gpr[1],
                                       self.regs.msr & msr::EE != 0)
        {
            self.host.resuming = true;
            self.host.callout_ea = pc;
            return Some(Exit::Callout { ea: pc, real });
        }
        self.host.resuming = false;
        let seen = if self.watch.on() && (self.watch.recording() || w == crate::idle::HINT_LOW) {
            match self.watch_before(pc, Word(w)) {
                crate::idle::Before::Serve(deadline) => {
                    //  the hint at the anchor has NOT executed: it runs again, counted
                    //  afresh, once the machine has served the idle
                    if fresh {
                        self.steps -= 1;
                    }
                    let tb = self.tb();
                    self.watch.served_at(tb);
                    return Some(Exit::Idle { pc, deadline });
                }
                crate::idle::Before::After(a) => Some(a),
                crate::idle::Before::Nothing => None,
            }
        } else {
            None
        };
        self.regs.pc = pc.wrapping_add(4) & self.regs.ea_mask();
        if let Err(t) = self.execute(pc, Word(w)) {
            self.regs.pc = pc;
            if matches!(t, Trap::Unmapped { .. }) {
                self.steps -= 1;
            }
            return Some(Exit::Trapped(t));
        }
        if let Some(a) = seen {
            self.watch_after(a);
        }
        None
    }

    /// Decide how far the fast path may go: the step below which none of [`Cpu::full_step`]'s
    /// tests can be true -- the budget's end, the callout deadline, the first step the
    /// decrementer could request, the first step of an `r1` trace -- or 0 while one of the
    /// conditions that are not about the step count holds.
    #[inline]
    fn refresh_fast_path(&mut self, start: u64, budget: u64) {
        let h = &self.host;
        let ee = self.regs.msr & msr::EE != 0;
        if h.stop_requested
            || h.resuming
            || h.trace_all
            || h.hot_prev
            || (ee && h.ext_armed.get())
            || (ee && self.ext_pending && !h.delivers_ext)
            || !h.pages_current()
        {
            self.fast_until = 0;
            return;
        }
        // `steps` before the increment: the budget is tested on it; the deadline, the
        // decrementer and the trace on the count after it
        let mut until = start.saturating_add(budget).min(h.deadline.saturating_sub(1));
        if h.trace_r1_seg != 0 {
            until = until.min(h.trace_r1_from.saturating_sub(1));
        }
        if !h.delivers_dec {
            until = until.min(self.clock.dec_quiet_until().saturating_sub(1));
        }
        self.fast_until = until;
    }

    /// The fast path's promise, checked in debug builds before every instruction it takes: each
    /// test [`Cpu::full_step`] would have made is false.
    #[cfg(debug_assertions)]
    fn assert_fast_path(&self, start: u64, budget: u64) {
        let h = &self.host;
        let s1 = self.steps + 1;
        let ee = self.regs.msr & msr::EE != 0;
        assert!(!h.stop_requested, "fast path with a stop requested");
        assert!(!h.resuming, "fast path while resuming");
        assert!(self.steps - start < budget, "fast path past the budget");
        assert!(!(!h.delivers_ext && self.ext_pending && ee), "fast path with the external line up");
        assert!(h.delivers_dec || !self.clock.dec_requesting(s1), "fast path with the decrementer requesting at {s1}");
        assert!(!h.trace_all, "fast path while tracing");
        assert!(s1 < h.deadline, "fast path at the deadline");
        assert!(!(h.ext_armed.get() && ee), "fast path with the external wake-up armed");
        assert!(!h.hot_prev, "fast path after a hot instruction");
        assert!(!(h.trace_r1_seg != 0 && s1 >= h.trace_r1_from), "fast path during an r1 trace");
        assert!(h.pages_current(), "fast path with the callout sites changed under it");
    }
}

impl Cpu {
    /// Declare the cache line `dcbz` zeroes, `bytes` wide; a line it cannot zero (a power of two
    /// in [`DCBZ_LINES`]) is refused and the line kept.
    pub fn set_dcbz_line(&mut self, bytes: u64) -> Result<(), String> {
        if !(bytes.is_power_of_two() && DCBZ_LINES.contains(&bytes)) {
            return Err(format!(
                "dcbz zeroes a cache line of a power of two from {} to {} bytes, not {bytes}",
                DCBZ_LINES.start(),
                DCBZ_LINES.end()
            ));
        }
        self.dcbz_line = bytes;
        Ok(())
    }
}

// -- the state file (`solstice_formats::state`)

impl Cpu {
    /// The processor's state, all but its memory (`Memory::save_state`) and its MMIO handler (a
    /// closure the machine installs): registers, the step count, the clocks, the translation
    /// cache, the tag store, the instruments, the host link, and (from [`STATE_VERSION`] 2) the
    /// segment lookaside buffer.
    pub fn save_state(&self, w: &mut solstice_formats::state::Writer) {
        self.save_state_at(w, STATE_VERSION)
    }

    /// [`Cpu::save_state`] as version `version` laid it out: version 1 has no SLB, no cache meter
    /// and no per-mode generations.
    pub fn save_state_at(&self, w: &mut solstice_formats::state::Writer, version: u16) {
        w.put(&self.regs);
        w.u64(self.steps);
        w.put(&self.clock);
        w.put(&self.tlb);
        w.put(&self.tags);
        w.put(&self.probes);
        self.host.save_state(w);
        w.bool(self.ext_pending);
        w.u64(self.dcbz_line);
        w.put(&self.fetched);
        if version >= 2 {
            w.put(&self.regs.slb);
            w.put(&self.tlb.meter);
            w.put(&self.tlb.mode_generations());
        }
    }

    /// The state [`Cpu::save_state`] wrote, read over this processor.
    pub fn load_state(&mut self, r: &mut solstice_formats::state::Reader) -> Result<(), solstice_formats::state::StateError> {
        self.load_state_at(r, STATE_VERSION)
    }

    /// The state [`Cpu::save_state`] wrote at `version` (one of [`STATE_VERSIONS_READ`]).  A
    /// version 1 state has no SLB: the machine it was saved from never translated through one,
    /// and it is read with every entry invalid.
    pub fn load_state_at(&mut self, r: &mut solstice_formats::state::Reader, version: u16) -> Result<(), solstice_formats::state::StateError> {
        self.regs = r.get()?;
        self.steps = r.u64()?;
        self.clock = r.get()?;
        self.tlb = r.get()?;
        self.tags = r.get()?;
        self.probes = r.get()?;
        self.host.load_state(r)?;
        self.ext_pending = r.bool()?;
        self.dcbz_line = r.u64()?;
        self.fetched = r.get()?;
        if version >= 2 {
            self.regs.slb = r.get()?;
            self.tlb.meter = r.get()?;
            self.tlb.set_mode_generations(r.get()?);
        } else {
            self.regs.slb = crate::slb::Slb::default();
        }
        self.code_page = CodePage::default();
        self.fast_until = 0;
        Ok(())
    }
}
