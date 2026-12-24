//! Queues and dispatching on the processor: the instructions of [`Queue`], and the SRQ
//! access protocol only they use (monitored SRQ, SRQ busy status, its page pin).  The queue and
//! dispatch machinery itself (`send_count`, `wait_on`, `dispatch`, `maybe_preempt`, the message
//! and TDE chains) is the processor's, below: the lap uses it too.

use super::observe::{self, Observer};
use crate::decode::types::Cc;
use super::view::{fifo_srq, ring_named, List};
use super::{check, prog, real, Bus, Fault, Halt, MachineCheckMode, StoreBy, SysImpi, TaskTimer, M48, R, TASK_INTERVAL_TIMER, TDE_EXCEPTION_CODE};
use crate::address::{Arch, RealAddress, Tde, VirtualAddress};
use crate::decode::queue::Queue;
use crate::decode::types::{Imm4, Reg, Storage};

/// How DQMKM's key and mask compare an SRM's key ([`SysImpi::key_mask_match`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyMask {
    /// Equal where the mask is 0, and a 1 bit in common where it is 1 (or no mask): selected.
    Selected,
    /// A bit differs where the mask is 0: not selected.
    Other,
    /// Equal where the mask is 0, but no masked bit in common: not known.
    Unknown,
}

/// The task's state halfword, at TDE +0x92 on the AS/400 (`79 eE` STTDH writes it): bit `0080`
/// set is system state.  The licensed internal code stores `0080` and `0001` (user state) and
/// keeps a copy in each invocation; nothing else in the processor reads or restores it (SVX
/// does not: SC21-9037-03 p.10-402).  OS/400 V1R1 keeps a lock count in the halfword and
/// issues no STTDH.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TaskState(pub(crate) u16);

/// What `79 eE` STTDH does with its operand ([`TaskState::sttdh`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sttdh {
    /// The operand becomes the task's state.
    Store(TaskState),
    /// The state is left and tested: CC 1 in system state, CC 0 in user state.
    Test(Cc),
}

impl TaskState {
    /// The halfword's offset in the TDE.
    pub(crate) const OFFSET: u32 = 0x92;

    /// System state: bit `0080`.
    pub(crate) fn system(self) -> bool {
        self.0 & 0x80 != 0
    }

    /// STTDH with `operand` in a task whose state is `now`.  The microcode's handler (HLIC
    /// 80840400 `1BFC`) tests the operand's low byte and a processor latch that follows bit
    /// `0080` of the state it last stored, and on one outcome of the operand ends without the
    /// store, with CC 1 when the latch is set and CC 0 when it is clear; otherwise it stores and
    /// leaves the CC.  Read here: a zero low byte is the test, any other operand is stored.
    /// The licensed internal code's operands are `0080`, `0001` and `0000`, the last always
    /// followed by a branch on the CC or a return to one; another operand follows this
    /// reading untested.  The latch is task state the dispatcher reloads at a task switch,
    /// read here from the task's own halfword.
    pub(crate) fn sttdh(operand: u16, now: TaskState) -> Sttdh {
        if operand & 0xFF == 0 {
            Sttdh::Test(Cc::new(u8::from(now.system())))
        } else {
            Sttdh::Store(TaskState(operand))
        }
    }
}

/// Who adds one to a send/receive counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sender<'a> {
    /// The SENDC instruction: the caller decides preemption.
    Sendc,
    /// The processor on HLIC's behalf (a timer, a bus message, a monitored CRE): `why` names it
    /// in the trace, and the dispatch is taken here, with no task switch when `noswitch`.
    Hlic { why: &'a str, noswitch: bool },
}

/// Where an SRQ access the processor suspended resumes (SC21 p.5-14: the interruption point
/// recorded with the busy status, restored when the owner task resumes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Resume {
    /// Not by a monitored-descriptor check of the send (RECM's 0C and 0E; a snapshot without it).
    Other = 0,
    /// The SRQ's exception X'0A': the SRM's check is still to come.
    AfterSrq = 1,
    /// The SRM's exception X'0C', before the enqueue: the send completes.
    AfterSrm = 2,
}

impl Resume {
    fn from_bits(b: u8) -> Self {
        match b {
            1 => Resume::AfterSrq,
            2 => Resume::AfterSrm,
            _ => Resume::Other,
        }
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The System/38 PMCH's logout of a TI to the MCLB at `at` (SC21-9037-03 Fig. 9-1): in the
    /// processor status the address register (the IAR, past the TI) at +24 and the instruction
    /// length at +27; the task status, a CRE image, from +2C: status (flags, base register
    /// specification, instruction length, condition code), the IAR at +30, B0-BF at +32.  The
    /// VMC's machine check handler (#RTIMCH) finds the TI at B0 + IAR - length and takes its code
    /// from the register image; without the logout it read the instruction at address 0.
    fn log_task_status(&mut self, at: RealAddress) {
        let iar = self.cpu.iar.to_be_bytes();
        self.store(at + 0x24, &[iar[0], iar[1], 0, self.cpu.ilc], StoreBy::Processor);
        let mut cre = [0u8; 0x66];
        cre[..4].copy_from_slice(&[0x80, 0x0F, self.cpu.ilc & 7, self.cpu.cc.to_status()]);
        cre[4..6].copy_from_slice(&iar);
        for (n, b) in self.cpu.b.iter().enumerate() {
            cre[6 + 6 * n..12 + 6 * n].copy_from_slice(&(b & M48).to_be_bytes()[2..]);
        }
        self.store(at + 0x2C, &cre, StoreBy::Processor);
    }

    /// TI (SC21 p.10-417): a machine check when the machine is not in machine check mode; in
    /// machine check mode, the check stop state (the run halts with the code).
    ///
    /// The machine check (SC21 p.9-8..9-11, the microcode facility in the run state): the
    /// processor logs it in the machine check log buffer (CAT+0x38), enters machine check
    /// mode, disables task dispatching, stops the task interval timer, and starts the IMP
    /// procedure at CAT+0x40 with the task still current (B0 its address, the IAR its low
    /// halfword, IL 0).  The log: byte 2 the designation 23, byte F the instruction's second
    /// byte and byte 10 its opcode, byte 11 the log busy with a hard machine check (bits 1-2
    /// = 10), and the TI's code where the machine check handler reads it (+0x44; +0x22 on
    /// V1).  On the AS/400 the task status (registers) is not logged; on the System/38 it is
    /// (`log_task_status`).  With no handler or log buffer set up (CAT+0x40 or +0x38 zero)
    /// the processor check stops.
    fn terminate_immediately(&mut self, reg: u8, code: u16) -> R<()> {
        let stop = Fault::Halt(Halt::Terminate { reg, code });
        if self.cpu.machine_check == MachineCheckMode::Handling {
            return Err(stop);
        }
        let (log, handler) = (self.va6(real(0x3A)), self.va6(real(0x42)));
        if u64::from(log) == 0 || u64::from(handler) == 0 {
            return Err(stop);
        }
        let Ok(at) = self.obj(log) else {
            return Err(stop);
        };
        self.store(at + 2, &[0x23], StoreBy::Processor);
        self.store(at + 0xF, &[(reg << 4) | 0x4, 0x0D, 0x40], StoreBy::Processor);
        // (the AS/400's place for the code, `ti_code_at`; on the S/38 +0x44 lies in the task
        // status image, Fig. 9-1, and is left alone)
        if self.cpu.arch == Arch::As400 {
            self.store(at + self.cpu.ti_code_at, &code.to_be_bytes(), StoreBy::Processor);
        } else {
            self.log_task_status(at);
        }
        self.cpu.machine_check = MachineCheckMode::Handling;
        self.cpu.disp_enabled = false;
        self.cpu.clock.task = self.cpu.clock.task.stop(self.cpu.clock.time);
        self.cpu.b[0] = u64::from(handler);
        self.cpu.iar = u64::from(handler) as u16;
        self.cpu.ilc = 0;
        Ok(())
    }

    pub(crate) fn exec_queue(&mut self, insn: Queue) -> R<()> {
        match insn {
            Queue::Etd => {
                // ETD (SC21 p.5-17): the task interval timer runs again for a timed task
                self.cpu.disp_enabled = true;
                if self.cpu.cur.is_some_and(|c| self.timed(c.address())) {
                    self.cpu.clock.task = self.cpu.clock.task.start(self.cpu.clock.time);
                }
                self.dispatch("ETD")?;
            }
            Queue::Dtd => {
                // DTD stops the task interval timer
                self.cpu.disp_enabled = false;
                self.cpu.clock.task = self.cpu.clock.task.stop(self.cpu.clock.time);
            }
            Queue::Rmcm => {
                // RMCM (SC21 p.10-324): the reported machine check has been processed; the
                // next one is logged and reported
                self.cpu.machine_check = MachineCheckMode::Normal;
            }
            Queue::Ti { code: reg } => {
                let a = reg;
                let code = self.r(a) as u16;
                if self.tracing() {
                    self.emit(&format!("TI (terminate immediately) R{a:X}={code:04X}"));
                }
                return self.terminate_immediately(a.index() as u8, code);
            }
            Queue::CurrentTde { tde } => {
                let a = tde;
                // B(a) <- the current TDE, by the address it was enqueued with (virtual for
                // VLIC's own tasks)
                let t = self.task();
                self.cpu.b[a.index()] = self.tde_va_of(t).into();
            }
            Queue::MonitoredTdeNoop => {
                // An unnamed AS/400 extender, a no-op (its semantics, if any, not known; the
                // licensed internal code issues it on the way out of the monitored-TDE handler,
                // where a no-op lets the retried RECM wait normally).
            }
            Queue::BitAddress { byte, bit, map } => {
                // An unnamed AS/400 opcode (unassigned on S/38); its semantics from the licensed
                // internal code's use, a COMPUTE BIT ADDRESS: B(r1) <- EA + (R(r2) >> 3), the
                // byte holding bit R(r2) of the bit map at EA; R(r2) <- 0x80 >> (R(r2) & 7), its
                // mask (only the low byte is used).  CC unchanged.
                let (a, e, ad) = (byte, bit, self.ea_of(map));
                let n = self.r(e);
                self.cpu.b[a.index()] = (ad + (n >> 3)).into();
                self.set_r(e, 0x80 >> (n & 7));
            }
            Queue::Sendc { options, counter } => {
                // SENDC
                let (i, ad) = (options.value(), self.ea_of(counter));
                let src = self.obj_q(ad)?;
                self.traffic_va = ad.into();
                let moved = self.send_count(src, Sender::Sendc)?;
                if self.tracing() {
                    for &t in &moved {
                        self.tname_of(Some(t.into()));
                    }
                }
                self.maybe_preempt(&moved, i & 1 != 0)?;
            }
            Queue::Recc { options, counter } => {
                // RECC
                let (i, ad) = (options.value(), self.ea_of(counter));
                let src = self.obj_q(ad)?;
                let cnt = self.cpu.mem.u16(src + 8) as u64;
                let lim = self.cpu.mem.u16(src + 10) as u64;
                if cnt >= lim {
                    let sa = self.counter_addr(src);
                    self.w16(sa + 8, cnt - lim)?;
                    self.traffic_va = ad.into();
                    self.note_traffic(src, false);
                    // Not documented: the AS/400's immediate 0x20 (SC21 has I = 0) takes the
                    // SRC as a LOCK and records the holder's TDE at +0x12, past the architected
                    // 12 bytes.  Whatever the descriptor: its bit 7 (0x01) only chooses whether a
                    // send wakes the first waiter or all of them (SC21 p.5-13), and the licensed
                    // internal code takes locks of both kinds this way, then releases one only
                    // when +0x12 names its own TDE.  It never stores that field itself but reads
                    // it when the lock is contended, so a null there would fault.  Left as is on
                    // release (a stale holder, not a null).
                    if i & 0x20 != 0 && self.cpu.arch == Arch::S38 {
                        return self.stop_not_in_arch(format!("RECC with I = {i:02X}: the AS/400's lock form (on the S/38 an invalid I field, exception 18, SC21 p.6-25)"));
                    }
                    if i & 0x20 != 0 {
                        if let Some(t) = self.cpu.cur.map(Tde::address) {
                            let tv = self.tde_va_of(t);
                            self.wr(sa + 0x12, &tv.bits().to_be_bytes()[2..])?;
                        }
                    }
                } else {
                    return self.wait_on(src, "RECC", None);
                }
            }
            Queue::Sendm { msg, options, queue } => {
                // SENDM
                let (b1, ib, ad) = (msg, options.value() as usize, self.ea_of(queue));
                let q = self.obj(ad)?;
                let m = self.obj(self.cpu.va(b1))?;
                self.srq_access(q, ad, Some(m), "SENDM")?;
                self.set_msg_va(m, self.cpu.va(b1));
                self.traffic_va = ad.into();
                self.enq_msg(q, m, ib as u8)?;
                let moved = self.wake_waiters(q)?;
                if self.tracing() {
                    let w = self.where_(self.vr(q).into());
                    let wakes = if moved.is_empty() {
                        String::new()
                    } else {
                        let n: Vec<String> =
                            moved.iter().map(|&t| self.tname_of(Some(t.into()))).collect();
                        format!(" wakes {}", n.join(","))
                    };
                    let k = self.msg_key_hex(q, m);
                    self.emit(&format!("SENDM SRM {m:06X} key {k} -> SRQ {q:06X} {w}{wakes}"));
                }
                self.maybe_preempt(&moved, ib & 1 != 0)?;
            }
            Queue::Sendmw { msg, search, queue } => self.sendmw(msg, search, queue)?,
            Queue::Eqm { msg, options, queue } => {
                // EQM
                let (b1, ib, ad) = (msg, options.value() as usize, self.ea_of(queue));
                let q = self.obj(ad)?;
                let m = self.obj(self.cpu.va(b1))?;
                self.srq_access(q, ad, Some(m), "EQM")?;
                self.set_msg_va(m, self.cpu.va(b1));
                self.traffic_va = ad.into();
                self.enq_msg(q, m, ib as u8)?;
                if self.tracing() {
                    let w = self.where_(self.vr(q).into());
                    let k = self.msg_key_hex(q, m);
                    self.emit(&format!("EQM SRM {m:06X} key {k} -> {q:06X} {w}"));
                }
            }
            Queue::Recm { msg, search, queue, key } | Queue::Dqm { msg, search, queue, key } => {
                // RECM / DQM
                let recm = matches!(insn, Queue::Recm { .. });
                let (b1, ib) = (msg, search.value());
                let a2 = self.ea_of(queue);
                let a3 = self.ea_of(key);
                let q = self.obj_q(a2)?;
                let name = if recm { "RECM" } else { "DQM" };
                self.srq_access(q, a2, None, name)?;
                if ib & 0xE == 0 {
                    return prog(0x18, format!("{name} search type 000x"));
                }
                self.traffic_va = a2.into();
                let (m, left) = self.deq_msg(q, ib, a3)?;
                self.traffic_va = 0;
                let Some(m) = m else {
                    if recm {
                        // SC21 p.2-20 (exception 0E 'monitored descriptor TDE': TDE access
                        // attempted when its byte 1 is nonzero, suspended) and p.5-6 (TDE+14
                        // exception mask, bit 7 = monitored TDE header allowed).  A RECM that
                        // would put such a TDE on the wait list raises 0E instead, so the
                        // exception handler can run the process's pending events before the
                        // task waits (without it those events are never seen).
                        if let Some(t) = self.cpu.cur.map(Tde::address) {
                            if self.m8(t + 1) != 0 && self.m8(t + 0x14) & 0x01 != 0 {
                                self.srq_suspend(q, a2, "RECM (0E)", Resume::Other);
                                self.cpu.ilc = 0;
                                return Err(Fault::Prog(super::Access {
                                    code: 0x0E,
                                    why: format!("monitored descriptor TDE {t:06X} (byte 1 {:02X}) would wait on {q:06X}", self.m8(t + 1)),
                                    nullify: true,
                                    va: None,
                                }));
                            }
                        }
                        let klen = self.m8(q + 9) as usize + 1;
                        let key = if ib & 0xE != 0xE { self.rd(a3, klen).ok() } else { None };
                        return self.wait_on(q, "RECM", key.map(|k| (ib, k)));
                    }
                    self.cpu.cc = Cc::new(3);
                    return Ok(());
                };
                self.cpu.b[b1.index()] = self.msg_va_of(m).into();
                if !recm {
                    self.cpu.cc = Cc::new(if left != 0 { 0 } else { 1 });
                }
                if self.m8(m + 1) != 0 {
                    // SC21 p.2-19 / p.6-16..17: a MONITORED SRM (descriptor byte 1 nonzero)
                    // received by RECM or DQM: exception 0C 'monitored descriptor SRM', taken
                    // after the SRM is dequeued; the instruction is suspended.  B(r1) is loaded
                    // (the handler reads the received SRM from it), the IAR stays at the
                    // instruction and the ILC is 0: the handler finds the instruction at the
                    // saved IAR - ILC and advances the saved IAR itself.
                    if self.m8(m + 1) & 0x40 != 0 {
                        // A queue's LAST available element (byte 1 40; read as: its dequeue
                        // signals an SRM access exception and processing continues).  Its
                        // handler returns WITHOUT advancing the saved IAR, so the RECM must not
                        // be nullified: re-executed on the now-empty queue it would raise 0A, and
                        // a one-message queue that is not extendible would be 'full' at its first
                        // message.  Here the RECM completes (B(r1) loaded, IAR past it, ILC 6:
                        // IAR - ILC still finds it) and 0C follows.
                        return Err(Fault::Prog(super::Access {
                            code: 0x0C,
                            why: format!("monitored descriptor SRM {m:06X} (byte 1 {:02X}) received from {q:06X}, completed", self.m8(m + 1)),
                            nullify: false,
                            va: None,
                        }));
                    }
                    self.srq_suspend(q, a2, name, Resume::Other);
                    self.cpu.ilc = 0;
                    self.monitored_cre_taken(q, m, false)?;
                    return Err(Fault::Prog(super::Access {
                        code: 0x0C,
                        why: format!("monitored descriptor SRM {m:06X} (byte 1 {:02X}) received from {q:06X}", self.m8(m + 1)),
                        nullify: true,
                        va: None,
                    }));
                }
            }
            Queue::Eqtde { tde, queue } => {
                let (b1, ad) = (tde, self.ea_of(queue));
                // EQTDE: the TDE is enqueued by the address given (SC21 p.10-196), virtual for
                // VLIC's own tasks; the processor keeps it for the chains and for '0D r,9'.
                let t = self.obj(self.cpu.va(b1))?;
                self.set_tde_va(t, self.cpu.va(b1));
                let q = self.obj_q(ad)?;
                self.enq_tde(q, t)?;
                if self.tracing() {
                    self.tname_of(Some(t.into()));
                }
            }
            Queue::Dqtde { tde, queue } => {
                let (b1, ad) = (tde, self.ea_of(queue));
                // DQTDE: CC 0 more / 1 none left / 3 not on the queue
                let t = self.obj(self.cpu.va(b1))?;
                let q = self.obj(ad)?;
                let ok = self.deq_tde(q, t)?;
                self.cpu.cc = Cc::new(if !ok {
                    3
                } else if self.tde_list(q)?.is_empty() {
                    1
                } else {
                    0
                });
                if self.tracing() {
                    self.tname_of(Some(t.into()));
                }
            }
            Queue::ExchangePriority { priority, tde } => {
                let (b1, ad) = (priority, self.ea_of(tde));
                // An unnamed AS/400 extender (not in S/38 Fig.B-2), read as: exchange W(r1) with
                // the TDE's priority word (TDE+8, SC21 p.2-15), CC by the logical compare of
                // the new priority with the old; its semantics from the licensed internal code's
                // use.  The caller dequeues the TDE first and requeues it after, which puts the
                // TDE at its new place in priority sequence.
                let t = self.obj(ad)?;
                let old = self.cpu.mem.u32(t + 8) as u64;
                let new = self.w(b1);
                self.w32(self.vr(t + 8), new)?;
                self.set_w(b1, old);
                self.cpu.cc = Cc::new(if new == old { 0 } else if new < old { 1 } else { 2 });
            }
            Queue::Dtdq { .. } => {
                // DTDQ (SC21 p.10-170): re-latch the mode bits, invoke the dispatcher
                if let Some(c) = self.cpu.cur.map(Tde::address) {
                    self.cpu.ctl = self.m8(c + 0xC);
                }
                self.dispatch("DTDQ")?;
            }
            Queue::Form6d8 { .. } => {
                // An unnamed AS/400 extender; its operand unused: a no-op
            }
            Queue::Sttdh { source } => {
                let t = self.task();
                match TaskState::sttdh(self.r(source) as u16, TaskState(self.cpu.mem.u16(t + TaskState::OFFSET))) {
                    Sttdh::Store(v) => self.put_noted(t + TaskState::OFFSET, &v.0.to_be_bytes()),
                    Sttdh::Test(cc) => self.cpu.cc = cc,
                }
            }
            Queue::DequeueByKey { msg, search, queue, arg } => self.find_entry(msg, search, queue, arg, true)?,
            Queue::FindByKey { msg, search, queue, arg } => self.find_entry(msg, search, queue, arg, false)?,
            Queue::Dqmkm { msg, queue, arg } => self.dqmkm(msg, queue, arg)?,
        }
        Ok(())
    }

    /// SENDMW, SEND MESSAGE AND WAIT (SC21-9037 p.10-341): the SRM B(msg) addresses is
    /// enqueued on the SRQ at `queue` as SENDM enqueues it (bit 15 of the I-field not used);
    /// every TDE on the SRQ's wait list moves to its TDQ; descriptor bit 6 (0x02) of the SRM
    /// and of the current TDE is set; the current TDE leaves the prime TDQ and the dispatcher
    /// runs.  The task resumes past the SENDMW when its TDE is put back on a TDQ, by the
    /// address the program stored at SRM+0x7A (p.5-12); that field outside the SRM's page is
    /// a machine check.  With task dispatching disabled the task cannot wait: a machine
    /// check, as an unsatisfied receive (p.5-17).
    fn sendmw(&mut self, msg: Reg, search: Imm4, queue: Storage) -> R<()> {
        let (b1, ib, ad) = (msg, search.value() & 0xE, self.ea_of(queue));
        let t = self.task();
        if !self.cpu.disp_enabled {
            return check("SENDMW while task dispatching is disabled = machine check (SC21 p.5-17)".into());
        }
        let q = self.obj(ad)?;
        self.srq_access(q, ad, None, "SENDMW")?;
        let mva = self.cpu.va(b1);
        let m = self.obj(mva)?;
        if mva.page_offset() + 0x80 > 0x200 {
            return check(format!("SENDMW: the TDE address field of SRM {mva:012X} (+7A..+7F) is not in its page = machine check (SC21 p.5-12)"));
        }
        self.set_msg_va(m, mva);
        self.traffic_va = ad.into();
        self.enq_msg(q, m, ib)?;
        let moved = self.wake_waiters_all(q, true)?;
        self.w8(self.vr(m), (self.m8(m) | 0x02) as u64)?;
        let ta = self.named(t, self.cpu.tde_va.get(&u64::from(t)).copied());
        self.w8(ta, (self.m8(t) | 0x02) as u64)?;
        let p = self.prime()?;
        self.deq_tde(p, t)?;
        if self.tracing() {
            let w = self.where_(self.vr(q).into());
            let n: Vec<String> = moved.iter().map(|&x| self.tname_of(Some(x.into()))).collect();
            self.emit(&format!("SENDMW SRM {m:06X} -> SRQ {q:06X} {w} wakes [{}], the sender waits", n.join(",")));
        }
        self.dispatch("SENDMW")
    }

    /// `B6 r,t q,arg` (not on S/38): DEQUEUE BY AN EXPLICIT KEY -- DQM's
    /// operands (op1 the SRQ, I = B(r) and the search type, CC 0 more left / 1 none left / 3 not
    /// found) with the key described at op2 instead of the queue's key length: `+0` 00, `+1` the
    /// key length - 1, `+2` a halfword (0 in the forms modelled), `+4..` the key, compared with
    /// the SRM's key field (+8) from byte `+0` of it: `0A 03 0000` + 4 bytes compares bytes
    /// 10..13 of a 14-byte key, `00 05 0000` + 6 bytes its first six.  An AS/400 addition; its
    /// semantics from the licensed internal code's use (an SRM found this way is dequeued and
    /// may be enqueued again after an update).
    ///
    /// The I-field search type is DQM's (SC21 p.10-164): bits 12/13/14 = the SRM's key `=`,
    /// `<`, `>` the search key, ORed; 000x satisfies no key and is a specification exception,
    /// the operation suppressed; 111x takes the first SRM, the key value ignored.
    ///
    /// `B3`, the same operands, FINDS without dequeuing (the SRM stays on the queue): CC 0
    /// found, 3 not found.
    fn find_entry(&mut self, msg: Reg, search: Imm4, queue: Storage, arg: Storage, dequeue: bool) -> R<()> {
        let (r, ib, a1, a2) = (msg, search.value(), self.ea_of(queue), self.ea_of(arg));
        if ib & 0xE == 0 {
            return prog(0x18, format!("{} search type 000x", if dequeue { "B6" } else { "B3" }));
        }
        let q = self.obj(a1)?;
        let arg = self.rd(a2, 4)?;
        // bytes 2-3 of the argument are not part of it (a caller may set bytes 0-1 and the key
        // at +4 only, leaving what the area held before)
        let (at, klen) = (arg[0] as u64, arg[1] as usize + 1);
        let key = if ib & 0xE != 0xE { Some(self.rd(a2 + 4, klen)?) } else { None };
        let mut l = self.lst(q, List::Messages)?;
        for k in 0..l.len() {
            let y = l[k];
            let hit = match &key {
                None => true,
                Some(key) => {
                    let have = &self.cpu.mem.bytes[(y + 8 + at as u32).index()..(y + 8 + at as u32).index() + klen];
                    Self::keycmp(have, key, ib & 0xE)
                }
            };
            if hit {
                self.cpu.b[r.index()] = self.msg_va_of(y).into();
                if !dequeue {
                    self.cpu.cc = Cc::new(0);
                    return Ok(());
                }
                l.remove(k);
                self.setlst(q, List::Messages, &l)?;
                if l.is_empty() {
                    // as `deq_msg_matching`'s, the emptied list's first-message address is zeros
                    self.w48(self.named(q, self.cpu.q_va.get(&u64::from(q)).copied()) + List::Messages.head(), 0)?;
                }
                // through the address VLIC named the SRM by: a V=R store left a pageable frame
                // clean, and a page dropped clean came back with the SRM still marked enqueued
                let ya = self.named(y, self.cpu.msg_va.get(&u64::from(y)).copied());
                self.w8(ya, (self.m8(y) & !0x0C) as u64)?;
                self.cpu.cc = Cc::new(if l.is_empty() { 1 } else { 0 });
                return Ok(());
            }
        }
        self.cpu.cc = Cc::new(3);
        Ok(())
    }

    /// `BE rF` DQMKM, DEQUEUE MESSAGE BY KEY AND MASK (not on S/38; the semantics from the
    /// licensed internal code's use): DQM's dequeue from the SRQ at op1 into B(r), the SRM
    /// selected by the 16 bytes at op2 -- an 8-byte search key, then an 8-byte mask -- against
    /// the SRM's 8-byte key (+8).  Where a mask bit is 0 the SRM's key bit must equal the search
    /// key's.  Where it is 1 the bit is not compared for equality; an SRM whose key has a 1 bit
    /// there in common with the search key is selected (an all-zero mask is a plain equal
    /// compare).  The first SRM of the queue selected is unlinked as DQM unlinks it; B(r) <- its
    /// address, CC 0 when messages are left on the queue, 1 when it was the last.  None selected
    /// (or the queue empty): CC 3, B(r) and the queue unchanged.  It never waits and moves no
    /// TDE.  The SRQ's busy and monitored protocol is DQM's.
    ///
    /// Not implemented (a clean stop, nothing changed): an SRM equal where the mask is 0 whose
    /// masked bits have no 1 bit in common with the search key's (whether it is selected is not
    /// known), a nonempty SRQ whose keys are not 8 bytes, and a monitored SRM (descriptor byte 1
    /// nonzero) that would be selected.
    fn dqmkm(&mut self, r: Reg, queue: Storage, arg: Storage) -> R<()> {
        let (a1, a2) = (self.ea_of(queue), self.ea_of(arg));
        let q = self.obj_q(a1)?;
        self.srq_access(q, a1, None, "DQMKM")?;
        let km = self.rd(a2, 16)?;
        if self.m8(q) & 0x08 == 0 {
            self.cpu.cc = Cc::new(3);
            return Ok(());
        }
        let klen = self.m8(q + 9) as usize + 1;
        if klen != 8 {
            return Err(Fault::NotImpl(format!(
                "DQMKM on SRQ {q:06X} with {klen}-byte keys"
            )));
        }
        let (key, mask) = (&km[..8], &km[8..]);
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
        self.traffic_va = a1.into();
        let taken = self.deq_msg_matching(q, klen, |x, b1| match Self::key_mask_match(x, key, mask) {
            KeyMask::Other => Ok(false),
            KeyMask::Selected if b1 != 0 => {
                Err(format!("DQMKM selecting a monitored SRM (descriptor byte 1 {b1:02X}) on SRQ {q:06X}"))
            }
            KeyMask::Selected => Ok(true),
            KeyMask::Unknown => Err(format!(
                "DQMKM on SRQ {q:06X}: SRM key {} against key {} mask {}, equal where the mask is 0 and no masked bit in common",
                hex(x),
                hex(key),
                hex(mask)
            )),
        });
        self.traffic_va = 0;
        let (m, left) = taken?;
        let Some(m) = m else {
            self.cpu.cc = Cc::new(3);
            return Ok(());
        };
        self.cpu.b[r.index()] = self.msg_va_of(m).into();
        self.cpu.cc = Cc::new(if left != 0 { 0 } else { 1 });
        if self.tracing() {
            let (k, mk, got) = (hex(key), hex(mask), self.msg_key_hex(q, m));
            self.emit(&format!(
                "DQMKM SRM {m:06X} key {got} <- SRQ {q:06X} by key {k} mask {mk}"
            ));
        }
        Ok(())
    }

    /// DQMKM's comparison of SRM key `x` with search key `key` under `mask` (the same length).
    fn key_mask_match(x: &[u8], key: &[u8], mask: &[u8]) -> KeyMask {
        let bytes = || x.iter().zip(key).zip(mask).map(|((&x, &k), &m)| (x, k, m));
        if !bytes().all(|(x, k, m)| (x ^ k) & !m == 0) {
            KeyMask::Other
        } else if mask.iter().all(|&m| m == 0) || bytes().any(|(x, k, m)| x & k & m != 0) {
            KeyMask::Selected
        } else {
            KeyMask::Unknown
        }
    }

    /// SC21 p.2-20 (exception 0A 'monitored descriptor SRQ': SRQ access attempted when its
    /// byte 1 is nonzero, suspended) and p.5-6 (TDE+14 exception mask, bit 5 = monitored SRQ
    /// header allowed).  A queue's last free entry is a monitored SRM (byte 1 40); once its
    /// handler has marked the queue header monitored, the re-executed RECM must raise 0A so
    /// the 0A handler can extend the queue.  Without it the RECM waits on the empty pool for
    /// ever.
    fn monitored_srq(&mut self, q: RealAddress, va: VirtualAddress, name: &str) -> R<()> {
        if self.m8(q + 1) == 0 {
            return Ok(());
        }
        let Some(t) = self.cpu.cur.map(Tde::address) else { return Ok(()) };
        if self.m8(t + 0x14) & 0x04 == 0 {
            return Ok(());
        }
        self.srq_suspend(q, va, name, Resume::AfterSrq);
        self.cpu.ilc = 0;
        Err(Fault::Prog(super::Access {
            code: 0x0A,
            why: format!("monitored descriptor SRQ {q:06X} (byte 1 {:02X}) accessed by {name}", self.m8(q + 1)),
            nullify: true,
            va: None,
        }))
    }

    /// SC21 p.5-14..15 (Send/Receive Queue Busy Status): an SRQ-access instruction
    /// (SENDM, EQM, RECM, DQM, Figure 5-1) that the processor interrupts before completion --
    /// a page fault on the message, SRM or TDE, or a monitored-descriptor exception 0A/0C/0E --
    /// leaves the queue BUSY: descriptor byte 0 bit 5 set, the owner task's TDE address in
    /// header bytes 12-17, and the pin count of the page holding the SRQ incremented when the
    /// page is V=V.  Any other task's access to a busy SRQ is nullified with exception 04
    /// (descriptor access busy); the owner's next access is the resumption: busy off, the page
    /// unpinned, the instruction goes on from the interruption point recorded (`Resume`).  Any
    /// access by the owner is taken for the resumption: the processor compares the TDE alone, and
    /// another access by the owner while the queue is busy is "unpredictable" (p.5-15's note).
    ///
    /// The 0A handler extends the queue and UNPINS its page with HWA -- the pin it undoes is
    /// this one.  Without the protocol the unpin underflows and the queue is open to every
    /// other task while the handler runs.
    fn srq_busy_check(&mut self, q: RealAddress, va: VirtualAddress, name: &str) -> R<Option<Resume>> {
        let Some(t) = self.cpu.cur.map(Tde::address) else { return Ok(None) };
        if self.m8(q) & 0x04 == 0 {
            return Ok(None);
        }
        let owner = self.ra6(q + 0x12) & M48;
        let me = u64::from(self.tde_va_of(t));
        if owner == me {
            // the owner resumes its interrupted access (our instructions restart whole)
            let b0 = self.m8(q) & !0x04;
            self.put_noted(q, &[b0]);
            self.srq_pin(q, va, false, name);
            return Ok(Some(self.cpu.srq_resume.remove(&u64::from(q)).map_or(Resume::Other, Resume::from_bits)));
        }
        self.cpu.ilc = 0;
        Err(Fault::Prog(super::Access {
            code: 0x04,
            why: format!("SRQ {q:06X} busy (owner TDE {owner:012X}) accessed by {name} in task {t:06X}"),
            nullify: true,
            va: None,
        }))
    }

    /// An SRQ access by SENDM, SENDMW, EQM, RECM or DQM: the busy protocol, then the monitored
    /// checks -- the SRQ's, then the SRM's for the send and enqueue that name theirs (`srm`:
    /// SC21 p.6-16's sequence, SRQ 1, SRM 2).  A resumed access goes on from where it was
    /// suspended (p.5-14, `Resume`): after the SRM's exception X'0C' it completes, checking
    /// nothing again (the 0C handler returns to the send of a
    /// queue's last free entry, byte 1 X'40', for the processor to complete it: checked again,
    /// the send would be suspended for ever); after the SRQ's X'0A' the SRM is still to be
    /// checked.  The System/38 does not check the SRQ again (SC21-9037-03 p.6-16: the VMC's
    /// handler returns without unmarking a queue whose byte 1 lacks X'C0', so a re-check would
    /// raise X'0A' for ever); the AS/400 re-checks it (`monitored_srq`'s note).
    fn srq_access(&mut self, q: RealAddress, va: VirtualAddress, srm: Option<RealAddress>, name: &str) -> R<()> {
        let s38 = self.cpu.arch == Arch::S38;
        match self.srq_busy_check(q, va, name)? {
            Some(Resume::AfterSrm) => return Ok(()),
            Some(Resume::AfterSrq) if s38 => {}
            Some(Resume::Other) if s38 => return Ok(()),
            _ => self.monitored_srq(q, va, name)?,
        }
        match srm {
            Some(m) => self.monitored_srm(q, va, m, name),
            None => Ok(()),
        }
    }

    /// SC21 p.6-15..16 (Descriptor Access Exceptions): a SENDM or EQM whose SRM is MONITORED
    /// (descriptor byte 1 nonzero) takes exception 0C BEFORE the element is enqueued, when the
    /// task's exception mask allows it (TDE+14 bit 6, p.2-15): the instruction is suspended,
    /// the queue set busy for the task and its page pinned (p.5-14, `srq_suspend`).  The
    /// S/38's handler for it (#PMSRMAC) touches neither busy nor pin, and the first-level
    /// handler advances the IAR past the instruction, so both are left to the task's own code.
    /// #PMMATQM (Materialize Queue Messages) counts on that: it enqueues a monitored dummy
    /// (descriptor 60 08) only to have the processor make the queue busy for it, unpins the page
    /// with HVVA (p.10-237) at once, walks the messages while every other task's access is
    /// nullified with exception 04, and clears busy by hand at the end.  Without the exception
    /// the dummy is enqueued, nothing is pinned, and the HVVA underflows: public issue #225.
    ///
    /// Every IMPI processor's.  OS/400 V1's #PMMATQM is the System/38's in this; V2's and V3's
    /// enqueues the dummy at either end and walks from the head or its successor by the queue's
    /// kind, and keeps #PMSRMAC, the System/38's handler byte for byte.  Without the exception
    /// the HWA after the dummy's EQM underflows the pin count (public issue #289: QMHRDQM,
    /// Retrieve Data Queue Message, on V3R1; V1R1's Work with Network Files).  Raised on V2 and
    /// V3 before a resumed access went on from its interruption point, V3R2's IPL stopped after
    /// C9002A90 and the V2R1 and V3R2 OS installs stalled in the restore: the resumed send was
    /// checked again and suspended for ever.  With the resumption point kept (`srq_access`)
    /// they run, the restore's sends of byte 1 X'40' and X'80' taking the 0C and completing.
    fn monitored_srm(&mut self, q: RealAddress, va: VirtualAddress, m: RealAddress, name: &str) -> R<()> {
        if self.m8(m + 1) == 0 {
            return Ok(());
        }
        let Some(t) = self.cpu.cur.map(Tde::address) else { return Ok(()) };
        if self.m8(t + 0x14) & 0x02 == 0 {
            return Ok(());
        }
        self.srq_suspend(q, va, name, Resume::AfterSrm);
        self.cpu.ilc = 0;
        Err(Fault::Prog(super::Access {
            code: 0x0C,
            why: format!("monitored descriptor SRM {m:06X} (byte 1 {:02X}) enqueued to {q:06X} by {name}: taken before the enqueue", self.m8(m + 1)),
            nullify: true,
            va: None,
        }))
    }

    /// The processor interrupts an access to the SRQ at real `q` (named by `va`): busy on,
    /// owner and interruption point (`at`) recorded, page pinned (`srq_busy_check`).  A queue
    /// already busy for this task (the 0C handler completes the instruction itself, then the 0A
    /// of the re-executed one) keeps its one pin; the interruption point is the latest.
    fn srq_suspend(&mut self, q: RealAddress, va: VirtualAddress, name: &str, at: Resume) {
        let Some(t) = self.cpu.cur.map(Tde::address) else { return };
        self.cpu.srq_resume.insert(q.into(), at as u8);
        if self.m8(q) & 0x04 != 0 {
            return;
        }
        let b0 = self.m8(q) | 0x04;
        self.put_noted(q, &[b0]);
        let me = self.tde_va_of(t);
        self.put_noted(q + 0x12, &me.bits().to_be_bytes()[2..]);
        self.srq_pin(q, va, true, name);
    }

    /// Pin (or unpin) the page holding the SRQ at real `q` when it is V=V: the count HWA's
    /// pin-count bits keep (SC21 p.10-237): PD entry byte 4 on the AS/400, byte 8 of the
    /// S/38's 16-byte entry (bits 64-71, p.10-242).
    pub(super) fn srq_pin(&mut self, q: RealAddress, va: VirtualAddress, pin: bool, name: &str) {
        if self.is_vr(va) {
            return;
        }
        // the queue is in main store and its virtual address translated to it: its entry exists
        let at = if self.cpu.arch == Arch::S38 {
            match self.cpu.s38_lookup(va) {
                Ok(super::storage::Lookup::Present { entry, .. }) => Some(entry.address() + 8),
                _ => None,
            }
        } else {
            self.cpu.pd_entry(q.frame()).map(|e| e.pin_count())
        };
        let Some(at) = at else { return };
        let n = self.m8(at);
        let m = if pin { n.checked_add(1) } else { n.checked_sub(1) };
        let Some(m) = m else {
            let w = self.where_(self.ipc);
            self.operator_notes.push(format!(
                "UNBALANCED PIN: SRQ busy {} of frame {:06X} (VA {:012X}) at a pin count of {n}, by {w} ({name}) in task {:06X} (step {}); left as it is",
                if pin { "pin" } else { "unpin" },
                RealAddress::from(q.frame()),
                va,
                self.cpu.cur.map_or(0, u64::from),
                self.cpu.steps
            ));
            return;
        };
        self.put_noted(at, &[m]);
        if self.tracing() {
            let w = self.where_(self.ipc);
            self.emit(&format!(
                "SRQ busy {} {va} (frame {:06X}): pin count {n} -> {m} by {w} ({name})",
                if pin { "pin" } else { "unpin" },
                RealAddress::from(q.frame())
            ));
        }
        let by = format!("SRQ busy ({name})");
        self.observer.page(&view!(self), &super::observe::PageEvent::Pinned { frame: q.frame(), page: va, before: n, after: m, by: &by });
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    // ------------------------------------------------------------------ TDE state
    pub(crate) fn save_state(&mut self, t: RealAddress) -> R<()> {
        let old = self.cpu.mem.u32(t + 0x2C) as u64;
        let st = (old & 0xFFFF_0000) | ((self.cpu.ilc as u64 & 7) << 8) | self.cpu.cc.to_status() as u64;
        self.w32(self.vr(t + 0x2C), st)?;
        self.w16(self.vr(t + 0x30), self.cpu.iar as u64)?;
        let mut regs = [0u8; 96];
        for (i, x) in self.cpu.b.iter().enumerate() {
            regs[6 * i..6 * i + 6].copy_from_slice(&x.to_be_bytes()[2..]);
        }
        self.wr(self.vr(t + 0x32), &regs)
    }

    /// Whether the TDE is timed: control mode byte X'0C' bit 5 (SC21 p.5-5/5-6; the OCR of
    /// p.5-17 reads 'byte hex 12').
    pub(crate) fn timed(&self, t: RealAddress) -> bool {
        self.m8(t + 0xC) & 0x04 != 0
    }

    /// Whether task `t` is timed and its TDE's exception code (+98) holds a task interval timer
    /// exception it has yet to take.
    pub(crate) fn task_timer_owed(&self, t: Option<RealAddress>) -> bool {
        t.is_some_and(|t| self.timed(t) && self.cpu.mem.u16(t + TDE_EXCEPTION_CODE) & TASK_INTERVAL_TIMER != 0)
    }

    /// The task interval timer at a task switch (SC21 p.5-17): the residual into the old
    /// timed task's time quantum (TDE+24), the new timed task's quantum loaded and counting.
    fn switch_task_timer(&mut self, old: Option<RealAddress>, new: Option<RealAddress>) -> R<()> {
        let tod = self.cpu.clock.time;
        if let Some(o) = old.filter(|&o| self.timed(o)) {
            let left = self.cpu.clock.task.value(tod);
            self.wr(self.vr(o + 0x24), &left.to_be_bytes())?;
        }
        self.cpu.clock.task = match new.filter(|&n| self.timed(n)) {
            Some(n) => TaskTimer::running(self.cpu.mem.u64(n + 0x24), tod),
            None => self.cpu.clock.task.stop(tod),
        };
        // a quantum loaded below zero does not pass zero again; the exception it passed zero with
        // is still in the TDE's exception code if the task was switched away before taking it
        self.cpu.task_timer_above = self.cpu.clock.task.at_or_above_zero(tod);
        self.cpu.task_timer_owed = self.task_timer_owed(new);
        Ok(())
    }

    fn load_state(&mut self, t: RealAddress) {
        let st = self.cpu.mem.u32(t + 0x2C);
        self.cpu.cc = Cc::from_status(st as u8);
        self.cpu.iar = self.cpu.mem.u16(t + 0x30);
        for i in 0..16 {
            self.cpu.b[i] = self.ra6(t + 0x32 + 6 * i as u32);
        }
        self.cpu.ctl = self.m8(t + 0xC);
    }

    // ------------------------------------------------------------------ queues (SC21 ch.5)
    // A FIFO SRQ (descriptor bits 0-2 = 110, `fifo_srq`) keeps its messages in a ring: First
    // Message Address names the last SRM, whose next address names the first.
    // Elements: next +2, descriptor byte 0 0x08 = not last, 0x04 = enqueued.
    /// Whether SRQ `q`, whose First Message Address names `named`, holds its SRMs in a ring
    /// (`fifo_srq`): a FIFO SRQ whose messages were enqueued before Solstice kept the ring (a
    /// disk installed earlier) still holds a chain, and is read as one until its next change.
    fn ring(&self, q: RealAddress, named: RealAddress) -> bool {
        ring_named(self.m8(q), self.m8(named), self.ra6(named + 2))
    }

    pub(crate) fn lst(&mut self, q: RealAddress, list: List) -> R<Vec<RealAddress>> {
        let mut out: Vec<RealAddress> = Vec::new();
        if self.m8(q) & list.flag() == 0 {
            return Ok(out);
        }
        let mut a = self.va6(q + list.head() as u32);
        let mut x = self.obj(a)?;
        if list == List::Messages && self.ring(q, x) {
            // the address names the last SRM; the first is the one the last's next address names
            a = self.va6(x + 2);
            x = self.obj(a)?;
        }
        loop {
            if out.contains(&x) {
                return check(format!("queue {q:06X}: loop at {x:06X}"));
            }
            out.push(x);
            if list == List::Messages {
                if !self.is_vr(a) {
                    self.cpu.msg_va.insert(x.into(), a.into());
                } else {
                    self.cpu.msg_va.entry(x.into()).or_insert(a.into());
                }
            } else if !self.is_vr(a) {
                self.cpu.tde_va.entry(x.into()).or_insert(a.into());
            }
            if self.m8(x) & 0x08 == 0 {
                return Ok(out);
            }
            a = self.va6(x + 2);
            x = self.obj(a)?;
        }
    }

    pub(crate) fn setlst(&mut self, q: RealAddress, list: List, elems: &[RealAddress]) -> R<()> {
        let qa = self.named(q, self.cpu.q_va.get(&u64::from(q)).copied());
        if elems.is_empty() {
            self.w8(qa, (self.m8(q) & !list.flag()) as u64)?;
            if list == List::Tasks {
                // an emptied TDE list's first-TDE address is zeros: the licensed internal code
                // tests the address, not the descriptor bit, for "no TDE waits" (a lock's release
                // wakes the TDE a stale address names, one that may have ended long ago; V3R2's
                // #HMDESMI resumes such a TDE with a SENDC).  The manual leaves the address open:
                // SC21-9037-03 p.5-9 and p.5-13 define an empty list by the descriptor bit alone
                self.w48(qa + list.head(), 0)?;
            }
            return Ok(());
        }
        self.w8(qa, (self.m8(q) | list.flag()) as u64)?;
        // an element's address as named, while it still names that frame: a frame that held
        // a message sent by a virtual address can come back as a CRE (an ACQ chain
        // linked through the stale address faults the next SVL)
        let va = |s: &mut Self, x: RealAddress| -> VirtualAddress {
            let given = if list == List::Messages { s.cpu.msg_va.get(&u64::from(x)) } else { s.cpu.tde_va.get(&u64::from(x)) }.copied();
            s.named(x, given)
        };
        let fifo = list == List::Messages && fifo_srq(self.m8(q));
        let v0 = va(self, if fifo { elems[elems.len() - 1] } else { elems[0] });
        if self.observer.watches_queues() {
            // a link about to be stored V=R to an element whose frame holds a virtual page
            for (i, &x) in elems.iter().enumerate() {
                let named = va(self, x);
                if self.is_vr(named) && self.page_of_frame(x).is_some() {
                    let given = if list == List::Messages { self.cpu.msg_va.get(&u64::from(x)).copied() } else { self.cpu.tde_va.get(&u64::from(x)).copied() };
                    self.observer.queue(&view!(self), &observe::QueueEvent::LinkStoredVr { queue: q, list, index: i, element: x, remembered: given.map(VirtualAddress::new) });
                }
            }
        }
        self.w48(qa + list.head(), v0.into())?;
        for i in 0..elems.len() {
            let x = elems[i];
            let given = va(self, x);
            let xa = self.named(x, Some(u64::from(given)));
            if i + 1 < elems.len() {
                let vn = va(self, elems[i + 1]);
                self.w48(xa + 2, vn.into())?;
                self.w8(xa, (self.m8(x) | 0x08) as u64)?;
            } else {
                self.w8(xa, (self.m8(x) & !0x08) as u64)?;
                if fifo {
                    let vn = va(self, elems[0]);
                    self.w48(xa + 2, vn.into())?;
                } else if list == List::Messages {
                    self.last_message(xa, x)?;
                }
            }
        }
        Ok(())
    }

    /// The last SRM of a message list has a zero next address.  SC21-9037-03 p.5-12 only says
    /// descriptor bit 4 is then 0, but the licensed internal code walks a list to its end by the
    /// address: the System/38's timeout queue walk stops at a next address equal to zeros, and
    /// OS/400's station I/O managers walk a session's request queue so (V1's T2SYRI, V3R2's
    /// T2CMDS).  A stale address left in the last SRM (one it carried on an earlier queue) sends
    /// such a walk on into an SRM no longer on the list.
    fn last_message(&mut self, named: VirtualAddress, m: RealAddress) -> R<()> {
        if self.ra6(m + 2) != 0 {
            self.w48(named + 2, 0)?;
        }
        Ok(())
    }

    /// An SRQ whose last SRM is dequeued has a zero First Message Address, as its last SRM has
    /// a zero next address (`last_message`).  SC21-9037-03 p.5-11 only says descriptor bit 4 is
    /// then 0, but the licensed internal code walks a queue from that address to a zero next
    /// address without testing the bit.  The System/38's lock-conflict search (RMMTOLK) walks
    /// each lock's queue of lock requests so: the address left naming the dequeued SRM made that
    /// walk follow the request, after it was returned to its pool, along the pool's free list.
    /// OS/400 V1's T2SYRI and V3R2's T2CMDS walk a session's request queue the same way: left
    /// stale, the address leads into storage since freed and the station's activation ends in a
    /// program exception.
    fn queue_emptied(&mut self, named: VirtualAddress, q: RealAddress) -> R<()> {
        if self.ra6(q + 0xA) != 0 {
            self.w48(named + 0xA, 0)?;
        }
        Ok(())
    }

    /// The address a message list names element `r` by (as `setlst` links it).
    pub(crate) fn named_message(&self, r: RealAddress) -> VirtualAddress {
        let given = self.cpu.msg_va.get(&u64::from(r)).copied();
        self.named(r, given)
    }

    /// The address to store into object `r` (real) by: the one VLIC named it by, while that
    /// still translates to `r`, else V=R.  A store through a virtual address sets the frame's
    /// change bit, one through the V=R alias does not (`mark_changed`); the processor's own
    /// queue stores follow the same rule (a dequeue stored through V=R leaves the
    /// queue's pageable page unmarked, the pager drops it and the reload brings back a stale
    /// wait list; marking every such store instead disagrees with a frame that is addressed
    /// V=R only).
    pub(crate) fn named(&self, r: RealAddress, given: Option<u64>) -> VirtualAddress {
        match given.map(VirtualAddress::new) {
            Some(v) if !self.is_vr(v) && self.cpu.translate(v) == Some(r) => v,
            _ => self.vr(r),
        }
    }

    pub(crate) fn tde_list(&mut self, q: RealAddress) -> R<Vec<RealAddress>> {
        self.lst(q, List::Tasks)
    }

    #[inline]
    fn pri(&self, t: RealAddress) -> u32 {
        self.cpu.mem.u32(t + 8)
    }

    /// Enqueue TDE `t` in priority sequence, last within its priority (SC21 p.5-6).
    pub(crate) fn enq_tde(&mut self, q: RealAddress, t: RealAddress) -> R<usize> {
        let mut l = self.tde_list(q)?;
        if let Some(i) = l.iter().position(|&x| x == t) {
            if self.cpu.arch == Arch::S38 {
                // S/38 only, a deliberate deviation (a stand-in): SC21 does not say what an
                // enqueue onto a list the TDE is already on does; SM1's second ASI session
                // re-creates one of its tasks at a TDE the first session's copy still waits with
                // on the interval-timer SRC.  The single entry stays.
                if self.tracing() {
                    let named = self.ra6(t + 0x16);
                    self.emit(&format!(
                        "S38 ENQ: TDE {t:06X} already on queue {q:06X} (TDE+16 names {named}) at step {}: left as one entry (a stand-in)",
                        self.cpu.steps
                    ));
                }
                return Ok(i);
            }
            return check(format!("TDE {t:06X} already on queue {q:06X}"));
        }
        let p = self.pri(t);
        let mut i = 0;
        while i < l.len() && self.pri(l[i]) <= p {
            i += 1;
        }
        l.insert(i, t);
        self.setlst(q, List::Tasks, &l)?;
        self.t_note(t, || format!("enqueued on {q:06X} at position {i} of {}", l.len()));
        let ta = self.named(t, self.cpu.tde_va.get(&u64::from(t)).copied());
        self.w8(ta, (self.m8(t) | 0x04) as u64)?;
        let qv = self.named(q, self.cpu.q_va.get(&u64::from(q)).copied());
        self.w48(ta + 0x16, qv.into())?;
        Ok(i)
    }

    pub(crate) fn deq_tde(&mut self, q: RealAddress, t: RealAddress) -> R<bool> {
        let mut l = self.tde_list(q)?;
        let Some(k) = l.iter().position(|&x| x == t) else {
            return Ok(false);
        };
        // a task waiting in a synchronous bus operation that the licensed internal code takes
        // off a queue: its operation's end leaves it where the code puts it (`complete_sync`)
        if let Some(w) = self.cpu.bus_waits.iter_mut().find(|(w, _, _)| w.address() == t) {
            w.2 = true;
        }
        l.remove(k);
        self.setlst(q, List::Tasks, &l)?;
        self.t_note(t, || format!("dequeued from {q:06X}"));
        let ta = self.named(t, self.cpu.tde_va.get(&u64::from(t)).copied());
        self.w8(ta, (self.m8(t) & !0x04) as u64)?;
        self.observer.dequeued(&view!(self), Tde(t), q);
        Ok(true)
    }

    /// The address the current send/receive instruction named its queue by, if one did.
    fn named_queue(&self) -> Option<VirtualAddress> {
        (self.traffic_va != 0).then(|| VirtualAddress::new(self.traffic_va & M48))
    }

    /// For an observer's TDE watch: note an event of a watched TDE (named by its real address or, above 16 MB,
    /// by the 6 bytes at TDE+0xF2, its process's segment address: stable across runs).
    #[inline]
    pub(crate) fn t_note(&mut self, t: RealAddress, what: impl Fn() -> String) {
        self.observer.task(&view!(self), Tde(t), &what);
    }

    pub(crate) fn prime(&mut self) -> R<RealAddress> {
        self.obj(self.va6(real(0x52)))
    }

    /// A send moves TDE `t` from a wait list to its TDQ: the prime TDQ when its descriptor bit
    /// 0x01 is set, else the TDQ at TDE+0x1E.
    pub(crate) fn wake(&mut self, t: RealAddress) -> R<()> {
        let q = if self.m8(t) & 0x01 != 0 {
            self.obj_q(self.va6(real(0x52)))?
        } else {
            self.obj_q(self.va6(t + 0x1E))?
        };
        self.enq_tde(q, t)?;
        let by = self.waker;
        self.observer.wake(&view!(self), Tde(t), by);
        Ok(())
    }

    /// Wake the waiters of queue/counter `q`: all, or only the first when its descriptor bit
    /// 0x01 is set.
    pub(crate) fn wake_waiters(&mut self, q: RealAddress) -> R<Vec<RealAddress>> {
        self.wake_waiters_all(q, false)
    }

    /// [`Self::wake_waiters`]; `all`: every waiter, whatever the descriptor says (SENDMW).
    fn wake_waiters_all(&mut self, q: RealAddress, all: bool) -> R<Vec<RealAddress>> {
        let mut moved = Vec::new();
        if self.m8(q) & 0x10 != 0 {
            for t in self.tde_list(q)? {
                self.deq_tde(q, t)?;
                self.wake(t)?;
                moved.push(t);
                if !all && self.m8(q) & 0x01 != 0 {
                    break;
                }
            }
        }
        Ok(moved)
    }

    /// SC21 p.5-10/5-13: switch if a TDE went to the TDQ above the current one.
    pub(crate) fn maybe_preempt(&mut self, moved: &[RealAddress], noswitch: bool) -> R<()> {
        let Some(c) = self.cpu.cur.map(Tde::address) else { return Ok(()) };
        if noswitch || !self.cpu.disp_enabled {
            return Ok(());
        }
        let cp = self.pri(c);
        if moved.iter().any(|&t| self.pri(t) < cp) {
            self.dispatch("preempt")?;
        }
        Ok(())
    }

    /// The current task's receive is not satisfied: move its TDE to the wait list of `q` and
    /// nullify the instruction.  `key`: a RECM's search (type bits, key), for the observers.
    pub(crate) fn wait_on<T>(&mut self, q: RealAddress, why: &str, key: Option<(u8, Vec<u8>)>) -> R<T> {
        let t = self.task();
        if !self.cpu.disp_enabled {
            return check(format!(
                "unsatisfied {why} while task dispatching is disabled = machine check (SC21 p.5-17)"
            ));
        }
        let p = self.prime()?;
        self.deq_tde(p, t)?;
        self.enq_tde(q, t)?;
        let named = VirtualAddress::new(self.cpu.q_va.get(&u64::from(q)).copied().unwrap_or(self.vr(q).into()));
        let waiting = observe::Waiting { tde: Tde(t), queue: q, named, instruction: why, key: key.as_ref().map(|(ib, k)| (*ib, k.as_slice())) };
        self.observer.wait(&view!(self), &waiting);
        if self.tracing() {
            let w = self.where_(self.vr(q).into());
            let k = key.as_ref().map_or(String::new(), |(ib, k)| format!(" key I={ib:X} {}", k.iter().map(|b| format!("{b:02X}")).collect::<String>()));
            self.emit(&format!("WAIT {why} on {q:06X} {w}{k}"));
        }
        Err(Fault::Nullify)
    }

    /// The dispatcher: run the first TDE of the prime TDQ (SC21 p.5-16), passing over a task
    /// that waits in a synchronous bus operation ([`Self::bus_wait`]): it stays on the TDQ, but
    /// runs only once the operation has ended.
    pub(crate) fn dispatch(&mut self, why: &str) -> R<()> {
        if !self.cpu.disp_enabled {
            return Ok(());
        }
        let p = self.prime()?;
        let l = self.tde_list(p)?;
        let top = l.iter().copied().find(|&t| !self.cpu.bus_waits.iter().any(|(w, _, _)| w.address() == t));
        if top == self.cpu.cur.map(Tde::address) {
            return Ok(());
        }
        let old_t = self.cpu.cur.map(Tde::address);
        if let Some(c) = old_t {
            self.save_state(c)?;
        }
        let old = if self.tracing() {
            self.tname()
        } else {
            String::new()
        };
        self.switch_task_timer(old_t, top)?;
        self.cpu.cur = top.map(Tde);
        self.observer.dispatch(&view!(self), old_t.map(Tde), top.map(Tde), why);
        let Some(top) = top else {
            if let Some(c) = old_t {
                self.t_note(c, || format!("dispatched away ({why}) -> wait state"));
            }
            if self.tracing() {
                self.emit(&format!(
                    "DISPATCH ({why}): {old} -> wait state (TDQ empty)"
                ));
            }
            return Ok(());
        };
        self.load_state(top);
        if let Some(c) = old_t {
            self.t_note(c, || format!("dispatched away ({why}) -> {top:06X}"));
        }
        let (ia, b0) = (self.cpu.iar, self.cpu.b[0]);
        self.t_note(top, || format!("dispatched ({why}) IAR {ia:04X} B0 {b0:012X}"));
        // CAT+48 "current TDE" (SC21 Fig. 2-2).  On the S/38 the address the TDE is chained by:
        // the VMC derives a process's structures from its segment (the TDE's segment + X'80'
        // is the process's lock queue), so a V=R form of a TDE that lives in a process control
        // space names another frame.  The AS/400 keeps
        // the V=R form.
        let cur = self.current_tde_name(top);
        self.rw6(real(0x4A), cur.into())?;
        self.switches += 1;
        if self.tracing() {
            let n = self.tname();
            let w = self.where_(self.pc());
            self.emit(&format!("DISPATCH ({why}): {old} -> {n} IAR {w}"));
        }
        Ok(())
    }

    // ------------------------------------------------------------------ messages
    /// SRM `m`'s key (+8, the length SRQ `q` gives), in hex: for the trace.
    pub(crate) fn msg_key_hex(&self, q: RealAddress, m: RealAddress) -> String {
        let klen = self.m8(q + 9) as usize + 1;
        self.cpu.mem.bytes[(m + 8).index()..(m + 8).index() + klen].iter().map(|b| format!("{b:02X}")).collect()
    }

    pub(crate) fn keycmp(mk: &[u8], sk: &[u8], ibits: u8) -> bool {
        (ibits & 8 != 0 && mk == sk) || (ibits & 4 != 0 && mk < sk) || (ibits & 2 != 0 && mk > sk)
    }

    /// Enqueue SRM `m` on SRQ `q` by the I-field key search (8 '=', 4 '<', 2 '>'; 000x = last,
    /// 111x = first); key length = SRQ+9 + 1 (SC21 p.10-164/337).
    pub(crate) fn enq_msg(&mut self, q: RealAddress, m: RealAddress, ibits: u8) -> R<usize> {
        let klen = self.m8(q + 9) as usize + 1;
        let mut l = self.lst(q, List::Messages)?;
        if l.contains(&m) {
            let pg = |r: RealAddress| self.page_of_frame(r).map_or("V=R".to_string(), |v| format!("{v:012X}"));
            return prog(0x18, format!("SRM {m:06X} already enqueued (SRM page {}, SRQ {q:06X} page {})", pg(m), pg(q)));
        }
        let nk = self.cpu.mem.bytes[(m + 8).index()..(m + 8).index() + klen].to_vec();
        let mut pos = l.len();
        for (k, &y) in l.iter().enumerate() {
            let yk = &self.cpu.mem.bytes[(y + 8).index()..(y + 8).index() + klen];
            if Self::keycmp(yk, &nk, ibits & 0xE) {
                pos = k;
                break;
            }
        }
        l.insert(pos, m);
        self.setlst(q, List::Messages, &l)?;
        self.observer.queue(&view!(self), &observe::QueueEvent::Enqueued { queue: q, element: m, named: self.named_queue() });
        self.w8(self.vr(m), (self.m8(m) | 0x04) as u64)?;
        self.note_traffic(q, true);
        Ok(pos)
    }

    /// Dequeue the first SRM whose key satisfies the search (111x = the first message).  A
    /// dequeued SRM leaves with its chain bits 0x04/0x08 off (a receiver may compare byte 0
    /// exactly).  `(SRM, messages left)`.
    pub(crate) fn deq_msg(&mut self, q: RealAddress, ibits: u8, keyva: VirtualAddress) -> R<(Option<RealAddress>, usize)> {
        self.deq_msg_walk(q, ibits, keyva)
    }

    /// `deq_msg` as the queue is walked: element by element up to the first SRM the search
    /// takes, unlinked from its neighbour alone; no element past it is touched (on a
    /// long SRQ whose SRMs live in pages out of storage, touching the whole chain page-faults on
    /// every one of them, perhaps while a storage-management lock is held).  `(SRM, 1 if
    /// messages are left else 0)` when one is taken.
    fn deq_msg_walk(&mut self, q: RealAddress, ibits: u8, keyva: VirtualAddress) -> R<(Option<RealAddress>, usize)> {
        let klen = self.m8(q + 9) as usize + 1;
        if self.m8(q) & 0x08 == 0 {
            return Ok((None, 0));
        }
        let sk = if ibits & 0xE != 0xE { Some(self.rd(keyva, klen)?) } else { None };
        self.deq_msg_matching(q, klen, |key, _| {
            Ok(match &sk {
                None => true,
                Some(sk) => Self::keycmp(key, sk, ibits & 0xE),
            })
        })
    }

    /// Take from SRQ `q` the first SRM `hit` accepts, given the SRM's key (`klen` bytes at +8)
    /// and its descriptor byte 1; `hit` may refuse the SRM it is shown, the queue untouched.
    fn deq_msg_matching(
        &mut self,
        q: RealAddress,
        klen: usize,
        hit: impl Fn(&[u8], u8) -> Result<bool, String>,
    ) -> R<(Option<RealAddress>, usize)> {
        if self.m8(q) & 0x08 == 0 {
            return Ok((None, 0));
        }
        let mut prev: Option<RealAddress> = None;
        let mut a = self.va6(q + 0xA);
        // a FIFO SRQ's address names its last SRM, whose next address names the first
        let ring = match self.obj(a)? {
            z if self.ring(q, z) => {
                a = self.va6(z + 2);
                Some(z)
            }
            _ => None,
        };
        let mut n = 0usize;
        loop {
            let y = self.obj(a)?;
            // the chain's address is the SRM's current name: a stale entry from an earlier
            // occupant of the frame would make msg_va_of hand back a V=R address where a
            // virtual one is needed
            self.cpu.msg_va.insert(y.into(), a.into());
            n += 1;
            if n > 1 << 20 {
                return check(format!("queue {q:06X}: loop at {y:06X}"));
            }
            let last = self.m8(y) & 0x08 == 0;
            let hit = hit(&self.cpu.mem.bytes[(y + 8).index()..(y + 8).index() + klen], self.m8(y + 1)).map_err(Fault::NotImpl)?;
            if !hit {
                if last {
                    return Ok((None, n));
                }
                prev = Some(y);
                a = self.va6(y + 2);
                continue;
            }
            let qa = self.named(q, self.cpu.q_va.get(&u64::from(q)).copied());
            match (prev, last) {
                (None, true) => {
                    self.w8(qa, (self.m8(q) & !0x08) as u64)?;
                    self.queue_emptied(qa, q)?;
                }
                (None, false) => {
                    let nxt = self.ra6(y + 2);
                    match ring {
                        Some(z) => {
                            let za = self.named(z, self.cpu.msg_va.get(&u64::from(z)).copied());
                            self.w48(za + 2, nxt)?;
                        }
                        None => self.w48(qa + 0xA, nxt)?,
                    }
                }
                (Some(p), true) => {
                    let pa = self.named(p, self.cpu.msg_va.get(&u64::from(p)).copied());
                    self.w8(pa, (self.m8(p) & !0x08) as u64)?;
                    if ring.is_some() {
                        // the one before the last is the last now: it names the first, and the
                        // queue names it
                        let first = self.ra6(y + 2);
                        self.w48(pa + 2, first)?;
                        self.w48(qa + 0xA, pa.into())?;
                    } else {
                        self.last_message(pa, p)?;
                    }
                }
                (Some(p), false) => {
                    let pa = self.named(p, self.cpu.msg_va.get(&u64::from(p)).copied());
                    let nxt = self.ra6(y + 2);
                    self.w48(pa + 2, nxt)?;
                }
            }
            let ya = self.named(y, self.cpu.msg_va.get(&u64::from(y)).copied());
            self.w8(ya, (self.m8(y) & !0x0C) as u64)?;
            self.note_traffic(q, false);
            let left = if prev.is_none() && last { 0 } else { 1 };
            self.observer.queue(&view!(self), &observe::QueueEvent::Taken { queue: q, element: y, named: self.named_queue() });
            return Ok((Some(y), left));
        }
    }

    /// `6D eF` TRYLK (an unnamed AS/400 extender; its semantics from the licensed internal
    /// code's use): receive the counter at `lock` without waiting.
    ///
    /// * The counter available (count >= limit): RECC's receive, CC 0.  With function 2 the
    ///   counter is a lock, as `67` RECC with immediate 0x20 takes it: the current TDE is
    ///   recorded as its holder at +0x12 whatever the descriptor (its bit 7, 0x01, only chooses
    ///   whether a send wakes the first waiter or all of them, SC21 p.5-13); the recursion count
    ///   at +0x20 is the licensed internal code's own.
    /// * Not available: nothing changes, CC 1, and the task does not wait.  Each caller then
    ///   decides: it compares +0x12 with its own TDE and counts a recursive hold at +0x20, takes
    ///   the lock with RECC 0x20 (and waits), or gives up with a "busy" result.
    ///
    /// The licensed internal code uses functions 0 and 2; any other stops the run.
    pub(crate) fn try_lock(&mut self, function: u8, lock: Storage) -> R<()> {
        if function & !2 != 0 {
            return Err(Fault::NotImpl(format!("6D eF (TRYLK) with function {function:X}: only 0 and 2 are known")));
        }
        if self.cpu.arch == Arch::S38 {
            return self.stop_not_in_arch("6D eF (TRYLK): an AS/400 addition".into());
        }
        let ad = self.ea_of(lock);
        let src = self.obj_q(ad)?;
        let cnt = self.cpu.mem.u16(src + 8) as u64;
        let lim = self.cpu.mem.u16(src + 10) as u64;
        if cnt < lim {
            self.cpu.cc = Cc::new(1);
            return Ok(());
        }
        let sa = self.counter_addr(src);
        self.w16(sa + 8, cnt - lim)?;
        self.traffic_va = ad.into();
        self.note_traffic(src, false);
        if function & 2 != 0 {
            if let Some(t) = self.cpu.cur.map(Tde::address) {
                let tv = self.tde_va_of(t);
                self.wr(sa + 0x12, &tv.bits().to_be_bytes()[2..])?;
            }
        }
        self.cpu.cc = Cc::new(0);
        Ok(())
    }

    /// The address the processor stores counter `src` (real) through: as VLIC named it (`named`,
    /// so a store into a pageable frame marks it changed).
    pub(crate) fn counter_addr(&mut self, src: RealAddress) -> VirtualAddress {
        self.named(src, self.cpu.q_va.get(&u64::from(src)).copied())
    }

    /// A send (`true`) or a receive on queue/counter `q` completed: the observers are told,
    /// with the address the instruction named the object by (taken: it names this one only).
    pub(crate) fn note_traffic(&mut self, q: RealAddress, send: bool) {
        let named = if self.traffic_va != 0 { std::mem::take(&mut self.traffic_va) & M48 } else { self.vr(q).into() };
        let traffic = observe::Traffic { object: q, named: VirtualAddress::new(named), send };
        self.observer.traffic(&view!(self), &traffic);
    }

    /// The address VLIC knows TDE `t` (real) by: the one it gave EQTDE while that address still
    /// names this frame, else V=R -- as msg_va_of (a reused frame keeps no stale VA).  Needed:
    /// a frame that held a TDE of a destroyed segment, reused for a TDE enqueued V=R, would
    /// hand `0D r,9` the dead VA and every use of it would fault.  A question, not an access:
    /// it sets no reference bit and disturbs no exception's span.
    pub(crate) fn tde_va_of(&self, t: RealAddress) -> VirtualAddress {
        match self.cpu.tde_va.get(&u64::from(t)).copied().map(VirtualAddress::new) {
            Some(v) if self.cpu.translate(v) == Some(t) => v,
            _ => self.vr(t),
        }
    }

    /// What CAT+0x4A ("current TDE") holds for the dispatched TDE `t`.  The S/38 and OS/400 V1
    /// keep the address the TDE was enqueued by: V1R1 derives a process's structures from it
    /// (#RMINEWT takes the TDE's segment with offset 0x100 as the process block and 0x200 as the
    /// TDE), so a V=R form names another frame.  V2 and V3 keep the V=R form.
    pub(crate) fn current_tde_name(&self, t: RealAddress) -> VirtualAddress {
        match self.cpu.arch {
            Arch::S38 => self.tde_va_of(t),
            Arch::As400 if self.cpu.current_tde_virtual => self.tde_va_of(t),
            Arch::As400 => self.vr(t),
        }
    }

    pub(crate) fn set_tde_va(&mut self, t: RealAddress, va: VirtualAddress) {
        if !self.is_vr(va) {
            self.cpu.tde_va.insert(t.into(), va.into());
        }
    }

    pub(crate) fn msg_va_of(&self, m: RealAddress) -> VirtualAddress {
        // only while the address still names this frame (a reused frame keeps no stale VA)
        match self.cpu.msg_va.get(&u64::from(m)).copied().map(VirtualAddress::new) {
            Some(v) if self.cpu.translate(v) == Some(m) => v,
            _ => self.vr(m),
        }
    }

    pub(crate) fn set_msg_va(&mut self, m: RealAddress, va: VirtualAddress) {
        self.cpu.msg_va.insert(m.into(), va.into());
    }

    // ------------------------------------------------------------------ counters, timers
    /// Add one to the counter `src`; wake its waiters when count >= limit.  For [`Sender::Hlic`]
    /// the processor dispatches here; for the SENDC instruction the caller decides preemption.
    pub(crate) fn send_count(&mut self, src: RealAddress, by: Sender<'_>) -> R<Vec<RealAddress>> {
        let cnt = self.cpu.mem.u16(src + 8) as u32 + 1;
        let lim = self.cpu.mem.u16(src + 10) as u32;
        if cnt > 0xFFFF {
            return prog(0x10, "SRC overflow".into());
        }
        let sa = self.counter_addr(src);
        self.w16(sa + 8, cnt as u64)?;
        self.note_traffic(src, true);
        let mut moved = Vec::new();
        if cnt >= lim && self.m8(src) & 0x10 != 0 {
            for t in self.tde_list(src)? {
                self.deq_tde(src, t)?;
                self.wake(t)?;
                moved.push(t);
                if self.m8(src) & 0x01 != 0 {
                    break;
                }
            }
        }
        if let Sender::Hlic { why, noswitch } = by {
            if !moved.is_empty() && self.tracing() {
                let names: Vec<String> = moved.iter().map(|&t| self.tname_of(Some(t.into()))).collect();
                self.emit(&format!(
                    "{why} -> SENDC {src:06X} wakes {}",
                    names.join(" ")
                ));
            }
            if self.cpu.cur.is_none() {
                self.dispatch(why)?;
            } else {
                self.maybe_preempt(&moved, noswitch)?;
            }
        }
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NoBus, VR};
    use super::*;

    const LOCK: usize = 0x60000;
    const TDE: u64 = 0x40000;

    /// A 1 MB store, B0 = V=R 0, the current task at real 0x40000 and B1 at an SRC at 0x60000
    /// with `descriptor`, `count` and `limit`.
    fn sys(descriptor: u8, count: u16, limit: u16) -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0u8; 1 << 20], crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR;
        c.cpu.b[1] = VR | LOCK as u64;
        c.cpu.cur = crate::system::test_tde(TDE);
        c.cpu.mem.bytes[LOCK] = descriptor;
        c.cpu.mem.bytes[LOCK + 8..LOCK + 10].copy_from_slice(&count.to_be_bytes());
        c.cpu.mem.bytes[LOCK + 10..LOCK + 12].copy_from_slice(&limit.to_be_bytes());
        c
    }

    fn holder(c: &SysImpi<NoBus>) -> [u8; 6] {
        c.cpu.mem.bytes[LOCK + 0x12..LOCK + 0x18].try_into().unwrap()
    }

    /// STTDH (`79 eE`) with operand `v` in R1 in the current task, whose state is `state`;
    /// the CC before it is 3.  The CC after and the state.
    fn sttdh(state: u16, v: u16) -> (Cc, u16) {
        let mut c = sys(0, 0, 0);
        c.cpu.mem.bytes[TDE as usize + 0x92..TDE as usize + 0x94].copy_from_slice(&state.to_be_bytes());
        c.cpu.b[1] = (c.cpu.b[1] & !0xFFFF) | u64::from(v);
        c.cpu.cc = Cc::new(3);
        c.execute(0x79, &[0x79, 0x1E, 0x00, 0x00]).unwrap();
        (c.cpu.cc, c.cpu.mem.u16(real(TDE + 0x92)))
    }

    /// An operand with a nonzero low byte becomes the task's state, the CC left: `0080` system
    /// state, `0001` user state, the two the licensed internal code stores.
    #[test]
    fn sttdh_stores_a_state() {
        assert_eq!(sttdh(0x0001, 0x0080), (Cc::new(3), 0x0080), "into system state");
        assert_eq!(sttdh(0x0080, 0x0001), (Cc::new(3), 0x0001), "into user state");
        assert_eq!(sttdh(0x0080, 0x0080), (Cc::new(3), 0x0080));
    }

    /// An operand whose low byte is zero stores nothing and tests the state: CC 1 in system
    /// state, CC 0 in user state.  The licensed internal code's domain check `SLHR 1,1; STTDH
    /// 1; BC m7` skips the check in system state; as a store of 0 it demoted a system-state
    /// program, whose next domain check then signalled MI exception 4401 and the IPL ended in
    /// B9003E30.
    #[test]
    fn sttdh_of_zero_tests_the_state() {
        assert_eq!(sttdh(0x0080, 0x0000), (Cc::new(1), 0x0080), "system state: CC 1, the state kept");
        assert_eq!(sttdh(0x0001, 0x0000), (Cc::new(0), 0x0001), "user state: CC 0");
        assert_eq!(sttdh(0x0080, 0x0100), (Cc::new(1), 0x0080), "the low byte decides");
    }

    /// The state is the task's: after a task switch STTDH tests the task now current, not the
    /// state the one before it stored.
    #[test]
    fn sttdh_tests_the_current_task() {
        let other = TDE + 0x1000;
        let mut c = sys(0, 0, 0);
        c.cpu.mem.bytes[other as usize + 0x92..other as usize + 0x94].copy_from_slice(&[0x00, 0x01]);
        c.cpu.b[1] = (c.cpu.b[1] & !0xFFFF) | 0x0080;
        c.execute(0x79, &[0x79, 0x1E, 0x00, 0x00]).unwrap(); // this task into system state
        c.cpu.cur = crate::system::test_tde(other); // a switch to a user-state task
        c.cpu.b[1] &= !0xFFFF;
        c.execute(0x79, &[0x79, 0x1E, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.cc, Cc::new(0), "the user-state task tests user state");
        c.cpu.cur = crate::system::test_tde(TDE);
        c.execute(0x79, &[0x79, 0x1E, 0x00, 0x00]).unwrap();
        assert_eq!(c.cpu.cc, Cc::new(1), "and the first task its own system state");
    }

    /// An SRQ emptied by a dequeue of its only SRM: descriptor bit 4 off and a zero First
    /// Message Address, which the licensed internal code's walks end at, on either machine.
    #[test]
    fn a_queue_emptied_by_a_dequeue_names_no_first_message() {
        for arch in [Arch::S38, Arch::As400] {
            let mut c = sys(0, 0, 0);
            c.set_arch(arch);
            let (q, m) = (real(0x50000), real(0x52000));
            c.enq_msg(q, m, 0).unwrap();
            assert_ne!(c.ra6(q + 0xA), 0, "{arch:?}: the SRM is the first message");
            let (got, left) = c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap();
            assert_eq!((got, left), (Some(m), 0), "{arch:?}: the SRM taken, none left");
            assert_eq!(c.m8(q) & 0x08, 0, "{arch:?}: descriptor bit 4 off");
            assert_eq!(c.ra6(q + 0xA), 0, "{arch:?}: no First Message Address");
            assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap(), (None, 0), "{arch:?}: empty");
        }
    }

    /// A dequeue of the last of two SRMs leaves the first with a zero next address on the
    /// AS/400 as on the System/38: a walk by the addresses ends there, not at the SRM taken.
    #[test]
    fn a_dequeue_of_the_last_srm_zeros_the_new_lasts_next_address() {
        let arch = Arch::As400;
        let mut c = sys(0, 0, 0);
        c.set_arch(arch);
        c.cpu.mem.bytes[0x50009] = 0; // one-byte keys
        let (q, m1, m2) = (real(0x50000), real(0x52000), real(0x54000));
        c.cpu.mem.bytes[0x52008] = 1;
        c.cpu.mem.bytes[0x54008] = 2;
        c.enq_msg(q, m1, 0).unwrap();
        c.enq_msg(q, m2, 0).unwrap();
        assert_ne!(c.ra6(m1 + 2), 0, "{arch:?}: the first SRM names the second");
        let key = VirtualAddress::new(VR | 0x54008);
        assert_eq!(c.deq_msg(q, 0x8, key).unwrap().0, Some(m2), "{arch:?}: the second taken by its key");
        assert_eq!(c.m8(m1) & 0x08, 0, "{arch:?}: the first is the last");
        assert_eq!(c.ra6(m1 + 2), 0, "{arch:?}: and names no next SRM");
        assert_ne!(c.ra6(q + 0xA), 0, "{arch:?}: the queue still names the first");
    }

    /// With SRMs left the First Message Address names the next one, on either machine.
    #[test]
    fn a_dequeue_with_srms_left_names_the_next_first() {
        for arch in [Arch::S38, Arch::As400] {
            let mut c = sys(0, 0, 0);
            c.set_arch(arch);
            let (q, m1, m2) = (real(0x50000), real(0x52000), real(0x54000));
            c.enq_msg(q, m1, 0).unwrap();
            c.enq_msg(q, m2, 0).unwrap();
            let named_m2 = c.ra6(m1 + 2);
            assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap(), (Some(m1), 1), "{arch:?}");
            assert_eq!(c.ra6(q + 0xA), named_m2, "{arch:?}: the second SRM is first");
            assert_ne!(c.m8(q) & 0x08, 0, "{arch:?}: descriptor bit 4 on");
        }
    }

    /// The real address in a stored 6-byte address (a V=R name in these tests).
    fn ra(c: &SysImpi<NoBus>, at: RealAddress) -> u32 {
        (c.ra6(at) & 0xFF_FFFF) as u32
    }

    /// A FIFO SRQ (type 110, X'C0') keeps its SRMs in a ring: the First Message Address names
    /// the last, the last's next address names the first, and only the last has X'08' off.
    /// #PMMATQM's walk (one link past the address, on to X'08' off) sees every message once.
    #[test]
    fn a_fifo_srq_keeps_its_messages_in_a_ring() {
        let mut c = sys(0, 0, 0);
        c.set_arch(Arch::As400);
        let (q, m1, m2, m3) = (real(0x50000), real(0x52000), real(0x54000), real(0x56000));
        c.cpu.mem.bytes[0x50000] = 0xC0;
        let ring = |c: &mut SysImpi<NoBus>| -> Vec<RealAddress> {
            let mut out = Vec::new();
            let mut x = real(ra(c, real(ra(c, q + 0xA).into()) + 2).into());
            loop {
                out.push(x);
                if c.m8(x) & 0x08 == 0 || out.len() > 4 {
                    return out;
                }
                x = real(ra(c, x + 2).into());
            }
        };
        c.enq_msg(q, m2, 0).unwrap();
        assert_eq!(ra(&c, q + 0xA), m2.bits(), "one SRM: the address names it");
        assert_eq!(ra(&c, m2 + 2), m2.bits(), "and it names itself");
        c.enq_msg(q, m3, 0).unwrap();
        c.enq_msg(q, m1, 0xE).unwrap();
        assert_eq!(c.m8(q), 0xC8, "still type 110, now with SRMs");
        assert_eq!(ra(&c, q + 0xA), m3.bits(), "the address names the last");
        assert_eq!(ra(&c, m3 + 2), m1.bits(), "the last names the first");
        assert_eq!([c.m8(m1) & 0x08, c.m8(m2) & 0x08, c.m8(m3) & 0x08], [0x08, 0x08, 0], "X'08' off in the last alone");
        assert_eq!(ring(&mut c), [m1, m2, m3], "#PMMATQM's walk");
        assert_eq!(c.lst(q, List::Messages).unwrap(), [m1, m2, m3]);
        assert_eq!(c.cpu.queue_elements(q, List::Messages).unwrap(), [m1, m2, m3], "the host's view");
        assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap(), (Some(m1), 1), "first in, first out");
        assert_eq!((ra(&c, q + 0xA), ra(&c, m3 + 2)), (m3.bits(), m2.bits()));
        assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap(), (Some(m2), 1));
        assert_eq!(ra(&c, m3 + 2), m3.bits(), "the one left names itself");
        assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap(), (Some(m3), 0));
        assert_eq!((c.m8(q), ra(&c, q + 0xA)), (0xC0, 0), "empty: X'08' off, no address");
    }

    /// A FIFO SRQ that still holds the chain Solstice built before it kept the ring (a disk
    /// installed earlier) is read as that chain, and is a ring after its next change.
    #[test]
    fn a_fifo_srqs_old_chain_is_read_as_a_chain_until_it_changes() {
        for n in [1usize, 2] {
            let mut c = sys(0, 0, 0);
            c.set_arch(Arch::As400);
            let (q, m) = (real(0x50000), [real(0x52000), real(0x54000), real(0x56000)]);
            for &x in &m[..n] {
                c.enq_msg(q, x, 0).unwrap();
            }
            c.cpu.mem.bytes[0x50000] |= 0xC0; // the chain, as it was kept on a type-110 SRQ
            assert_eq!(c.lst(q, List::Messages).unwrap(), m[..n], "{n}: read as the chain");
            assert_eq!(c.cpu.queue_elements(q, List::Messages).unwrap(), m[..n], "{n}: the host's view");
            c.enq_msg(q, m[2], 0).unwrap();
            assert_eq!(ra(&c, q + 0xA), m[2].bits(), "{n}: a ring now: the address names the last");
            assert_eq!(ra(&c, m[2] + 2), m[0].bits(), "{n}: which names the first");
            let mut want = m[..n].to_vec();
            want.push(m[2]);
            assert_eq!(c.lst(q, List::Messages).unwrap(), want, "{n}: nothing lost");
            assert_eq!(c.deq_msg(q, 0xE, VirtualAddress::new(0)).unwrap().0, Some(m[0]), "{n}: first out");
        }
    }

    /// An SRQ of type 010 keeps the linear chain: the address names the first SRM.
    #[test]
    fn an_srq_of_type_010_keeps_its_chain() {
        let mut c = sys(0, 0, 0);
        c.set_arch(Arch::As400);
        let (q, m1, m2) = (real(0x50000), real(0x52000), real(0x54000));
        c.cpu.mem.bytes[0x50000] = 0x40;
        c.enq_msg(q, m1, 0).unwrap();
        c.enq_msg(q, m2, 0).unwrap();
        assert_eq!(ra(&c, q + 0xA), m1.bits());
        assert_eq!((ra(&c, m1 + 2), ra(&c, m2 + 2)), (m2.bits(), 0));
    }

    /// RECC with immediate 0x20 takes the counter as a lock and records the current TDE at
    /// +0x12 whatever descriptor bit 7 says: 0x80 wakes every waiter on a send, 0x81 only the
    /// first, and the licensed internal code takes and releases locks of both kinds.
    #[test]
    fn recc_20_records_the_holder_whatever_the_descriptor() {
        for descriptor in [0x80, 0x81, 0x90, 0x91] {
            let mut c = sys(descriptor, 1, 1);
            c.execute(0x67, &[0x67, 0x20, 0x10, 0x00]).unwrap();
            assert_eq!(c.cpu.mem.u16(real(LOCK as u64 + 8)), 0, "descriptor {descriptor:02X}: the count received");
            let me = c.tde_va_of(real(TDE)).bits().to_be_bytes();
            assert_eq!(holder(&c), me[2..], "descriptor {descriptor:02X}: the holder is the current task");
            assert_eq!(c.cpu.cur, crate::system::test_tde(TDE), "the task runs on");
        }
    }

    /// The architected RECC (I = 0) only receives: +0x12 is not part of an SRC and stays.
    #[test]
    fn recc_0_writes_no_holder() {
        for descriptor in [0x80, 0x81] {
            let mut c = sys(descriptor, 3, 1);
            c.execute(0x67, &[0x67, 0x00, 0x10, 0x00]).unwrap();
            assert_eq!(c.cpu.mem.u16(real(LOCK as u64 + 8)), 2);
            assert_eq!(holder(&c), [0; 6], "descriptor {descriptor:02X}");
        }
    }

    const SRQ: u64 = 0x50000;
    const SRM: u64 = 0x52000;

    /// An AS/400 processor (the 0C before the enqueue, every release), the current
    /// task allowing exceptions 0A and 0C (TDE+14), an SRQ at real `SRQ` with descriptor byte 1
    /// `srq1` and an SRM at `SRM` with byte 1 `srm1`.
    fn as400_send(srq1: u8, srm1: u8) -> SysImpi<NoBus> {
        let mut c = sys(0, 0, 0);
        c.cpu.mem.bytes[TDE as usize + 0x14] = 0x06;
        c.cpu.mem.bytes[SRQ as usize + 1] = srq1;
        c.cpu.mem.bytes[SRM as usize + 1] = srm1;
        c
    }

    /// A SENDM's SRQ access: the exception code it is suspended with, or `None` to go on.
    fn send(c: &mut SysImpi<NoBus>) -> Option<u8> {
        match c.srq_access(real(SRQ), VirtualAddress::new(VR | SRQ), Some(real(SRM)), "SENDM") {
            Ok(()) => None,
            Err(Fault::Prog(a)) => Some(a.code),
            Err(e) => panic!("{e:?}"),
        }
    }

    fn busy(c: &SysImpi<NoBus>) -> bool {
        c.cpu.mem.bytes[SRQ as usize] & 0x04 != 0
    }

    /// Resumed after the SRQ's 0A, the send still checks its SRM (a monitored dummy, 60 08, sent
    /// to a monitored SRQ): 0C follows once the handler has dealt with the queue, and the send
    /// completes after it.
    #[test]
    fn a_send_resumed_after_the_srqs_0a_checks_its_srm() {
        let mut c = as400_send(0x80, 0x08);
        assert_eq!((send(&mut c), busy(&c)), (Some(0x0A), true));
        c.cpu.mem.bytes[SRQ as usize + 1] = 0; // the 0A handler extends and unmarks the queue
        assert_eq!((send(&mut c), busy(&c)), (Some(0x0C), true), "the SRM is checked on resuming");
        assert_eq!((send(&mut c), busy(&c)), (None, false));
    }

    /// Resumed after the SRM's 0C, the send completes without checking the SRQ again: the 0C
    /// handler of a queue's last free entry may have marked the queue monitored meanwhile.
    #[test]
    fn a_send_resumed_after_the_srms_0c_checks_nothing_again() {
        let mut c = as400_send(0, 0x40);
        assert_eq!((send(&mut c), busy(&c)), (Some(0x0C), true));
        c.cpu.mem.bytes[SRQ as usize + 1] = 0x40; // the handler marks the queue header monitored
        assert_eq!((send(&mut c), busy(&c)), (None, false));
        // the next send is a new one: the monitored queue is seen
        assert_eq!(send(&mut c), Some(0x0A));
    }

    /// The zeroed first-message address is that of a list a dequeue empties, not of every
    /// emptied message list (the bus unit's buffer pool keeps its last address).
    #[test]
    fn the_zeroed_first_message_address_is_the_dequeues_alone() {
        let mut c = as400_send(0, 0);
        let head = SRQ as usize + List::Messages.head() as usize;
        c.cpu.mem.bytes[SRQ as usize] = List::Messages.flag();
        c.cpu.mem.bytes[head..head + 6].copy_from_slice(&(VR | SRM).to_be_bytes()[2..]);
        c.setlst(real(SRQ), List::Messages, &[]).unwrap();
        assert_eq!(c.cpu.mem.bytes[SRQ as usize] & List::Messages.flag(), 0);
        assert_ne!(c.cpu.mem.bytes[head..head + 6], [0; 6], "left as it was");
    }
}
