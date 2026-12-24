//! The System/38's machine interface on the processor (`Arch::S38`): what SC21-9037-03 gives an
//! IMP program that the CISC AS/400 replaced.
//!
//! **Operational-unit tasks** (SC21 p.3-1, 5-8, 7-2..7-8).  An I/O manager (an ordinary IMP
//! task) drives a device by SENDMing an ORE (operation request element, an SRM with key length
//! 4) to the device's OUQ.  The OU task is an *HMC procedure*: a TDE whose status bit 1 (+2C,
//! 0x40) is on, dispatched from the TDQ like any task but running microcode, not IMP
//! instructions; its IAR field is a control-store address (CSAR) the processor keeps and does
//! not use.  Its base registers are set by the IOM (p.7-8): B(A) the IOM's response queue
//! (IOMQ), B(D) the QCT, B(E) the OUQ, B(F) the search key's address; R(9) = `D0` then `B`
//! and the key control (the RECM search type) in its low nibble.  One step of such a task is
//! one unit of the OU procedure:
//!
//! ```text
//! RECEIVE   RECM the OUQ (B(E)), key at B(F), search R(9) & F  -> ORE in B(B)    [or wait on the OUQ]
//! EXECUTE   the OB at ORE+10: a FOB/AOB/LOB/MOB to the Channel; a POB runs its operation
//!           program (+A) to the OB marked end-of-program, its current OB at POB+2 and B(C)
//! COMPLETE  BSTAT -> ORE+E; a SENDMW'd ORE (descriptor bit 6) wakes the TDE at ORE+7A and
//!           both bit 6s go off (p.10-341), any other is SENDMed to the IOMQ (B(A))
//! ```
//!
//! A FOB the device cannot end at once (a console Read Modified waits for the operator) is
//! *pending*: the task marks TDE+C6 (bytes "reserved for HMC", p.5-9) 01, keeps the ORE in B(B)
//! and the FOB in B(C), and waits on the SRC in its QCT (B(D)+10, p.7-31: "an SRC the I/O event
//! handler SENDCs to dispatch the OU task").  When the machine's device has the answer it calls
//! [`SysImpi::channel_event`], which SENDCs that SRC as the I/O event handler would; the task,
//! dispatched again, takes the count, asks the channel (`Channel::poll`) and completes the
//! ORE.  The QCT event stack itself is not modelled (the channel keeps what the event says).
//!
//! B(B) and B(C) holding the current ORE and OB is the reading chosen here (p.7-8 marks them
//! reserved; Fig. 7-5 part 4 says the addresses "are stored in OU task base registers").
//!
//! **An OU task's page fault** (SC21 p.6-10, 6-4): a data page a FOB names not in main storage
//! is the task's own address translation exception, presented to the IMP exception handler
//! through an HMC procedure CRE (status bit 1); the TDE runs the handler as IMP code and SVX
//! from that CRE makes it an HMC procedure again, which runs the held ORE once more from its
//! checkpoint (the POB's current OB).  Any other exception in an OU task stops the run.
//!
//! Not modelled: the QCT and its event stack, the I/O RARs and the I/O event handler (a FOB
//! completes within the step), the I/O RAR resolution of virtual data addresses.

use super::channel::{Bstat, ChannelIo, ChannelStop, Fob, FobEnd, ObType, OperationBlock};
use super::observe::Observer;
use super::view::List;
use super::{check, Access, Bus, Fault, SysImpi, R};
use crate::address::{Arch, RealAddress, Step, Tde, VirtualAddress};
use crate::decode::types::Reg;

/// The I/O resolved address registers modelled (SC21 p.7-34: 256 on the 5381, 384 on the 5382).
pub(crate) const IO_RARS: usize = 384;

/// The most OBs one operation program runs before the OU task calls it a loop.
const PROGRAM_LIMIT: usize = 4096;
/// The OU task's state byte, in its TDE's bytes reserved for HMC (SC21 p.5-9): 00 receiving,
/// [`FOB_PENDING`] a FOB pending at the device.
const OU_STATE: u32 = 0xC6;
const FOB_PENDING: u8 = 0x01;
/// The task holds the ORE in B(B) (received, not yet completed): dispatched again after an
/// exception it runs that ORE from its checkpoint (SC21 p.6-10) instead of receiving another.
const ORE_HELD: u8 = 0x02;

/// How far an OU task got with a pending FOB the device ended before a page fault stopped it
/// ([`Cpu::ou_ended`]): the device's status, the rest of the ORE (an operation program's next
/// OBs, the completion) still to do; or the ORE's final status, only its return to the IOM left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Ended(Bstat),
    Final(Bstat),
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The task running when it is an HMC procedure (TDE status bit 1, SC21 p.5-8); never on
    /// the AS/400, whose VLIC runs no HMC-procedure task.
    #[inline]
    pub(crate) fn hmc_task(&self) -> Option<RealAddress> {
        if self.cpu.arch != Arch::S38 {
            return None;
        }
        let t = self.cpu.cur?.address();
        (self.m8(t + 0x2C) & 0x40 != 0).then_some(t)
    }

    /// One step of the OU task at `t`: one unit of the OU procedure, retired as a step.
    pub(crate) fn ou_step(&mut self, t: RealAddress) -> R<()> {
        if let Some(m) = self.cpu.wait_mark.take() {
            self.cpu.wait_acc = self.cpu.wait_acc.wrapping_add(self.cpu.clock.time.saturating_sub(m));
        }
        self.cpu.steps += 1;
        match self.ou_unit(t) {
            Ok(()) => self.tick(),
            Err(Fault::Nullify) => {
                // the RECM found no ORE: the task waits on its OUQ (wait_on moved it)
                self.save_state(t)?;
                self.cpu.cur = Some(Tde(t));
                self.dispatch("OU task receive wait")?;
                self.tick()
            }
            Err(Fault::Prog(x)) if x.code == 0x12 => {
                // SC21 p.6-10: "HMC procedures can incur page faults"; "the same IMP exception
                // handler is invoked for HMC exceptions as for IMP exceptions", through a CRE
                // marked an HMC procedure CRE (p.6-4, status bit 1); the HMC function is marked
                // by a checkpoint and performed again when the task is dispatched.  The handler
                // is IMP code: the TDE's HMC-procedure bit is off until SVX restores it
                // (`linkage::svx`).  The checkpoint is the held ORE (ORE_HELD) and its POB's
                // current OB (POB+2).
                if self.tracing() {
                    self.emit(&format!("PROGRAM EXCEPTION {x} in the OU task {t:06X}: presented to the IMP exception handler through an HMC procedure CRE"));
                }
                self.w8(self.vr(t + 0x2C), (self.m8(t + 0x2C) & !0x40) as u64)?;
                self.cpu.ilc = 0;
                self.cpu.hmc_cre = true;
                let r = self.exception_svl(x.va.map(u64::from), x.code as u16, "OU task");
                self.cpu.hmc_cre = false;
                if !r? {
                    return self.tick();
                }
                self.set_r(Reg::new(0xC), self.cpu.fault_span as u64);
                self.tick()
            }
            Err(Fault::Prog(x)) => self.stop_not_in_arch(format!(
                "program exception {x} in the OU task {t:06X}: an OU task's exception other than address translation (SC21 p.6-10) is not modelled"
            )),
            Err(e) => Err(e),
        }
    }

    fn ou_unit(&mut self, t: RealAddress) -> R<()> {
        if self.m8(t + OU_STATE) == FOB_PENDING {
            return self.ou_resume(t);
        }
        if self.m8(t + OU_STATE) == ORE_HELD {
            let ore = self.cpu.va(Reg::new(0xB));
            let m = self.obj(ore)?;
            if self.tracing() {
                self.emit(&format!("OU task {t:06X} runs ORE {m:06X} again from its checkpoint"));
            }
            return self.ou_run(t, m, ore, true);
        }
        let (ouq, key) = (self.cpu.va(Reg::new(0xE)), self.cpu.va(Reg::new(0xF)));
        let r9 = self.r(Reg::new(9));
        let ib = (r9 & 0xF) as u8;
        if ib & 0xE == 0 {
            return self.stop_not_in_arch(format!(
                "OU task {t:06X}: R(9) = {r9:04X} names no search type (the key control, R(9)'s low nibble, SC21 p.7-8)"
            ));
        }
        let q = self.obj_q(ouq)?;
        self.traffic_va = ouq.into();
        let m = self.ou_take(q, ib, key)?;
        self.traffic_va = 0;
        let Some(m) = m else {
            let klen = self.m8(q + 9) as usize + 1;
            let k = if ib & 0xE != 0xE { self.rd(key, klen).ok() } else { None };
            return self.wait_on(q, "OU task RECM", k.map(|k| (ib, k)));
        };
        let ore = self.msg_va_of(m);
        self.cpu.b[0xB] = ore.into();
        if self.tracing() {
            let w = self.where_(ore.into());
            self.emit(&format!("OU task {t:06X} receives ORE {m:06X} {w} from OUQ {q:06X}"));
        }
        if self.cpu.arch == Arch::S38 {
            self.w8(self.vr(t + OU_STATE), ORE_HELD as u64)?;
        }
        self.ou_run(t, m, ore, false)
    }

    /// The ORE the OU task takes from its OUQ: the first whose key the search takes and whose
    /// unit starts its FOB now ([`super::Channel::takes`]); an ORE its unit does not take yet
    /// stays queued in its place.
    fn ou_take(&mut self, q: RealAddress, ib: u8, key: VirtualAddress) -> R<Option<RealAddress>> {
        let klen = self.m8(q + 9) as usize + 1;
        let sk = if ib & 0xE != 0xE { Some(self.rd(key, klen)?) } else { None };
        let l = self.lst(q, List::Messages)?;
        let mut first = true;
        for (k, &y) in l.iter().enumerate() {
            if let Some(sk) = &sk {
                if !Self::keycmp(&self.cpu.mem.bytes[(y + 8).index()..(y + 8).index() + klen], sk, ib & 0xE) {
                    continue;
                }
            }
            let ore = self.msg_va_of(y);
            let mut ob = self.fetch_ob(ore + 0x10)?;
            if ObType::of(ob.bytes[0]) == Some(ObType::Pob) {
                // an operation program: its first OB (+A)
                let first = VirtualAddress::new(ob.bytes[10..16].iter().fold(0u64, |v, x| v << 8 | *x as u64));
                ob = self.fetch_ob(first)?;
            }
            let takes = ObType::of(ob.bytes[0]) != Some(ObType::Fob) || self.bus.as_mut().and_then(|b| b.channel()).map_or(true, |c| c.takes(&Fob(ob)));
            if !takes {
                if self.tracing() {
                    self.emit(&format!("OU task: ORE {y:06X} stays on OUQ {q:06X}: its unit owes a sense first"));
                }
                first = false;
                continue;
            }
            if first {
                return Ok(self.deq_msg(q, ib, key)?.0);
            }
            let mut l = l.clone();
            l.remove(k);
            self.setlst(q, List::Messages, &l)?;
            let ya = self.named(y, self.cpu.msg_va.get(&u64::from(y)).copied());
            self.w8(ya, (self.m8(y) & !0x0C) as u64)?;
            return Ok(Some(y));
        }
        Ok(None)
    }

    /// The ORE in B(B) executed -- from its POB's current OB when `again` -- and completed, or
    /// its FOB left pending.
    fn ou_run(&mut self, t: RealAddress, m: RealAddress, ore: VirtualAddress, again: bool) -> R<()> {
        match self.ou_execute(ore, again)? {
            FobEnd::Complete(bstat) => {
                self.w8(self.vr(t + OU_STATE), 0)?;
                self.wr(ore + 0xE, &bstat.0.to_be_bytes())?;
                self.ou_complete(t, m, ore, bstat)
            }
            FobEnd::Pending => {
                self.w8(self.vr(t + OU_STATE), FOB_PENDING as u64)?;
                if self.tracing() {
                    self.emit(&format!("OU task {t:06X} ORE {m:06X}: the FOB is pending at the device"));
                }
                self.ou_await(t)
            }
        }
    }

    /// The task waits on its QCT's SRC for the device (a count already there is taken and the
    /// next step asks the channel).
    fn ou_await(&mut self, t: RealAddress) -> R<()> {
        let qct = self.cpu.va(Reg::new(0xD));
        if u64::from(qct) == 0 {
            return self.stop_not_in_arch(format!("OU task {t:06X}: a FOB is pending and the task has no QCT (B(D) = 0) whose SRC it waits on (SC21 p.7-31)"));
        }
        let src = self.obj_q(qct + 0x10)?;
        if !self.cpu.ou_waiting.iter().any(|(x, _)| x.address() == t) {
            self.cpu.ou_waiting.push((Tde(t), src));
            let ou = Fob(self.fetch_ob(self.cpu.va(Reg::new(0xC)))?).ou();
            self.cpu.ou_queues.push((Tde(t), ou));
        }
        let (cnt, lim) = (self.cpu.mem.u16(src + 8) as u64, self.cpu.mem.u16(src + 10) as u64);
        if cnt >= lim {
            return Ok(());
        }
        self.wait_on(src, "OU task: FOB pending (QCT SRC)", None)
    }

    /// The task dispatched with its FOB pending: the QCT SRC's count taken, the channel asked;
    /// once the device has ended the FOB, the ORE completed.  A page fault before the device
    /// answers gives the count back (the device keeps what it had to give); one after it keeps
    /// the device's status for the task ([`Cpu::ou_ended`]): either way the task takes the
    /// exception and, dispatched again after the page-in, goes on from where it stood.
    fn ou_resume(&mut self, t: RealAddress) -> R<()> {
        let ob = self.fetch_ob(self.cpu.va(Reg::new(0xC)))?;
        let kept = self.cpu.ou_ended.iter().position(|(x, _)| x.address() == t).map(|i| self.cpu.ou_ended.remove(i).1);
        let bstat = match kept {
            Some(Kept::Final(b)) => return self.ou_final(t, b),
            Some(Kept::Ended(b)) => b,
            None => {
                let qct = self.cpu.va(Reg::new(0xD));
                let src = self.obj_q(qct + 0x10)?;
                let (cnt, lim) = (self.cpu.mem.u16(src + 8) as u64, self.cpu.mem.u16(src + 10) as u64);
                if cnt < lim {
                    return self.ou_await(t);
                }
                let sa = self.counter_addr(src);
                self.w16(sa + 8, cnt - lim)?;
                let Some(mut bus) = self.bus.take() else {
                    return check("the OU task met the bus already operating".into());
                };
                let r = match bus.channel() {
                    None => Err(ChannelStop("the machine has no S/38 channel for its OU tasks".into())),
                    Some(ch) => ch.poll(&Fob(ob), self),
                };
                self.bus = Some(bus);
                match r {
                    Ok(Some(b)) => b,
                    Ok(None) => return self.ou_await(t),
                    // the device's transfer met a data page not in main storage: the OU task's
                    // own address translation exception, as in `ou_ob` (SC21 p.6-10)
                    Err(ChannelStop(_)) if self.cpu.ou_fault.is_some() => {
                        self.w16(sa + 8, cnt)?;
                        if self.tracing() {
                            self.emit(&format!("OU task {t:06X}: the pending FOB's transfer met a page not in main storage; the task takes the exception, its FOB still pending"));
                        }
                        return Err(Fault::Prog(self.cpu.ou_fault.take().expect("a fault")));
                    }
                    Err(ChannelStop(why)) => return self.stop_not_in_arch(why),
                }
            }
        };
        let r = self.ou_ended_fob(t, ob, bstat);
        self.ou_keep(t, Kept::Ended(bstat), r)
    }

    /// The ORE's final status `b`: the task's OU state cleared, the status in the ORE, the ORE
    /// back to the IOM.
    fn ou_final(&mut self, t: RealAddress, b: Bstat) -> R<()> {
        let ore = self.cpu.va(Reg::new(0xB));
        let m = self.obj(ore)?;
        let r = self.wr(ore + 0xE, &b.0.to_be_bytes()).and_then(|()| {
            self.w8(self.vr(t + OU_STATE), 0)?;
            self.ou_complete(t, m, ore, b)
        });
        self.ou_keep(t, Kept::Final(b), r)
    }

    /// A page fault `r` met after the device ended the task's pending FOB: `kept` is where the
    /// task stood, its FOB pending again so `ou_resume` takes it up after the page-in.  A fault
    /// an operation program's own OB met keeps that program's checkpoint instead (`ORE_HELD`).
    fn ou_keep(&mut self, t: RealAddress, kept: Kept, r: R<()>) -> R<()> {
        match r {
            Err(Fault::Prog(x)) if x.code == 0x12 && self.m8(t + OU_STATE) != ORE_HELD => {
                if self.tracing() {
                    self.emit(&format!("OU task {t:06X}: the device ended the pending FOB; completing its ORE met a page not in main storage, {kept:?} kept"));
                }
                if !self.cpu.ou_ended.iter().any(|(x, _)| x.address() == t) {
                    self.cpu.ou_ended.push((Tde(t), kept));
                }
                self.w8(self.vr(t + OU_STATE), FOB_PENDING as u64)?;
                Err(Fault::Prog(x))
            }
            r => r,
        }
    }

    /// The device ended the task's pending FOB with `bstat`: the ORE completes, or, inside an
    /// operation program, the program goes on with its next OB.
    fn ou_ended_fob(&mut self, t: RealAddress, ob: OperationBlock, bstat: Bstat) -> R<()> {
        self.cpu.ou_waiting.retain(|(x, _)| x.address() != t);
        self.cpu.ou_queues.retain(|(x, ..)| x.address() != t);
        self.fob_in_progress(false)?;
        let ore = self.cpu.va(Reg::new(0xB));
        let m = self.obj(ore)?;
        if self.tracing() {
            self.emit(&format!("OU task {t:06X} ORE {m:06X}: the device ended the pending FOB"));
        }
        // inside an operation program: on to the next OB (the pending FOB completed and was not
        // the program's last)
        let top = self.fetch_ob(ore + 0x10)?;
        if ObType::of(top.bytes[0]) == Some(ObType::Pob) && bstat.complete() && !ob.end_of_program() {
            // the program's own checkpoint from here (the POB's current OB, +2): a page fault
            // in a later OB runs the ORE again from that OB, not from the ended FOB
            self.w8(self.vr(t + OU_STATE), ORE_HELD as u64)?;
            return match self.ou_program(ore, ob.at + 16)? {
                FobEnd::Complete(b) => self.ou_final(t, b),
                FobEnd::Pending => {
                    self.w8(self.vr(t + OU_STATE), FOB_PENDING as u64)?;
                    self.ou_await(t)
                }
            };
        }
        self.ou_final(t, bstat)
    }

    /// Whether work waits behind OU `ou`'s pending FOB: a message on the OU task's IOMQ, where
    /// the IOM that issued the FOB takes its end, while a task still waits on that queue.  A
    /// receive that a message satisfies takes the waiter off the queue's wait list, so both at
    /// once say the waiter has passed the message by: the CPF console IOM
    /// waiting for the read's end (key X'88') with CPF's request (X'C8') in front of it.  A
    /// message just sent, its receiver woken and not yet run, is not work behind the read:
    /// SM1's console IOM receives with no key, and ending its read there broke Link Load.
    /// `false` when no FOB of `ou` is pending.  The IOMQ is the task's B(A) as it stands now,
    /// translated now: the queue's page may have moved to another frame since the FOB went
    /// pending (a frame kept from then is another page's, and the IOM's request waited there
    /// unseen); a queue not in main storage has no waiter running on it.
    pub fn ou_work_behind(&self, ou: u8) -> bool {
        let some = |q: RealAddress, l: List| self.cpu.queue_elements(q, l).is_ok_and(|e| !e.is_empty());
        self.cpu.ou_queues.iter().any(|&(t, o)| {
            let iomq = if self.cpu.cur == Some(t) { self.cpu.b[0xA] } else { self.cpu.mem.u48(t.address() + 0x32 + 6 * 0xA) };
            o == ou && self.cpu.translate(VirtualAddress::new(iomq)).is_some_and(|q| some(q, List::Messages) && some(q, List::Tasks))
        })
    }

    /// A device has an answer for a pending FOB (the machine's I/O event): the SRC in the QCT of
    /// every OU task waiting for its device is SENDCd, as the I/O event handler does (SC21
    /// p.7-40), and each task asks its channel again when it runs.  Called between laps.
    pub fn channel_event(&mut self) -> Result<(), super::Halt> {
        self.io_event(false).map_err(super::halt_of)
    }

    /// The I/O event: every OU task waiting on its QCT SRC is SENDC'd, so its pending FOB is
    /// asked again.  `noswitch`: inside an OU task's own FOB (a device ending another FOB at
    /// once) the woken tasks wait for the next dispatch, the running OU procedure is not
    /// preempted halfway through its ORE.
    fn io_event(&mut self, noswitch: bool) -> R<()> {
        for (t, src) in self.cpu.ou_waiting.clone() {
            let (cnt, lim) = (self.cpu.mem.u16(src + 8), self.cpu.mem.u16(src + 10));
            if cnt < lim {
                if self.tracing() {
                    self.emit(&format!("I/O event for OU task {t}: SENDC its QCT SRC {src:06X}"));
                }
                self.send_count(src, super::queue::Sender::Hlic { why: "I/O event", noswitch })?;
            }
        }
        Ok(())
    }

    /// After a FOB: the device's I/O event now, when the channel owes one ([`Channel::take_event`]).
    fn channel_owes_event(&mut self) -> R<()> {
        let owed = self.bus.as_mut().and_then(|b| b.channel()).is_some_and(|c| c.take_event());
        if owed {
            self.io_event(true)?;
        }
        Ok(())
    }

    /// The 16-byte operation block at `at`.
    fn fetch_ob(&mut self, at: VirtualAddress) -> R<OperationBlock> {
        let b = self.rd(at, 16)?;
        Ok(OperationBlock { at, bytes: b.try_into().expect("16 bytes") })
    }

    /// The ORE's operation block, or the operation program its POB names: the BSTAT, or the
    /// FOB pending.
    fn ou_execute(&mut self, ore: VirtualAddress, again: bool) -> R<FobEnd> {
        let ob = self.fetch_ob(ore + 0x10)?;
        match ObType::of(ob.bytes[0]) {
            Some(ObType::Pob) => {
                let six = |b: &[u8]| VirtualAddress::new(b.iter().fold(0u64, |v, x| v << 8 | *x as u64));
                // the operation program's first OB (+A), or after an exception the current one
                // the POB kept (+2)
                let at = if again { six(&ob.bytes[2..8]) } else { six(&ob.bytes[10..16]) };
                self.ou_program(ore, at)
            }
            Some(ty) => self.ou_ob(ob, ty),
            None => self.ob_undefined(ore, &ob),
        }
    }

    /// The ORE's operation program from the OB at `at` on: to its end-of-program OB, an OB that
    /// does not complete, or a FOB left pending at the device.  A pending FOB keeps its place:
    /// the POB's current-OB field (ORE+X'12') and B(C) name it, and `ou_resume` goes on from the
    /// next OB when the device ends it (the console's READ MODIFIED pends until the operator
    /// answers, inside the console IOM's programs).
    fn ou_program(&mut self, ore: VirtualAddress, mut at: VirtualAddress) -> R<FobEnd> {
        for _ in 0..PROGRAM_LIMIT {
            // the POB keeps the current OB's address (+2)
            self.wr(ore + 0x12, &at.bits().to_be_bytes()[2..])?;
            let ob = self.fetch_ob(at)?;
            let Some(ty) = ObType::of(ob.bytes[0]).filter(|&t| t != ObType::Pob) else {
                return self.ob_undefined(ore, &ob);
            };
            let bstat = match self.ou_ob(ob, ty)? {
                FobEnd::Complete(b) => b,
                FobEnd::Pending => return Ok(FobEnd::Pending),
            };
            if !bstat.complete() || ob.end_of_program() {
                return Ok(FobEnd::Complete(bstat));
            }
            at = at + 16;
        }
        check(format!("ORE {ore}: the operation program runs past {PROGRAM_LIMIT} OBs without an end-of-program OB"))
    }

    fn ob_undefined<T>(&mut self, ore: VirtualAddress, ob: &OperationBlock) -> R<T> {
        self.stop_not_in_arch(format!(
            "ORE {ore}: OB at {} has type {:02X}: an operation program error (BSTAT 40xx, SC21 p.7-73) whose codes are not modelled",
            ob.at, ob.bytes[0]
        ))
    }

    /// One operation block through the machine's channel.
    fn ou_ob(&mut self, ob: OperationBlock, ty: ObType) -> R<FobEnd> {
        self.cpu.b[0xC] = ob.at.into();
        if self.tracing() {
            self.emit(&format!("OU {:02X} {} at {}: {}", ob.bytes[8], ty.name(), ob.at, super::hex(&ob.bytes)));
        }
        if ty == ObType::Aob {
            return self.ou_aob(ob).map(FobEnd::Complete);
        }
        let Some(mut bus) = self.bus.take() else {
            return check("the OU task met the bus already operating".into());
        };
        let r = match bus.channel() {
            None => Err(ChannelStop("the machine has no S/38 channel for its OU tasks".into())),
            Some(ch) => match ty {
                ObType::Fob => {
                    // a FOB without "set data address" (control X'08') transfers at the OU's
                    // data I/O RAR (QCT+3) as an AOB left it (SC21 p.7-14, 7-20: the FOB's own
                    // field loads the register only with X'08'); the reading chosen here
                    let mut ob = ob;
                    if ob.bytes[1] & 0x08 == 0 {
                        if let Some(va) = self.fob_data_rar() {
                            ob.bytes[2..8].copy_from_slice(&va.bits().to_be_bytes()[2..8]);
                        }
                    }
                    self.fob_in_progress(true)?;
                    let r = ch.fob(&Fob(ob), self);
                    if matches!(r, Ok(FobEnd::Complete(_))) {
                        self.fob_in_progress(false)?;
                    }
                    r
                }
                ObType::Aob => ch.aob(&ob, self).map(FobEnd::Complete),
                ObType::Lob => ch.lob(&ob, self).map(FobEnd::Complete),
                ObType::Mob => ch.mob(&ob, self).map(FobEnd::Complete),
                ObType::Pob => unreachable!("a POB is the OU procedure's"),
            },
        };
        self.bus = Some(bus);
        if r.is_ok() {
            self.channel_owes_event()?;
        }
        match r {
            Ok(b) => Ok(b),
            // a data page not resident: the OU task's own address translation exception
            Err(ChannelStop(_)) if self.cpu.ou_fault.is_some() => Err(Fault::Prog(self.cpu.ou_fault.take().expect("a fault"))),
            Err(ChannelStop(why)) => self.stop_not_in_arch(why),
        }
    }

    /// The QCT's FOB-in-progress bit (byte 1 X'20'), which the OU task sets as it starts a FOB
    /// and resets, with FOB-timing-in-progress (X'10'), when the device ends it (SC21-9037-03
    /// p.7-44/45, steps 2 and 4).  The channel IOM times every QCT with it set against the
    /// limit at +X'22' and sends the device IOM a time-out message: how a read no one answers
    /// ends.  No QCT (B(D) = 0): nothing to mark.
    fn fob_in_progress(&mut self, on: bool) -> R<()> {
        let qct = self.cpu.va(Reg::new(0xD));
        if u64::from(qct) == 0 || self.cpu.arch != Arch::S38 {
            return Ok(());
        }
        let b = self.rd(qct + 1, 1)?[0];
        let v = if on { b | 0x20 } else { b & !0x30 };
        if v != b {
            self.w8(qct + 1, v as u64)?;
        }
        Ok(())
    }

    /// The OU task's data I/O RAR (QCT+3, B(D) the QCT), when an AOB has loaded it.
    fn fob_data_rar(&mut self) -> Option<VirtualAddress> {
        self.data_rar_plus(0)
    }

    /// The OU task's I/O RAR `plus` above its data register (QCT+3), when loaded.
    fn data_rar_plus(&mut self, plus: u8) -> Option<VirtualAddress> {
        let qct = self.cpu.va(Reg::new(0xD));
        if u64::from(qct) == 0 {
            return None;
        }
        let reg = self.rd(qct + 3, 1).ok()?[0] as usize + plus as usize;
        self.cpu.io_rars.get(reg).copied().flatten()
    }

    /// An AOB (SC21 p.7-20, 7-21): the I/O resolved address register QCT+3 (the OU task's data
    /// register, B(D)) + AOB+A (unsigned) is saved into the AOB (control X'08': its offset into
    /// AOB+6..7; the SID there is the IOM's), the AOB's address modified by AOB+E..F (X'04', down
    /// with X'02'; a carry or borrow is an operation program error), and the AOB's address
    /// (SID AOB+2..5, offset AOB+6..7) loaded into the register (X'01', "resolved": here the
    /// virtual address is kept as it is -- the processor's I/O RAR file holds addresses, and a
    /// device's transfer resolves them when it is made; a simplification, no PD use count).
    /// The AOB's bytes changed by save or modify are stored back.
    fn ou_aob(&mut self, ob: OperationBlock) -> R<Bstat> {
        let mut b = ob.bytes;
        let ctl = b[1];
        let qct = self.cpu.va(Reg::new(0xD));
        if u64::from(qct) == 0 {
            return self.stop_not_in_arch(format!("AOB at {}: the OU task has no QCT (B(D) = 0) to name its data register", ob.at));
        }
        let reg = self.rd(qct + 3, 1)?[0] as usize + b[0xA] as usize;
        if reg >= IO_RARS {
            return self.stop_not_in_arch(format!("AOB at {}: I/O RAR {reg:#x} past the {IO_RARS} modelled", ob.at));
        }
        if ctl & 0x08 != 0 {
            let Some(va) = self.cpu.io_rars[reg] else {
                return self.stop_not_in_arch(format!("AOB at {}: save from I/O RAR {reg:#x}, which was never loaded", ob.at));
            };
            b[6..8].copy_from_slice(&(va.bits() as u16).to_be_bytes());
        }
        if ctl & 0x04 != 0 {
            let (off, m) = (u16::from_be_bytes([b[6], b[7]]), u16::from_be_bytes([b[0xE], b[0xF]]));
            let r = if ctl & 0x02 != 0 { off.checked_sub(m) } else { off.checked_add(m) };
            let Some(r) = r else {
                return self.stop_not_in_arch(format!("AOB at {}: the address modification carries or borrows: an operation program error, whose code is not modelled", ob.at));
            };
            b[6..8].copy_from_slice(&r.to_be_bytes());
        }
        if ctl & 0x0C != 0 {
            self.wr(ob.at, &b)?;
        }
        if ctl & 0x01 != 0 {
            let va = VirtualAddress::new(u64::from_be_bytes([0, 0, b[2], b[3], b[4], b[5], b[6], b[7]]));
            self.cpu.io_rars[reg] = Some(va);
            if self.tracing() {
                let how = if self.is_vr(va) { "V=R" } else { "V=V, not resolved here (S/38 translation is not modelled)" };
                self.emit(&format!("AOB: I/O RAR {reg:#x} <- {va} ({how})"));
            }
        }
        Ok(Bstat::COMPLETE)
    }

    /// The ORE back to its I/O manager: to the TDE at +7A when it was SENDMW'd, else SENDMed
    /// to the IOMQ (B(A)) with the OU task's key control (R(9)); a woken task of higher priority
    /// preempts the OU task.
    fn ou_complete(&mut self, t: RealAddress, m: RealAddress, ore: VirtualAddress, bstat: Bstat) -> R<()> {
        let moved = if self.m8(m) & 0x02 != 0 {
            let waiter = self.obj(self.va6(m + 0x7A))?;
            self.w8(ore, (self.m8(m) & !0x02) as u64)?;
            let wa = self.tde_va_of(waiter);
            self.w8(wa, (self.m8(waiter) & !0x02) as u64)?;
            self.wake(waiter)?;
            if self.tracing() {
                self.emit(&format!("OU task {t:06X} ORE {m:06X} BSTAT {:04X}: SENDMW'd, wakes {waiter:06X}", bstat.0));
            }
            vec![waiter]
        } else {
            let iomq = self.cpu.va(Reg::new(0xA));
            let q = self.obj_q(iomq)?;
            // the ORE goes back named by the address the task holds it by, B(B) (SC21 p.7-47),
            // as a SENDM names its message by its operand.  Its page may have moved to another
            // frame while a FOB was pending; the name kept for the old frame does not follow it,
            // and the ORE would go back by the new frame's V=R alias, an address the IOM then
            // sends again after the page has moved on
            self.set_msg_va(m, ore);
            self.traffic_va = iomq.into();
            // "the key control (search type) used during a Send Message instruction is contained
            // in the OU task base register" (SC21 p.7-25): R(9)'s low nibble, the receive's too
            // (p.7-8).  The VMC's console OU task has D0B2: an ORE goes ahead of the first message
            // with a greater key, so a completion (key 28) precedes a deferred request (C8)
            let ib = (self.r(Reg::new(9)) & 0xF) as u8;
            let at = self.enq_msg(q, m, ib)?;
            let moved = self.wake_waiters(q)?;
            if self.tracing() {
                let k = self.msg_key_hex(q, m);
                self.emit(&format!("OU task {t:06X} ORE {m:06X} BSTAT {:04X} key {k} -> IOMQ {q:06X} (I={ib:X}, position {at})", bstat.0));
            }
            moved
        };
        self.maybe_preempt(&moved, false)
    }
}

/// What a channel reaches through the processor: main storage, the trace, the operator log.
impl<B: Bus, O: Observer> ChannelIo for SysImpi<B, O> {
    fn steps(&self) -> Step {
        Step(self.cpu.steps)
    }
    fn time(&self) -> u64 {
        self.cpu.clock.time
    }
    fn io_rar(&mut self, plus: u8) -> Option<VirtualAddress> {
        self.data_rar_plus(plus)
    }
    fn ore(&mut self) -> Option<VirtualAddress> {
        self.hmc_task().map(|_| self.cpu.va(Reg::new(0xB)))
    }
    fn read(&mut self, va: VirtualAddress, n: usize) -> Result<Vec<u8>, ChannelStop> {
        self.rd(va, n).map_err(|e| self.channel_fault(e))
    }
    fn write(&mut self, va: VirtualAddress, data: &[u8]) -> Result<(), ChannelStop> {
        self.wr(va, data).map_err(|e| self.channel_fault(e))
    }
    fn tracing(&self) -> bool {
        self.trace.is_some()
    }
    fn trace(&mut self, text: &str) {
        self.emit(text);
    }
    fn operator(&mut self, text: &str) {
        self.operator_notes.push(text.to_string());
    }
    fn end_lap(&mut self) {
        self.host.stop = true;
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// A channel's access to main storage failed: an S/38 address translation exception is kept
    /// for the OU task (`ou_ob` hands it back as the task's own), anything else stops the run.
    fn channel_fault(&mut self, e: Fault) -> ChannelStop {
        if let Fault::Prog(a) = &e {
            if self.cpu.arch == Arch::S38 && a.code == 0x12 && self.hmc_task().is_some() {
                let why = format!("program exception {a}");
                self.cpu.ou_fault = Some(Access { code: a.code, why: a.why.clone(), nullify: a.nullify, va: a.va });
                return ChannelStop(why);
            }
        }
        ChannelStop(fault_text(e))
    }
}

fn fault_text(f: Fault) -> String {
    match f {
        Fault::Prog(a) => format!("program exception {a}"),
        Fault::Halt(h) => h.to_string(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{real, NoBus, SysImpi};
    use crate::address::{Arch, RealAddress, Tde};

    fn put(c: &mut SysImpi<NoBus>, at: u32, bytes: &[u8]) {
        let at = at as usize;
        c.cpu.mem.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len()).step_by(2).map(|k| u8::from_str_radix(&s[k..k + 2], 16).unwrap()).collect()
    }

    /// SM1's hand-over, its bytes as SM1's nucleus holds them: CAT+52 the prime TDQ 0000 0100
    /// 0358, CAT+62 the SVL table 0000 0100 2000, CAT+6A the ACQ 0000 0100 0360 (one CRE at
    /// 0600); the TDQ's one TDE at 0000 0100 8E00, IAR 93C0, B0 0000 0100 93C0; its first
    /// instruction `3F96` SVL0
    /// X'96', entry 96 = `0F 20 2600`.
    fn sm1() -> SysImpi<NoBus> {
        sm1_in(1 << 20)
    }
    fn sm1_in(main_store: usize) -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0; main_store], crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
        c.set_arch(Arch::S38);
        put(&mut c, 0x52, &hex("0000 0100 0358"));
        put(&mut c, 0x62, &hex("0000 0100 2000"));
        put(&mut c, 0x6A, &hex("0000 0100 0360"));
        put(&mut c, 0x358, &hex("1000 0000 0100 8E00"));
        put(&mut c, 0x360, &hex("4800 0000 0000 0000 0003 0000 0100 0600"));
        put(&mut c, 0x600, &hex("6000"));
        put(&mut c, 0x8E00, &hex("2500"));
        put(&mut c, 0x8E08, &hex("0000 03E8"));
        put(&mut c, 0x8E14, &hex("F780 0000 0100 0358"));
        put(&mut c, 0x8E2C, &hex("000F 0000 93C0 0000 0100 93C0"));
        put(&mut c, 0x2000 + 4 * 0x96, &hex("0F20 2600"));
        put(&mut c, 0x93C0, &hex("3F96"));
        c
    }

    #[test]
    fn sm1s_hand_over_dispatches_its_init_task_v_eq_r() {
        let mut c = sm1();
        c.start().unwrap();
        assert_eq!(c.cpu.cur, Some(Tde(RealAddress::new(0x8E00))), "the prime TDQ's link is V=R 0000 0100 8E00");
        assert_eq!(c.pc(), 0x0000_0100_93C0);
        assert_eq!(c.cpu.mem.u48(real(0x4A)), 0x0000_0100_8E00, "CAT+4A, the current TDE, in the S/38 form");
    }

    #[test]
    fn an_s38_svl_loads_b0_with_the_sid_cat_62_names() {
        let mut c = sm1();
        c.start().unwrap();
        c.step().unwrap();
        assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_2600, 0x2600), "B0 = SID 0000 0100 + the entry's offset");
        assert_eq!(c.cpu.b[0xE], 0x0000_0100_0600, "B(E) = the CRE, V=R");
        assert_eq!(c.cpu.mem.u48(real(0x8E0E)), 0x0000_0100_0600, "the TDE's first CRE");
        assert_eq!(c.cpu.mem.u16(real(0x60C)), 0x93C2, "the CRE's IAR: past the SVL");
        assert_eq!(c.cpu.mem.u48(real(0x66E)), 0x0000_0100_0360, "the CRE's ACQ, V=R");
        assert_eq!(c.cpu.mem.bytes[0x360] & 0x08, 0, "the ACQ is empty");
    }

    /// SC21-9037-03's GHRF example (p.10-234..10-236), its values as printed but for where the
    /// tables sit: the HHT at V=R 0000 0100 A000 and the HR area at V=R 0000 0110 0000 (the
    /// example's are V=V 0801 0C00 0000; the placement chosen here, the S/38 harness is V=R).  The
    /// HHT and the AHR come from the CAT (+8A, +92), not from B(D)/B(E); the three objects
    /// 0801 1801/1802/1803 0000 share a chain (bytes 3 and 5 do not enter the hash).
    #[test]
    fn the_s38_ghrf_example_grants_from_the_cat_tables() {
        let mut c = sm1_in(2 << 20);
        put(&mut c, 0x8A, &hex("0000 0100 A000"));
        put(&mut c, 0x92, &hex("0000 0110 0050"));
        // the chain's HHT entry: (08 EOR 01) : (18 EOR 00) & 07FF = 0118, at +230
        put(&mut c, 0xA000 + 0x230, &hex("0003"));
        put(&mut c, 0x10_0030, &hex("00 02 0801 1801 0000 0001 0004 0000 00 00"));
        put(&mut c, 0x10_0040, &hex("02 84 0801 1802 0000 0001 0000 0005 00 00"));
        put(&mut c, 0x10_0050, &hex("00 02 0000 0000 0000 0000 0006 0000 00 00"));
        put(&mut c, 0x10_0060, &hex("00 00 0000 0000 0000 0000 0007 0000 00 00"));
        put(&mut c, 0x8E00 + 0x94, &hex("0002 0000"));
        // the HRB (test 01, hold 02) at B(D)+6; GHRF B,C,006(BD) = 46BC D006
        put(&mut c, 0xC000, &hex("0801 1800 0000 0102"));
        put(&mut c, 0x93C0, &hex("46BC D006"));
        c.start().unwrap();
        c.cpu.b[0xB] = 0x1234_5678_9ABC;
        c.cpu.b[0xC] = 0x0801_1803_0000;
        c.cpu.b[0xD] = 0x0000_0100_C000;
        c.cpu.b[0xE] = 0;
        c.step().unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "granted");
        assert_eq!(c.cpu.b[0xB], 0x0000_0110_0050, "B(B) = the new HR");
        assert_eq!(c.cpu.mem.u48(real(0x92)), 0x0000_0110_0060, "the AHR moves to the next available HR");
        assert_eq!(c.cpu.mem.u16(real(0xA230)), 0x0005, "the HHT entry names the new HR");
        assert_eq!(&c.cpu.mem.bytes[0x10_0050..0x10_0060], &hex("00 02 0801 1803 0000 0002 0003 0000 00 00")[..], "flags, hold, object, TDE id, the old first HR");
        assert_eq!(c.cpu.mem.u16(real(0x8E96)), 1, "the TDE's hold count");
        assert_eq!(&c.cpu.mem.bytes[0x10_0030..0x10_0050], &hex("00 02 0801 1801 0000 0001 0004 0000 00 00 02 84 0801 1802 0000 0001 0000 0005 00 00")[..], "the chain is untouched");
    }

    /// An SRM enqueued last on the S/38 leaves with a zero next address, whatever it carried
    /// from an earlier queue: the VMC walks its timeout queue to a zero address (the reading
    /// that use suggests; SC21-9037-03 p.5-12 says only that descriptor bit 4 is 0).  SRQ
    /// at B000 (key length 1) holding SRM A (B100); SRM B (B200) still names A from before.
    #[test]
    fn an_s38_srm_enqueued_last_has_a_zero_next_address() {
        let mut c = sm1();
        put(&mut c, 0xB000, &hex("4800 0000 0000 0000 0000 0000 0100 B100"));
        put(&mut c, 0xB100, &hex("6400 0000 0000 0000 05"));
        put(&mut c, 0xB200, &hex("6000 0000 0100 B100 09"));
        // EQM B4,0,000(BD) = 6C40 D000: enqueue last
        put(&mut c, 0x93C0, &hex("6C40 D000"));
        c.start().unwrap();
        c.cpu.b[4] = 0x0000_0100_B200;
        c.cpu.b[0xD] = 0x0000_0100_B000;
        c.step().unwrap();
        assert_eq!(c.cpu.mem.bytes[0xB100], 0x6C, "A is no longer last");
        assert_eq!(c.cpu.mem.u48(real(0xB102)), 0x0000_0100_B200, "A names B");
        assert_eq!(c.cpu.mem.bytes[0xB200], 0x64, "B is enqueued and last");
        assert_eq!(c.cpu.mem.u48(real(0xB202)), 0, "B's stale address is zeroed");
    }

    /// FNC2 on the S/38 indexes 10-byte FRAT entries (SC21-9037-03 p.10-222/223: IAR, B0, two
    /// unused bytes), the FRAT at CAT+A2.  FRAT at V=R 0000 0100 D000; entry 5 at +X'32':
    /// IAR X'1234', B0 0000 0100 4000 (the 8-byte stride's entry 5, +X'28', holds a decoy); the
    /// stack entry at B3 = 0000 0100 C000 names its next at X'C100'.  `FNC2 5,010(B1),020(B2)` =
    /// A8 05 1010 2020.
    #[test]
    fn an_s38_fnc2_takes_its_frat_entries_ten_bytes_apart() {
        let mut c = sm1();
        put(&mut c, 0xA2, &hex("0000 0100 D000"));
        put(&mut c, 0xD000 + 5 * 10, &hex("1234 0000 0100 4000 FFFF"));
        put(&mut c, 0xD000 + 5 * 8, &hex("DEAD DEAD DEAD DEAD"));
        put(&mut c, 0xC000, &hex("C100"));
        put(&mut c, 0x93C0, &hex("A805 1010 2020"));
        c.start().unwrap();
        c.cpu.b[1] = 0x0000_0100_5000;
        c.cpu.b[2] = 0x0000_0100_6000;
        c.cpu.b[3] = 0x0000_0100_C000;
        c.step().unwrap();
        assert_eq!((c.cpu.iar, c.cpu.b[0]), (0x1234, 0x0000_0100_4000), "IAR and B0 from entry 5, 10 bytes per entry");
        assert_eq!((c.cpu.b[1], c.cpu.b[2]), (0x0000_0100_5010, 0x0000_0100_6020), "the operands' addresses");
        assert_eq!(c.cpu.mem.u16(real(0xC078)), 0x93C6, "the updated IAR saved at +78");
        assert_eq!(c.cpu.mem.u48(real(0xC07A)), 0x0000_0100_93C0, "B0 saved at +7A");
    }

    #[test]
    fn the_as400_form_is_not_v_eq_r_on_the_s38() {
        let mut c = sm1();
        put(&mut c, 0x52, &hex("8000 0000 0358"));
        assert!(c.start().is_err(), "an AS/400 V=R pointer is a V=V address the S/38 cannot translate here");
    }

    /// A bus operation, a bus message and the CRE-generation SENDC are AS/400 HLIC paths:
    /// under S38 each stops the run, named, instead of acting on SM1's storage.
    #[test]
    fn the_as400_only_paths_stop_on_the_s38() {
        use super::super::{Halt, Inbound, Posted};
        use crate::address::Step;
        let not_in_arch = |r: Result<(), Halt>| match r {
            Err(Halt::NotInArch { arch: Arch::S38, what }) => what,
            other => panic!("not a NotInArch stop: {other:?}"),
        };
        // a bus message posted to the processor
        let mut c = sm1();
        c.start().unwrap();
        c.post(Posted { due: Step(0), what: Inbound::Request { queue: crate::address::VirtualAddress::new(0), bus: 0, ua: 0, src: 0, data: [0; 12] } });
        assert!(not_in_arch(c.deliver_due()).contains("no bus"));
        // a monitored CRE taken from the ACQ by the SVL: no longer a stop -- the SVL is
        // suspended and the exception SVL presents CRE byte X'74' bit 6 in that same CRE, which
        // stayed chained to the TDE as available (SC21 p.6-5, 2-19, 6-16)
        let mut c = sm1();
        put(&mut c, 0x601, &[0x01]);
        c.start().unwrap();
        c.step().unwrap();
        assert_eq!(c.cpu.mem.u16(real(0x674)), 0x0200, "CRE+74: monitored CRE, no program exception");
        assert_eq!(c.cpu.mem.u16(real(0x60C)), 0x93C0, "the saved IAR is the suspended SVL");
        assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_0000, 0), "SVL table entry 0, the exception entry");
        // a V=V operand: S/38 translation is not modelled
        let mut c = sm1();
        put(&mut c, 0x52, &hex("0000 00D9 0000"));
        assert!(matches!(c.start(), Err(Halt::NotInArch { .. })));
    }

    /// A channel that records each FOB (OU, command, the data its +E halfword counts) and
    /// completes it.
    #[derive(Default)]
    struct Recorder {
        fobs: Vec<(u8, u8, Vec<u8>)>,
        /// A read (command bit 6) stays pending until `answer` holds its data.
        answer: Option<Vec<u8>>,
        /// The unit takes no command 01 until a command 04 has run.
        hold: bool,
    }

    impl super::super::Bus for Recorder {
        fn operate(&mut self, _op: &super::super::BusOp, _io: &mut dyn super::super::BusIo) -> Result<super::super::Completion, super::super::BusFault> {
            unreachable!("no bus operation on the S/38")
        }
        fn channel(&mut self) -> Option<&mut dyn super::super::Channel> {
            Some(self)
        }
    }

    impl super::super::Channel for Recorder {
        fn fob(&mut self, fob: &super::super::Fob, io: &mut dyn super::super::ChannelIo) -> Result<super::super::FobEnd, super::super::ChannelStop> {
            let cr = fob.command_response();
            let n = u16::from_be_bytes([cr[4], cr[5]]) as usize;
            if fob.reads() {
                self.fobs.push((fob.ou(), fob.command(), Vec::new()));
                return Ok(super::super::FobEnd::Pending);
            }
            let data = io.read(fob.data(), n)?;
            if fob.command() == 0x04 {
                self.hold = false;
            }
            io.operator(&format!("OU {:02X} command {:02X}: {} bytes", fob.ou(), fob.command(), n));
            self.fobs.push((fob.ou(), fob.command(), data));
            Ok(super::super::FobEnd::Complete(super::super::Bstat::COMPLETE))
        }
        fn takes(&self, fob: &super::super::Fob) -> bool {
            !(self.hold && fob.command() == 0x01)
        }
        fn poll(&mut self, fob: &super::super::Fob, io: &mut dyn super::super::ChannelIo) -> Result<Option<super::super::Bstat>, super::super::ChannelStop> {
            let Some(a) = self.answer.take() else { return Ok(None) };
            if let Err(e) = io.write(fob.data(), &a) {
                // the device keeps what it had to give for the poll asked again
                self.answer = Some(a);
                return Err(e);
            }
            Ok(Some(super::super::Bstat::COMPLETE))
        }
    }

    /// An IOM task (IMP, TDE 8E00) and the OU task of unit 02 (an HMC procedure, TDE 8D00,
    /// waiting on its OUQ at 0400, IOMQ 0420, key 0000 0002 at 0450, R(9) = D0B8).  The IOM's
    /// code at 9000: SENDM B4 (the ORE at A000: one FOB, OU 02, command 01, 5 bytes of data at
    /// B000) to the OUQ; RECM B6 from the IOMQ; TI.
    fn iom_and_ou() -> SysImpi<Recorder> {
        let mut c = SysImpi::from_image(vec![0; 1 << 20], crate::system::test_hlic(0x80000, 0x100, 0x90000), Recorder::default());
        c.set_arch(Arch::S38);
        let p = |c: &mut SysImpi<Recorder>, at: u32, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at as usize..at as usize + b.len()].copy_from_slice(&b);
        };
        let reg = |c: &mut SysImpi<Recorder>, t: u32, n: u32, h: &str| p(c, t + 0x32 + 6 * n, h);
        p(&mut c, 0x52, "0000 0100 0358");
        p(&mut c, 0x358, "1000 0000 0100 8E00");
        // the IOM task
        p(&mut c, 0x8E00, "2500");
        p(&mut c, 0x8E08, "0000 03E8");
        p(&mut c, 0x8E16, "0000 0100 0358");
        p(&mut c, 0x8E2C, "0000 0000 9000");
        reg(&mut c, 0x8E00, 0, "0000 0100 9000");
        reg(&mut c, 0x8E00, 4, "0000 0100 A000");
        reg(&mut c, 0x8E00, 5, "0000 0100 0400");
        reg(&mut c, 0x8E00, 7, "0000 0100 0420");
        reg(&mut c, 0x8E00, 8, "0000 0100 0450");
        p(&mut c, 0x9000, "6840 5000  D96E 7000 8000  0DC4");
        // the OU task: an HMC procedure (status bit 1) on its OUQ's wait list
        p(&mut c, 0x8D00, "2500");
        p(&mut c, 0x8D08, "0000 03E0");
        p(&mut c, 0x8D16, "0000 0100 0400");
        p(&mut c, 0x8D2C, "4000 0000 0123");
        reg(&mut c, 0x8D00, 9, "0000 0000 D0B8");
        reg(&mut c, 0x8D00, 0xA, "0000 0100 0420");
        reg(&mut c, 0x8D00, 0xE, "0000 0100 0400");
        reg(&mut c, 0x8D00, 0xF, "0000 0100 0450");
        p(&mut c, 0x400, "1000 0000 0100 8D00 0003");
        p(&mut c, 0x420, "0000 0000 0000 0000 0003");
        p(&mut c, 0x450, "0000 0002");
        // the ORE and its data (EBCDIC 'HELLO')
        p(&mut c, 0xA000, "6000 0000 0000 0000 0000 0002 0000 0000");
        p(&mut c, 0xA010, "C688 0000 0100 B000 0201 0000 0000 0005");
        p(&mut c, 0xB000, "C8C5 D3D3 D6");
        c
    }

    #[test]
    fn an_ou_task_runs_the_fob_of_an_ore_and_returns_it_to_the_iom() {
        use super::super::Halt;
        let mut c = iom_and_ou();
        c.start().unwrap();
        let end = c.run_to(20);
        assert!(matches!(end, Err(Halt::Terminate { reg: 0xC, .. })), "the IOM reaches its TI: {end:?}");
        assert_eq!(c.bus().unwrap().fobs, vec![(0x02, 0x01, hex("C8C5D3D3D6"))], "the channel got the FOB once");
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0x0100, "BSTAT: command complete");
        assert_eq!(c.cpu.b[6], 0x0000_0100_A000, "the IOM received its ORE back from the IOMQ");
        assert_eq!(c.cpu.mem.u48(real(0x8D32 + 6 * 0xB)), 0x0000_0100_A000, "the OU task kept the ORE in B(B)");
        assert_eq!(c.cpu.mem.u16(real(0x8D30)), 0x0123, "the CSAR is left as the IOM set it");
        assert_eq!(c.cpu.mem.bytes[0x400] & 0x10, 0x10, "the OU task waits on its OUQ again");
        assert!(c.take_operator_notes().iter().any(|n| n.contains("OU 02 command 01: 5 bytes")));
    }

    /// A unit that does not take an ORE's FOB yet leaves that ORE on the OUQ in its place: the
    /// OU task takes the later ORE the unit does take (a 3430 owing a sense takes only the
    /// sense), then the first once the unit takes it.
    #[test]
    fn an_ore_its_unit_does_not_take_yet_waits_behind_one_it_takes() {
        use super::super::Halt;
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        // the IOM sends ORE A000 (command 01) and then ORE A100 (command 04, no data)
        p(&mut c, 0x9000, "6840 5000  6890 5000  D96E 7000 8000  0DC4");
        p(&mut c, 0x8E32 + 6 * 9, "0000 0100 A100");
        p(&mut c, 0xA100, "6000 0000 0000 0000 0000 0002 0000 0000");
        p(&mut c, 0xA110, "C688 0000 0100 B000 0204 0000 0000 0000");
        c.bus_mut().unwrap().hold = true;
        c.start().unwrap();
        let end = c.run_to(60);
        assert!(matches!(end, Err(Halt::Terminate { reg: 0xC, .. })), "the IOM reaches its TI: {end:?}");
        let order: Vec<u8> = c.bus().unwrap().fobs.iter().map(|f| f.1).collect();
        assert_eq!(order, vec![0x04, 0x01], "the held write ran after the command its unit took first");
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0x0100, "the write completed");
        assert_eq!(c.cpu.mem.u16(real(0xA10E)), 0x0100, "the control completed");
    }

    /// An ORE in a pageable segment whose page moves to another frame while its read is pending
    /// (the VMC's paging under load): the IOM gets it back by the virtual address it sent, not
    /// by the new frame's V=R alias.  With the alias the IOM sent the ORE again by it, and once
    /// the page moved on the OU task ran whatever the frame then held as an operation block.
    #[test]
    fn an_ore_whose_page_moves_while_its_read_pends_goes_back_by_its_virtual_address() {
        use super::super::s38vat::S38Vat;
        use crate::address::VirtualAddress;
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        // the hash table at 20000 and the primary directory at 30000, 1024 entries each
        p(&mut c, 0x10, "03FF 0000 0102 0000 03FF 0000 0103 0000");
        c.cpu.s38_vat = S38Vat::latch(&c.cpu);
        let v = c.cpu.s38_vat.unwrap();
        let page = 0x8001_2900_0000u64;
        let map = |c: &mut SysImpi<Recorder>, idx: u16| {
            let he = v.ht_entry(v.hash(VirtualAddress::new(page))).index();
            let e = v.pd_entry(idx).index();
            c.cpu.mem.bytes[e..e + 4].copy_from_slice(&((page >> 16) as u32).to_be_bytes());
            c.cpu.mem.bytes[e + 4] = 0;
            c.cpu.mem.bytes[e + 5] = 0x80;
            c.cpu.mem.bytes[e + 6..e + 8].copy_from_slice(&[0, 0]);
            c.cpu.mem.bytes[he..he + 2].copy_from_slice(&idx.to_be_bytes());
        };
        // the ORE (frame 0x50, real A000) sent by its virtual address; its FOB a read into C000
        map(&mut c, 0x50);
        p(&mut c, 0x8E32 + 6 * 4, "8001 2900 0000");
        p(&mut c, 0xA010, "C688 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.mem.bytes[0x8DC6], 0x01, "the read is pending");
        assert_eq!(c.cpu.mem.u48(real(0x8D32 + 6 * 0xB)), page, "the OU task holds the ORE by its virtual address");
        // the page moves to frame 0x51 (A200); frame 0x50 takes other data
        let ore: Vec<u8> = c.cpu.mem.bytes[0xA000..0xA200].to_vec();
        c.cpu.mem.bytes[0xA200..0xA400].copy_from_slice(&ore);
        c.cpu.mem.bytes[0xA000..0xA200].fill(0xC5);
        let old = v.pd_entry(0x50).index();
        c.cpu.mem.bytes[old..old + 16].fill(0);
        map(&mut c, 0x51);
        c.bus_mut().unwrap().answer = Some(vec![0xF1, 0x0F, 0x00]);
        c.channel_event().unwrap();
        let end = (0..50).map(|_| c.lap_one()).find(|r| r.is_err());
        assert!(matches!(end, Some(Err(super::super::Fault::Halt(super::super::Halt::Terminate { .. })))), "the IOM runs on to its TI: {end:?}");
        assert_eq!(c.cpu.mem.u16(real(0xA20E)), 0x0100, "BSTAT in the ORE's new frame");
        assert_eq!(c.cpu.b[6], page, "the IOM received its ORE back by its virtual address, not V=R 0000 0100 A200");
    }

    /// The same image on the AS/400: status bit 1 means nothing, and no TDE is an OU task.
    #[test]
    fn the_hmc_procedure_bit_is_the_s38s_alone() {
        let mut c = iom_and_ou();
        c.cpu.cur = Some(Tde(RealAddress::new(0x8D00)));
        assert_eq!(c.hmc_task(), Some(RealAddress::new(0x8D00)));
        c.set_arch(Arch::As400);
        assert_eq!(c.hmc_task(), None);
    }

    /// A read FOB pends: the OU task waits on its QCT's SRC, the wait state looks again (no
    /// WaitForever); the device's answer, told by `channel_event`, completes the ORE.
    #[test]
    fn a_pending_fob_waits_on_the_qct_until_the_channel_event() {
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        // the ORE's FOB: Read Modified (12) into C000; the OU task's QCT at 0500, its SRC at +10
        p(&mut c, 0xA010, "C688 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.ou_waiting.len(), 1, "the OU task waits for its device");
        assert_eq!(c.cpu.mem.bytes[0x8DC6], 0x01, "TDE+C6: FOB pending");
        assert!(c.cpu.cur.is_none(), "the IOM waits on the IOMQ, the OU task on its QCT SRC: the wait state");
        assert_eq!(c.cpu.mem.bytes[0x510] & 0x10, 0x10, "the OU task is on the SRC's wait list");
        assert_eq!(c.cpu.ou_queues.iter().map(|&(_, ou)| ou).collect::<Vec<_>>(), vec![0x02], "the pending FOB's OU kept");
        assert!(!c.ou_work_behind(0x02), "nothing waits behind the read: its IOMQ is empty");
        assert!(!c.ou_work_behind(0x03), "no FOB of OU 03 is pending");
        c.bus_mut().unwrap().answer = Some(vec![0xF1, 0x0F, 0x00]);
        c.channel_event().unwrap();
        let end = (0..50).map(|_| c.lap_one()).find(|r| r.is_err());
        assert!(matches!(end, Some(Err(super::super::Fault::Halt(super::super::Halt::Terminate { .. })))), "the IOM runs on to its TI");
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0x0100, "BSTAT: command complete");
        assert_eq!(&c.cpu.mem.bytes[0xC000..0xC003], &[0xF1, 0x0F, 0x00], "the read's data");
        assert!(c.cpu.ou_waiting.is_empty() && c.cpu.mem.bytes[0x8DC6] == 0);
        assert!(c.cpu.ou_queues.is_empty(), "the ended FOB's queues dropped");
    }

    /// Work behind a pending read is a message on its IOMQ that the IOM, still waiting there,
    /// has passed by; a message whose receiver is woken and not yet run is not.
    #[test]
    fn work_behind_a_pending_read_is_a_message_its_iom_still_waits_past() {
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        p(&mut c, 0xA010, "C688 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.ou_waiting.len(), 1, "the read is pending");
        let (iomq, iom) = (real(0x420), real(0x8E00));
        assert_eq!(c.tde_list(iomq).unwrap(), vec![iom], "the IOM waits on the IOMQ");
        assert!(!c.ou_work_behind(0x02), "no message on the IOMQ");
        // a request on the IOMQ, key X'C8', not the read's end
        p(&mut c, 0xA108, "C8");
        c.enq_msg(iomq, real(0xA100), 0).unwrap();
        assert!(c.ou_work_behind(0x02), "the IOM still waits with the request in front of it");
        assert!(!c.ou_work_behind(0x03), "no FOB of OU 03 is pending");
        c.deq_tde(iomq, iom).unwrap();
        assert!(!c.ou_work_behind(0x02), "the IOM woken for the message: it takes it when it runs");
    }

    /// The IOMQ in a pageable segment, its page moved to another frame while the read is
    /// pending: a request on the queue in its new frame, its IOM waiting there, is work behind
    /// the read.  The frame the queue held when the read went out was asked instead, and the
    /// console's read never gave way to CPF's break message.
    #[test]
    fn work_behind_a_pending_read_follows_its_iomq_to_another_frame() {
        use super::super::s38vat::S38Vat;
        use crate::address::VirtualAddress;
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        p(&mut c, 0x10, "03FF 0000 0102 0000 03FF 0000 0103 0000");
        c.cpu.s38_vat = S38Vat::latch(&c.cpu);
        let v = c.cpu.s38_vat.unwrap();
        let page = 0x8001_2A00_0000u64;
        let map = |c: &mut SysImpi<Recorder>, idx: u16| {
            let he = v.ht_entry(v.hash(VirtualAddress::new(page))).index();
            let e = v.pd_entry(idx).index();
            c.cpu.mem.bytes[e..e + 4].copy_from_slice(&((page >> 16) as u32).to_be_bytes());
            c.cpu.mem.bytes[e + 4] = 0;
            c.cpu.mem.bytes[e + 5] = 0x80;
            c.cpu.mem.bytes[e + 6..e + 8].copy_from_slice(&[0, 0]);
            c.cpu.mem.bytes[he..he + 2].copy_from_slice(&idx.to_be_bytes());
        };
        // the IOMQ at +20 of the page, in frame 0x31 (real 6220); the OU task's B(A) and the
        // IOM's receive queue name it virtually
        map(&mut c, 0x31);
        p(&mut c, 0x6220, "0000 0000 0000 0000 0003");
        p(&mut c, 0x8D32 + 6 * 0xA, "8001 2A00 0020");
        p(&mut c, 0x8E32 + 6 * 7, "8001 2A00 0020");
        p(&mut c, 0xA010, "C688 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.ou_waiting.len(), 1, "the read is pending");
        let iom = real(0x8E00);
        assert_eq!(c.tde_list(real(0x6220)).unwrap(), vec![iom], "the IOM waits on the IOMQ");
        // the page moves to frame 0x32 (real 6400); frame 0x31 takes other data
        let q: Vec<u8> = c.cpu.mem.bytes[0x6200..0x6400].to_vec();
        c.cpu.mem.bytes[0x6400..0x6600].copy_from_slice(&q);
        c.cpu.mem.bytes[0x6200..0x6400].fill(0);
        let old = v.pd_entry(0x31).index();
        c.cpu.mem.bytes[old..old + 16].fill(0);
        map(&mut c, 0x32);
        assert!(!c.ou_work_behind(0x02), "nothing on the moved IOMQ yet");
        // CPF's request (key X'C8') on the queue in its new frame, the IOM still waiting there
        p(&mut c, 0xA108, "C8");
        c.enq_msg(real(0x6420), real(0xA100), 0).unwrap();
        assert!(c.ou_work_behind(0x02), "the request waits behind the read on the IOMQ's new frame");
    }

    /// A pending read whose buffer page is not in main storage when the device answers (the
    /// console's Read Modified after the page was stolen during the operator's think time): the
    /// OU task takes its own address translation exception through the IMP exception handler
    /// (SC21 p.6-10), the QCT SRC keeps its count and the FOB stays pending, so the task asks
    /// the channel again after the page-in; the device keeps its data.  It was a stop of the run.
    #[test]
    fn a_pending_reads_buffer_not_in_main_storage_is_the_ou_tasks_page_fault() {
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        // an empty hash table (256 entries at 60000) and primary directory (256 at 70000): no
        // virtual page is in main storage
        p(&mut c, 0x10, "00FF 0000 0106 0000 00FF 0000 0107 0000");
        // the SVL table at 2000, its exception entry (0) at 2600: TI B(D); the ACQ at 0360 with
        // its CRE at 0600
        p(&mut c, 0x62, "0000 0100 2000");
        p(&mut c, 0x6A, "0000 0100 0360");
        p(&mut c, 0x360, "4800 0000 0000 0000 0003 0000 0100 0600");
        p(&mut c, 0x600, "6000");
        p(&mut c, 0x2000, "0F20 2600");
        p(&mut c, 0x2600, "0DD4");
        // Read Modified (12) into a virtual buffer; the OU task's QCT at 0500, its SRC at +10
        p(&mut c, 0xA010, "C688 8001 3A00 1408 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!((c.cpu.ou_waiting.len(), c.cpu.mem.bytes[0x8DC6]), (1, 0x01), "the OU task waits for its device, FOB pending");
        c.bus_mut().unwrap().answer = Some(vec![0xF1, 0x0F, 0x00]);
        c.channel_event().unwrap();
        assert_eq!(c.cpu.mem.u16(real(0x518)), 1, "the I/O event SENDC'd the QCT SRC");
        let end = (0..50).map(|_| c.lap_one()).find(|r| r.is_err());
        assert!(
            matches!(end, Some(Err(super::super::Fault::Halt(super::super::Halt::Terminate { reg: 0xD, .. })))),
            "the exception handler runs (its TI), the run does not stop: {end:?}"
        );
        assert_eq!(c.cpu.mem.u16(real(0x518)), 1, "the SRC count given back: the task asks again when dispatched");
        assert_eq!(c.cpu.mem.bytes[0x8DC6], 0x01, "TDE+C6: the FOB still pending");
        assert!(c.cpu.ou_fault.is_none(), "the fault was handed to the task");
        assert_eq!(c.bus().unwrap().answer.as_deref(), Some(&[0xF1, 0x0F, 0x00][..]), "the device keeps its data");
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0, "the ORE not completed");
    }

    /// The device ends a pending read, but the queue the ORE goes back to (the IOMQ, B(A)) is
    /// not in main storage: the device's status is kept for the OU task (its checkpoint, SC21
    /// p.6-10) and the task takes the page fault; the read is not asked of the device again
    /// (it has nothing left to give), the ORE completes once the task runs again.  It was a
    /// task waiting for good on its QCT SRC.
    #[test]
    fn a_page_fault_after_the_device_ended_the_fob_keeps_its_status_for_the_task() {
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        p(&mut c, 0x10, "00FF 0000 0106 0000 00FF 0000 0107 0000");
        p(&mut c, 0x62, "0000 0100 2000");
        p(&mut c, 0x6A, "0000 0100 0360");
        p(&mut c, 0x360, "4800 0000 0000 0000 0003 0000 0100 0600");
        p(&mut c, 0x600, "6000");
        p(&mut c, 0x2000, "0F20 2600");
        p(&mut c, 0x2600, "0DD4");
        // Read Modified into C000 (V=R, resident); the QCT at 0500
        p(&mut c, 0xA010, "C688 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.mem.bytes[0x8DC6], 0x01, "FOB pending");
        // the OU task's IOMQ is now a virtual address whose page is not in main storage
        let ou = RealAddress::new(0x8D00);
        p(&mut c, 0x8D32 + 6 * 0xA, "8001 0500 17A0");
        c.bus_mut().unwrap().answer = Some(vec![0xF1, 0x0F, 0x00]);
        c.channel_event().unwrap();
        let end = (0..50).map(|_| c.lap_one()).find(|r| r.is_err());
        assert!(
            matches!(end, Some(Err(super::super::Fault::Halt(super::super::Halt::Terminate { reg: 0xD, .. })))),
            "the exception handler runs (its TI), the run does not stop: {end:?}"
        );
        assert_eq!(&c.cpu.mem.bytes[0xC000..0xC003], &[0xF1, 0x0F, 0x00], "the read's data is in its buffer");
        assert!(c.bus().unwrap().answer.is_none(), "the device gave its answer");
        assert_eq!(
            c.cpu.ou_ended.iter().map(|(x, k)| (x.address(), *k)).collect::<Vec<_>>(),
            vec![(ou, super::Kept::Final(super::super::Bstat(0x0100)))],
            "the ORE's final status kept for the task: only its return to the IOM is left"
        );
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0x0100, "the ORE's BSTAT (written again, the same, when the task runs on)");
        assert_eq!(c.cpu.mem.bytes[0x420] & 0x08, 0, "the ORE not yet back on the IOMQ");
        assert_eq!(c.cpu.mem.bytes[0x8DC6], 0x01, "TDE+C6: the FOB pending again, so the task takes up its kept status");
    }

    /// A FOB pending inside an operation program (the console IOM's READ MODIFIED):
    /// the task waits, the POB keeps its place, and when the device ends the FOB the program
    /// goes on with the next OB (here a WRITE that ends the program) before the ORE completes.
    #[test]
    fn a_pending_fob_inside_an_operation_program_resumes_at_the_next_ob() {
        let mut c = iom_and_ou();
        let p = |c: &mut SysImpi<Recorder>, at: usize, h: &str| {
            let b = hex(h);
            c.cpu.mem.bytes[at..at + b.len()].copy_from_slice(&b);
        };
        // the ORE's POB names the program at D000: READ MODIFIED into C000, then WRITE 'HELLO'
        p(&mut c, 0xA010, "D700 0000 0000 0000 0000 0000 0100 D000");
        p(&mut c, 0xD000, "C608 0000 0100 C000 0212 0010 0000 0000");
        p(&mut c, 0xD010, "C688 0000 0100 B000 0201 0000 0000 0005");
        p(&mut c, 0x8D32 + 6 * 0xD, "0000 0100 0500");
        p(&mut c, 0x510, "8000 0000 0000 0000 0000 0001");
        c.start().unwrap();
        for _ in 0..50 {
            c.lap_one().unwrap();
        }
        assert_eq!(c.cpu.ou_waiting.len(), 1, "the OU task waits for its device");
        assert_eq!(c.cpu.mem.u48(real(0xA012)), 0x0000_0100_D000, "the POB keeps the pending FOB's place");
        assert!(c.bus().unwrap().fobs.iter().all(|f| f.1 != 0x01), "the WRITE has not gone yet");
        c.bus_mut().unwrap().answer = Some(vec![0xF1, 0x0F, 0x00]);
        c.channel_event().unwrap();
        let end = (0..50).map(|_| c.lap_one()).find(|r| r.is_err());
        assert!(matches!(end, Some(Err(super::super::Fault::Halt(super::super::Halt::Terminate { .. })))), "the IOM runs on to its TI");
        assert_eq!(&c.cpu.mem.bytes[0xC000..0xC003], &[0xF1, 0x0F, 0x00], "the read's data");
        assert_eq!(c.bus().unwrap().fobs.iter().filter(|f| f.1 == 0x01).cloned().collect::<Vec<_>>(), vec![(0x02, 0x01, hex("C8C5D3D3D6"))], "then the WRITE");
        assert_eq!(c.cpu.mem.u16(real(0xA00E)), 0x0100, "BSTAT: command complete");
        assert!(c.cpu.ou_waiting.is_empty() && c.cpu.mem.bytes[0x8DC6] == 0);
    }

    /// SM1's machine with one instruction at its first IAR (93C0), dispatched, the task's
    /// exception mask byte +14 = `mask` (SM1's own is F7: binary overflow allowed).
    fn one_instruction(code: &str, mask: u8) -> SysImpi<NoBus> {
        let mut c = sm1();
        put(&mut c, 0x93C0, &hex(code));
        put(&mut c, 0x8E14, &[mask]);
        c.start().unwrap();
        c
    }

    /// A TI out of machine check mode (SC21-9037-03 p.9-11, Fig. 9-1): the PMCH logs the address
    /// register (the IAR past the TI) at MCLB+24 and the instruction length at +27, and the task
    /// status, a CRE image, from +2C: status, the IAR at +30, B0-BF at +32.  The VMC's handler
    /// (#RTIMCH) finds the TI at B0 + IAR - length and its code in the register image: TERMMPR's
    /// TI 07F3 ends the IPL in 09F3, "could not open the signon file" (SC21-7876-6 p.1-128).
    #[test]
    fn an_s38_ti_logs_the_task_status_for_the_machine_check_handler() {
        let mut c = one_instruction("0d14", 0xF7);
        put(&mut c, 0x3A, &hex("0000 0100 6000"));
        put(&mut c, 0x42, &hex("0000 0100 7730"));
        c.cpu.b[1] = 0x07F3;
        c.cpu.b[0xF] = 0x8001_0203_0405;
        c.step().unwrap();
        assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_7730, 0x7730), "the IMP machine check handler");
        let log = |at: usize, n: usize| c.cpu.mem.bytes[0x6000 + at..0x6000 + at + n].to_vec();
        assert_eq!(log(0x24, 4), [0x93, 0xC2, 0x00, 0x02], "address register, instruction length");
        assert_eq!(log(0x2D, 2), [0x0F, 0x02], "all sixteen base registers; the instruction length");
        assert_eq!(log(0x30, 2), [0x93, 0xC2], "the CRE image's IAR");
        assert_eq!(log(0x32, 6), [0x00, 0x00, 0x01, 0x00, 0x93, 0xC0], "B0: the TI at B0 + 93C2 - 2");
        assert_eq!(log(0x38, 6), [0x00, 0x00, 0x00, 0x00, 0x07, 0xF3], "B1, the TI's register");
        assert_eq!(log(0x32 + 6 * 15, 6), [0x80, 0x01, 0x02, 0x03, 0x04, 0x05], "BF");
    }

    /// SM1's machine with one instruction at its first IAR (93C0), dispatched, SVL table entry
    /// `index` = IMP offset 4000 enabled (flag 20), the exception entry 0 at offset 0.
    fn trapping(code: &str, index: u8) -> SysImpi<NoBus> {
        let mut c = sm1();
        put(&mut c, 0x93C0, &hex(code));
        put(&mut c, 0x2000 + 4 * index as u32, &hex("0020 4000"));
        c.start().unwrap();
        c
    }

    /// A halfword add that overflows (SC21-9037-03 p.2-20, p.10-5, p.10-7): the sum stored, the
    /// CC the sign the sum would have had, and the binary overflow exception X'20' with the
    /// instruction completed -- the CRE's IAR past it.
    #[test]
    fn an_s38_halfword_add_that_overflows_is_the_binary_overflow_exception() {
        // AHR R1,R1: 4000 + 4000
        let mut c = one_instruction("2011", 0xF7);
        c.cpu.b[1] = 0x4000;
        c.step().unwrap();
        assert_eq!(c.cpu.b[1] & 0xFFFF, 0x8000, "the sum stored");
        assert_eq!(c.cpu.mem.u16(real(0x674)), 0x0020, "CRE+74: binary overflow");
        assert_eq!(c.cpu.mem.u16(real(0x60C)), 0x93C2, "completed: the saved IAR is the next instruction");
        assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_0000, 0), "SVL table entry 0, the exception entry");
        // AHRI R1,X'0001' from 7FFF, and SHR R1,R2 from 8000 - 0001: the same
        for (code, r1, r2) in [("5010 0001", 0x7FFFu64, 0u64), ("2112", 0x8000, 0x0001)] {
            let mut c = one_instruction(code, 0xF7);
            c.cpu.b[1] = r1;
            c.cpu.b[2] = r2;
            c.step().unwrap();
            assert_eq!(c.cpu.mem.u16(real(0x674)), 0x0020, "{code}");
        }
        // no overflow: no exception
        let mut c = one_instruction("2011", 0xF7);
        c.cpu.b[1] = 0x1000;
        c.step().unwrap();
        assert_eq!((c.cpu.b[1] & 0xFFFF, c.cpu.cc.bits(), c.cpu.iar), (0x2000, 2, 0x93C2));
    }

    /// The binary overflow bit of the exception mask off (TDE byte +14, 0x80; SC21-9037-03
    /// p.5-6, p.6-14): no exception, the occurrence recorded in the TDE (byte +1C, 0x80).
    #[test]
    fn a_masked_s38_binary_overflow_is_recorded_in_the_tde() {
        let mut c = one_instruction("2011", 0x77);
        c.cpu.b[1] = 0x4000;
        c.step().unwrap();
        assert_eq!((c.cpu.b[1] & 0xFFFF, c.cpu.cc.bits(), c.cpu.iar), (0x8000, 2, 0x93C2), "completed, CC: the sum would be positive");
        assert_eq!(c.cpu.mem.bytes[0x8E1C] & 0x80, 0x80, "TDE+1C: binary overflow occurred");
        assert_eq!(c.cpu.mem.u16(real(0x674)), 0, "no exception SVL");
    }

    /// AHI on the System/38 (SC21-9037-03 p.10-6): an overflowing sum sets the CC to the sign it
    /// would have had (not 3) and is the binary overflow exception; ZAC, AC and CVPB that lose
    /// significant bits are too (p.10-430, p.10-2, p.10-139).
    #[test]
    fn s38_storage_forms_that_overflow_are_the_binary_overflow_exception() {
        // AHI 000(B5),X'0001' on 7FFF, masked: the CC 2, the occurrence recorded
        let mut c = one_instruction("A000 5000 0001", 0x77);
        c.cpu.b[5] = 0x0000_0100_C000;
        put(&mut c, 0xC000, &hex("7FFF"));
        c.step().unwrap();
        assert_eq!((c.cpu.mem.u16(real(0xC000)), c.cpu.cc.bits()), (0x8000, 2));
        assert_eq!(c.cpu.mem.bytes[0x8E1C] & 0x80, 0x80);
        // AC 000(B5),002(B5), one byte each (C0 00): 7F + 01; ZAC 000(B5),002(B5) a
        // halfword 0100 into a byte (C6 01); CVPB of 4294967296 (F7: 8 bytes packed)
        for (code, data) in [
            ("C000 5000 5002", "7F00 01"),
            ("C601 5000 5002", "0000 0100"),
            ("F700 5000 5008", "0000 0000 0000 0000 0000 0429 4967 296C"),
        ] {
            let mut c = one_instruction(code, 0xF7);
            c.cpu.b[5] = 0x0000_0100_C000;
            put(&mut c, 0xC000, &hex(data));
            c.step().unwrap();
            assert_eq!(c.cpu.mem.u16(real(0x674)), 0x0020, "{code}");
        }
    }

    /// An operation code the S/38's processor does not implement is an implicit SVL whose index
    /// is the operation code (SC21-9037-03 p.6-7), loading byte register E with byte 1 and, by
    /// the instruction's length, B1 and B2 with its operand addresses (p.6-8).  The CRE's IAR is
    /// past the instruction.
    #[test]
    fn an_s38_unimplemented_operation_code_is_an_implicit_svl() {
        // 37 (unassigned, 2 bytes): byte register E <- byte 1
        let mut c = trapping("3721", 0x37);
        c.step().unwrap();
        assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_4000, 0x4000), "SVL table entry 37");
        assert_eq!(c.cpu.b[0xF] & 0xFF00, 0x2100, "byte register E: byte 1");
        assert_eq!(c.cpu.mem.u16(real(0x60C)), 0x93C2, "the CRE's IAR: the next instruction");
        // 0D r,7 (unassigned on the S/38: DIAG is 6D 7, Fig. B-2), 2 bytes, the extender in r(E)'s low digit
        let mut c = trapping("0D37", 0x0D);
        c.step().unwrap();
        assert_eq!((c.cpu.iar, c.cpu.b[0xF] & 0xFF00), (0x4000, 0x3700));
        // 80 extender B (blank in Fig. B-2), 4 bytes: B1 <- 010(B5)
        let mut c = trapping("803B 5010", 0x80);
        c.cpu.b[5] = 0x0000_0100_C000;
        c.step().unwrap();
        assert_eq!((c.cpu.iar, c.cpu.b[1]), (0x4000, 0x0000_0100_C010));
        // 91 extender C (an AS/400 addition, not an S/38 instruction), 4 bytes: trapped, not run
        let mut c = trapping("913C 5010", 0x91);
        c.cpu.b[3] = 0x1234;
        c.cpu.b[5] = 0x0000_0100_C000;
        c.step().unwrap();
        assert_eq!((c.cpu.iar, c.cpu.b[3]), (0x4000, 0x1234), "W3 untouched");
        // A3 (unassigned, 6 bytes): B1 <- 010(B5), B2 <- 020(B6)
        let mut c = trapping("A300 5010 6020", 0xA3);
        c.cpu.b[5] = 0x0000_0100_C000;
        c.cpu.b[6] = 0x0000_0100_D000;
        c.step().unwrap();
        assert_eq!((c.cpu.iar, c.cpu.b[1], c.cpu.b[2]), (0x4000, 0x0000_0100_C010, 0x0000_0100_D020));
        assert_eq!(c.cpu.mem.u16(real(0x60C)), 0x93C6);
        // SSCA (BE 8), an implicit SVL by Fig. B-2
        let mut c = trapping("BE08 5010 6020", 0xBE);
        c.cpu.b[5] = 0x0000_0100_C000;
        c.cpu.b[6] = 0x0000_0100_D000;
        c.step().unwrap();
        assert_eq!(c.cpu.iar, 0x4000);
    }

    /// 00, 40 and FF are reserved: the operation exception X'30', the instruction suppressed
    /// (SC21-9037-03 p.2-20, p.6-7).
    #[test]
    fn s38_operation_codes_00_40_and_ff_are_the_operation_exception() {
        for code in ["0000", "4000 0000", "FF00 0000 0000"] {
            let mut c = trapping(code, 0);
            c.step().unwrap();
            assert_eq!(c.cpu.mem.u16(real(0x674)), 0x0030, "{code}: CRE+74");
            assert_eq!((c.cpu.b[0], c.cpu.iar), (0x0000_0100_4000, 0x4000), "{code}: the exception entry, SVL table entry 0");
        }
    }

}
