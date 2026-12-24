//! The processor's state in the machine's state file: [`State`] and every type it holds in the
//! encoding of `solstice_formats::state`.  A tagged enum writes its variant's index first; main
//! storage is one length-prefixed run of bytes.

use solstice_formats::state::{Reader, State as Persist, StateError, Writer};
use solstice_formats::{state_enum, state_struct};

use super::ring::RingEntry;
use super::state::State;
use super::{FratEntry, HlicLayout, HoldLayout, Inbound, InsnClock, MachineCheckMode, Posted, TaskTimer, TodClock};
use crate::address::{Arch, RealAddress, Step, Tde, VirtualAddress};
use crate::decode::types::Cc;

impl Persist for VirtualAddress {
    fn put(&self, w: &mut Writer) {
        w.u64(self.bits());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(VirtualAddress::new(r.u64()?))
    }
}

impl Persist for RealAddress {
    fn put(&self, w: &mut Writer) {
        w.u32(self.bits());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(RealAddress::new(r.u32()?))
    }
}

impl Persist for Tde {
    fn put(&self, w: &mut Writer) {
        self.0.put(w);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Tde(r.get()?))
    }
}

impl Persist for Step {
    fn put(&self, w: &mut Writer) {
        w.u64(self.0);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(Step(r.u64()?))
    }
}

impl Persist for Cc {
    fn put(&self, w: &mut Writer) {
        w.u8(self.bits());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        match r.u8()? {
            n @ 0..=3 => Ok(Cc::new(n)),
            _ => Err(r.error("a condition code past 3")),
        }
    }
}

impl Persist for InsnClock {
    fn put(&self, w: &mut Writer) {
        w.u64(self.rate());
        w.u64(self.carry());
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let (rate, carry) = (r.u64()?, r.u64()?);
        Ok(InsnClock::with_carry(rate, carry))
    }
}

impl Persist for TaskTimer {
    fn put(&self, w: &mut Writer) {
        match self {
            TaskTimer::Stopped(v) => {
                w.u8(0);
                w.u64(*v);
            }
            TaskTimer::Running { zero_at } => {
                w.u8(1);
                zero_at.put(w);
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        match r.u8()? {
            0 => Ok(TaskTimer::Stopped(r.u64()?)),
            1 => Ok(TaskTimer::Running { zero_at: r.get()? }),
            _ => Err(r.error("not a task timer")),
        }
    }
}

impl Persist for Inbound {
    fn put(&self, w: &mut Writer) {
        match self {
            Inbound::Message { unit, function, src, ua, data } => {
                w.u8(0);
                w.put(&(*unit, *function, *src, *ua, *data));
            }
            Inbound::RequestEnd { va, id, blob, status } => {
                w.u8(1);
                w.put(&(*va, *id, *blob, *status));
            }
            Inbound::Request { queue, bus, ua, src, data } => {
                w.u8(2);
                w.put(&(*queue, *bus, *ua, *src, *data));
            }
            Inbound::SynchronousEnd { va, id, blob, status } => {
                w.u8(3);
                w.put(&(*va, *id, *blob, *status));
            }
        }
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(match r.u8()? {
            0 => {
                let (unit, function, src, ua, data) = r.get()?;
                Inbound::Message { unit, function, src, ua, data }
            }
            1 => {
                let (va, id, blob, status) = r.get()?;
                Inbound::RequestEnd { va, id, blob, status }
            }
            2 => {
                let (queue, bus, ua, src, data) = r.get()?;
                Inbound::Request { queue, bus, ua, src, data }
            }
            3 => {
                let (va, id, blob, status) = r.get()?;
                Inbound::SynchronousEnd { va, id, blob, status }
            }
            _ => return Err(r.error("not a posted bus event")),
        })
    }
}

impl Persist for RingEntry {
    fn put(&self, w: &mut Writer) {
        w.put(&(self.step, self.at, self.task, self.raw()));
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let (step, at, task, raw) = r.get()?;
        Ok(RingEntry::new(step, at, task, raw))
    }
}

state_enum!(Arch { As400, S38 });
state_enum!(MachineCheckMode { Normal, Handling });
state_enum!(HoldLayout { Undecided, V2R1, V2R3, V3, S38 });
state_enum!(FratEntry { Ten, Eight });
state_struct!(Posted { due, what });
use super::s38vat::S38Vat;
state_struct!(S38Vat { ht_va, ht, ht_mask, pd_va, pd, pd_last, narrow });
state_struct!(HlicLayout { hash_table, hash_entries, spare_messages, frame_word_shift });
state_struct!(TodClock { time, epoch, synced, it2, it2_rep, task, clkcmp, insn, reference, lead } skip { pace = super::HostPace::default(), skew = 0, host = None });

/// The state but main store, field by field in declaration order: the processor's
/// `save_state` (main store follows as `save_store`, one run of bytes).
pub(crate) fn put_without_store(s: &State, w: &mut Writer) {
    w.put(&s.arch);
    w.put(&s.b);
    w.put(&s.f);
    w.put(&s.cc);
    w.put(&s.iar);
    w.put(&s.ilc);
    w.put(&s.ctl);
    w.put(&s.disp_enabled);
    w.put(&s.machine_check);
    w.put(&s.cur);
    w.put(&s.clock);
    w.put(&s.steps);
    w.put(&s.switches);
    w.put(&s.tags);
    w.put(&s.any_tag);
    w.put(&s.hlic);
    w.put(&s.hlic_next);
    w.put(&s.pending);
    w.put(&s.next_due);
    w.put(&s.bus_look);
    w.put(&s.bus_waits);
    w.put(&s.msg_va);
    w.put(&s.q_va);
    w.put(&s.tde_va);
    w.put(&s.srq_resume);
    w.put(&s.wait_acc);
    w.put(&s.wait_mark);
    w.put(&s.chg);
    w.put(&s.lbchg);
    w.put(&s.refb);
    w.put(&s.fault_span);
    w.put(&s.hold_layout);
    w.put(&s.frat_entry);
    w.put(&s.ca);
    w.put(&s.ring);
    w.put(&s.ipc);
}

/// The state [`put_without_store`] wrote, its main store empty (a struct literal reads in source
/// order).
pub(crate) fn get_without_store(r: &mut Reader) -> Result<State, StateError> {
    Ok(State {
        arch: r.get()?,
        b: r.get()?,
        f: r.get()?,
        cc: r.get()?,
        iar: r.get()?,
        ilc: r.get()?,
        ctl: r.get()?,
        disp_enabled: r.get()?,
        machine_check: r.get()?,
        cur: r.get()?,
        clock: r.get()?,
        steps: r.get()?,
        switches: r.get()?,
        tags: r.get()?,
        any_tag: r.get()?,
        hlic: r.get()?,
        hlic_next: r.get()?,
        pending: r.get()?,
        next_due: r.get()?,
        bus_look: r.get()?,
        bus_waits: r.get()?,
        msg_va: r.get()?,
        q_va: r.get()?,
        tde_va: r.get()?,
        srq_resume: r.get()?,
        wait_acc: r.get()?,
        wait_mark: r.get()?,
        chg: r.get()?,
        lbchg: r.get()?,
        refb: r.get()?,
        fault_span: r.get()?,
        hold_layout: r.get()?,
        frat_entry: r.get()?,
        ca: r.get()?,
        ring: r.get()?,
        ipc: r.get()?,
        ram: Vec::new(),
    })
}

/// The whole state: [`put_without_store`], then main store, one run of bytes -- what the
/// processor's `save_state` and `save_store` write one after the other.
impl Persist for State {
    fn put(&self, w: &mut Writer) {
        put_without_store(self, w);
        w.bytes(&self.ram);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        let mut s = get_without_store(r)?;
        s.ram = r.bytes()?.to_vec();
        Ok(s)
    }
}

/// The System/38's state beside [`State`], field by field in declaration order.
impl Persist for super::state::S38State {
    fn put(&self, w: &mut Writer) {
        w.put(&self.ou_waiting);
        w.put(&self.io_rars);
        w.put(&self.ou_ended);
        w.put(&self.vat);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(super::state::S38State { ou_waiting: r.get()?, io_rars: r.get()?, ou_ended: r.get()?, vat: r.get()? })
    }
}

impl Persist for super::Bstat {
    fn put(&self, w: &mut Writer) {
        w.u16(self.0);
    }
    fn get(r: &mut Reader) -> Result<Self, StateError> {
        Ok(super::Bstat(r.u16()?))
    }
}
