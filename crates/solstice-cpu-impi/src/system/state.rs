//! The system processor's state between two instructions, as one plain value ([`State`]):
//! everything an instruction's result depends on -- the registers and the condition code, the
//! time of day, the timers and the instruction clock, main store and its pointer tags, the
//! float registers, the hash table and HLIC's ring, the posted work, the address maps VLIC
//! relies on (messages, queues, TDEs, SVL modes), the wait-state time, the change,
//! lookaside-change and reference bits, the hold layout, the computational attributes -- and
//! the ring of instructions started.
//!
//! [`SysImpi::state`] gives it, [`SysImpi::restore`] takes it back over a processor built on a
//! main store of the same size.  How it is encoded, marked and filed is the machine's: the
//! processor holds no encoding of it.
//!
//! **Not here** (they start empty at a resume, as at an IPL): the observers' records, the
//! trace, and the address compare facility (SACM; reset at a resume).

use solstice_formats::state::StateError;
use crate::address::{FrameSet, Tde, VirtualAddress};

use super::ring::RingEntry;
use super::{hold, real, Bus, HlicLayout, Observer, Posted, SysImpi, TodClock};

/// The processor's state between two instructions.  Maps are given as sorted pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The architecture the processor follows.
    pub arch: crate::address::Arch,
    /// Base registers B0-BF.
    pub b: [u64; 16],
    /// Floating-point registers F0-FF.
    pub f: [u64; 16],
    pub cc: crate::decode::types::Cc,
    pub iar: u16,
    /// The current instruction's length.
    pub ilc: u8,
    /// The current TDE's control byte +0xC, as latched at dispatch.
    pub ctl: u8,
    pub disp_enabled: bool,
    /// Whether a machine check is being handled.
    pub machine_check: super::MachineCheckMode,
    /// The current TDE's real address; `None` = the wait state.
    pub cur: Option<crate::address::Tde>,
    /// The time of day, the timers, the instruction clock and the reference followed.
    pub clock: TodClock,
    pub steps: u64,
    /// The task switches the dispatcher made.
    pub switches: u64,
    /// Main store (its length is the main store size) and its pointer tags, one bit per
    /// quadword; `any_tag`: some quadword has been tagged.
    pub ram: Vec<u8>,
    pub tags: Vec<u64>,
    pub any_tag: bool,
    /// Where HLIC keeps its tables, and the spare message slot the next receive buffer comes from.
    pub hlic: HlicLayout,
    pub hlic_next: u64,
    /// The bus events posted and not yet taken, the step the earliest is due at, and the step
    /// after whose instruction the bus looks (`u64::MAX` = never).
    pub pending: Vec<Posted>,
    pub next_due: u64,
    pub bus_look: u64,
    /// The tasks waiting in a synchronous bus operation for its end: (TDE real address, op block).
    pub bus_waits: Vec<(u64, VirtualAddress, bool)>,
    /// SRM real address -> the address it was sent with.
    pub msg_va: Vec<(u64, u64)>,
    /// Queue/counter real address -> the address an instruction named it by.
    pub q_va: Vec<(u64, u64)>,
    /// TDE real address -> the address VLIC gave EQTDE.
    pub tde_va: Vec<(u64, u64)>,
    /// Busy SRQ real address -> where its owner's suspended access resumes.
    pub srq_resume: Vec<(u64, u8)>,
    /// The wait-state time (STWST): the sum, and the TOD the current stretch began.
    pub wait_acc: u64,
    pub wait_mark: Option<u64>,
    /// The change, lookaside-change and reference bits, one per frame, as words
    /// ([`FrameSet::words`]).
    pub chg: Vec<u64>,
    pub lbchg: Vec<u64>,
    pub refb: Vec<u64>,
    /// The pages past the faulting one the last address-translation exception's access covers.
    pub fault_span: u16,
    pub hold_layout: hold::HoldLayout,
    pub frat_entry: super::FratEntry,
    /// The computational-attributes word.
    pub ca: u32,
    /// The instructions last started, oldest first.
    pub ring: Vec<RingEntry>,
    /// The address of the instruction executing.
    pub ipc: u64,
}

fn sorted<K: Ord + Copy, V: Copy>(m: &std::collections::HashMap<K, V>) -> Vec<(K, V)> {
    let mut v: Vec<(K, V)> = m.iter().map(|(k, v)| (*k, *v)).collect();
    v.sort_unstable_by_key(|e| e.0);
    v
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The processor's state now (between two instructions; never with a halt pending).
    pub fn state(&self) -> State {
        let c = &self.cpu;
        let (tags, any_tag) = c.mem.tag_words();
        State {
            arch: c.arch,
            b: c.b,
            f: c.f,
            cc: c.cc,
            iar: c.iar,
            ilc: c.ilc,
            ctl: c.ctl,
            disp_enabled: c.disp_enabled,
            machine_check: c.machine_check,
            cur: c.cur,
            clock: c.clock.clone(),
            steps: c.steps,
            switches: self.switches,
            ram: c.mem.ram().to_vec(),
            tags: tags.to_vec(),
            any_tag,
            hlic: c.hlic,
            hlic_next: c.hlic_next,
            pending: c.pending.clone(),
            next_due: c.next_due,
            bus_look: c.bus_look,
            bus_waits: c.bus_waits.iter().map(|(t, b, k)| (u64::from(t.address()), *b, *k)).collect(),
            msg_va: sorted(&c.msg_va),
            q_va: sorted(&c.q_va),
            tde_va: sorted(&c.tde_va),
            srq_resume: sorted(&c.srq_resume),
            wait_acc: c.wait_acc,
            wait_mark: c.wait_mark,
            chg: c.chg.words().to_vec(),
            lbchg: c.lbchg.words().to_vec(),
            refb: c.refb.words().to_vec(),
            fault_span: c.fault_span,
            hold_layout: c.hold_layout,
            frat_entry: c.frat_entry,
            ca: c.ca,
            ring: self.ring.iter().copied().collect(),
            ipc: self.ipc,
        }
    }

    /// `s` over this processor (built over a main store of the same size).  The ring keeps the
    /// capacity this processor was given and the saved run's newest entries.
    pub fn restore(&mut self, s: State) -> Result<(), StateError> {
        let frames = (self.cpu.ms / 512) as usize;
        if s.ram.len() as u64 != self.cpu.ms {
            return Err(StateError(format!("the state's main store is {} MB, this machine's {} MB", s.ram.len() >> 20, self.cpu.ms >> 20)));
        }
        let bits = |words, what| FrameSet::from_words(frames, words).ok_or(StateError(format!("the state's {what} bits are not this main store's")));
        let chg = bits(s.chg, "change")?;
        let lbchg = bits(s.lbchg, "lookaside change")?;
        let refb = bits(s.refb, "reference")?;
        self.cpu.mem.restore(&s.ram, s.tags, s.any_tag)?;
        let c = &mut self.cpu;
        c.set_arch(s.arch);
        c.b = s.b;
        c.f = s.f;
        c.cc = s.cc;
        c.iar = s.iar;
        c.ilc = s.ilc;
        c.ctl = s.ctl;
        c.disp_enabled = s.disp_enabled;
        c.machine_check = s.machine_check;
        c.cur = s.cur;
        c.clock = s.clock;
        // where the task interval timer stands is not kept: a resume takes it from the timer
        c.task_timer_above = c.clock.task.at_or_above_zero(c.clock.time);
        c.steps = s.steps;
        c.hlic = s.hlic;
        c.hlic_next = s.hlic_next;
        c.pending = s.pending;
        c.next_due = s.next_due;
        c.bus_look = s.bus_look;
        c.bus_waits = s.bus_waits.into_iter().map(|(t, b, k)| (Tde(real(t)), b, k)).collect();
        c.msg_va = s.msg_va.into_iter().collect();
        c.q_va = s.q_va.into_iter().collect();
        c.tde_va = s.tde_va.into_iter().collect();
        c.srq_resume = s.srq_resume.into_iter().collect();
        c.wait_acc = s.wait_acc;
        c.wait_mark = s.wait_mark;
        c.chg = chg;
        c.lbchg = lbchg;
        c.refb = refb;
        c.tlb.flush(super::tlb::Flush::Restore);
        c.fault_span = s.fault_span;
        c.hold_layout = s.hold_layout;
        c.frat_entry = s.frat_entry;
        c.ca = s.ca;
        self.switches = s.switches;
        let cap = self.ring.capacity();
        self.ring = super::ring::Ring::with_capacity(cap);
        s.ring.into_iter().for_each(|e| self.ring.record(e));
        self.ipc = s.ipc;
        // an exception the task has yet to take is in its TDE
        self.cpu.task_timer_owed = self.task_timer_owed(self.cpu.cur.map(Tde::address));
        self.pending_halt = None;
        Ok(())
    }
}

/// The System/38 processor's state beside [`State`]: what its OU tasks and its translator hold
/// between two instructions.  A separate value, so that the AS/400's state keeps its encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S38State {
    /// The OU tasks whose FOB is pending at the device: (TDE, the QCT's SRC).
    pub ou_waiting: Vec<(Tde, crate::address::RealAddress)>,
    /// The I/O resolved address registers (SC21 p.7-34), as AOBs loaded them.
    pub io_rars: Vec<Option<VirtualAddress>>,
    /// The OU tasks whose pending FOB the device ended while a page fault kept the ORE from
    /// completing: (TDE, how far it got, its status).
    pub ou_ended: Vec<(Tde, bool, u16)>,
    /// The translator's tables as latched at the IMPL (SC21 p.8-4).
    pub vat: Option<super::s38vat::S38Vat>,
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The System/38's state now, beside [`SysImpi::state`] (between two instructions: no
    /// channel fault or HMC CRE is in hand then).
    pub fn s38_state(&self) -> S38State {
        let c = &self.cpu;
        S38State {
            ou_waiting: c.ou_waiting.clone(),
            io_rars: c.io_rars.clone(),
            ou_ended: c
                .ou_ended
                .iter()
                .map(|(t, k)| match k {
                    super::s38::Kept::Ended(b) => (*t, false, b.0),
                    super::s38::Kept::Final(b) => (*t, true, b.0),
                })
                .collect(),
            vat: c.s38_vat,
        }
    }

    /// `s` over this processor, after [`SysImpi::restore`].
    pub fn restore_s38(&mut self, s: S38State) -> Result<(), StateError> {
        if s.io_rars.len() != self.cpu.io_rars.len() {
            return Err(StateError(format!("the state has {} I/O resolved address registers, this processor {}", s.io_rars.len(), self.cpu.io_rars.len())));
        }
        let c = &mut self.cpu;
        c.ou_waiting = s.ou_waiting;
        c.io_rars = s.io_rars;
        c.ou_ended = s
            .ou_ended
            .into_iter()
            .map(|(t, last, b)| (t, if last { super::s38::Kept::Final(super::Bstat(b)) } else { super::s38::Kept::Ended(super::Bstat(b)) }))
            .collect();
        c.s38_vat = s.vat;
        c.ou_fault = None;
        c.hmc_cre = false;
        c.tlb.flush(super::tlb::Flush::Restore);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::NoBus;
    use super::*;
    use crate::address::{Frame, RealAddress};

    fn layout(hash_table: u32, hash_entries: u64, spare_messages: u32) -> HlicLayout {
        HlicLayout { hash_table: RealAddress::new(hash_table), hash_entries, spare_messages: RealAddress::new(spare_messages), frame_word_shift: 0 }
    }

    #[test]
    fn a_processor_restored_from_its_state_gives_the_same_state() {
        let mut a = SysImpi::from_image(vec![0; 1 << 20], layout(0x8000, 64, 0x9000), NoBus);
        a.cpu.b[3] = 0xA001_C700_0200;
        a.cpu.f[5] = 0x4010_0000_0000_0000;
        a.cpu.steps = 12345;
        a.cpu.mem.put(RealAddress::new(0x4000), &[1, 2, 3, 4]);
        a.cpu.mem.set_tag(RealAddress::new(0x4000), true);
        a.cpu.chg.insert(Frame::new(70));
        a.cpu.q_va.insert(0x123400, 0x0000_0012_3400);
        a.cpu.clock.follow(7);
        a.set_arch(crate::address::Arch::S38);
        let s = a.state();
        let mut b = SysImpi::from_image(vec![0; 1 << 20], layout(0x4000, 16, 0x5000), NoBus);
        b.restore(s.clone()).unwrap();
        assert_eq!(b.state(), s);
        assert_eq!(b.cpu.steps, 12345);
        assert_eq!(b.arch(), crate::address::Arch::S38);
        assert!(b.cpu.mem.tag(RealAddress::new(0x4000)));
        assert_eq!(&b.cpu.mem.ram()[0x4000..0x4004], &[1, 2, 3, 4]);
        assert_eq!(b.cpu.clock.reference, Some(a.cpu.clock.time));
    }

    #[test]
    fn a_state_of_another_main_store_size_is_refused() {
        let a = SysImpi::from_image(vec![0; 1 << 20], layout(0x8000, 64, 0x9000), NoBus);
        let mut b = SysImpi::from_image(vec![0; 2 << 20], layout(0x8000, 64, 0x9000), NoBus);
        assert!(b.restore(a.state()).unwrap_err().0.contains("main store"));
    }

    /// The System/38's OU tasks, I/O registers and translator tables are saved beside the state
    /// and read back over another processor as they were.
    #[test]
    fn the_s38_state_saves_and_reads_back_over_another_processor() {
        use solstice_formats::state::{Reader, Writer};
        let mut a = SysImpi::from_image(vec![0; 1 << 20], layout(0, 1, 0), NoBus);
        a.cpu.ou_waiting.push((Tde(RealAddress::new(0x8C00)), RealAddress::new(0x0450)));
        a.cpu.io_rars[3] = Some(VirtualAddress::new(0x0000_0100_A000));
        a.cpu.ou_ended.push((Tde(RealAddress::new(0x8D00)), super::super::s38::Kept::Final(super::super::Bstat(0x0100))));
        a.cpu.s38_vat = Some(super::super::s38vat::S38Vat {
            ht_va: VirtualAddress::new(0x0000_0100_8000),
            ht: RealAddress::new(0x8000),
            ht_mask: 0x3F,
            pd_va: VirtualAddress::new(0x0000_0100_9000),
            pd: RealAddress::new(0x9000),
            pd_last: 0x7FF,
            narrow: true,
        });
        let mut w = Writer::new();
        w.put(&a.s38_state());
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes, "S38P");
        let read: S38State = r.get().unwrap();
        r.finish().unwrap();
        let mut b = SysImpi::from_image(vec![0; 1 << 20], layout(0, 1, 0), NoBus);
        b.restore_s38(read).unwrap();
        assert_eq!(b.s38_state(), a.s38_state());
        let mut short = b.s38_state();
        short.io_rars.pop();
        assert!(b.restore_s38(short).unwrap_err().0.contains("I/O resolved address registers"));
    }
}
