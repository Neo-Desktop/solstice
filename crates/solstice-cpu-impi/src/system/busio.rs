//! Bus I/O on the processor: the instructions of [`Busio`], through the processor's bus entry
//! (`bus_operate`).

use crate::decode::types::Reg;
use super::observe::{self, Observer};
use super::view::List;
use super::{check, hex, real, Bus, BusFault, BusOp, Fault, Issue, Suspended, SysImpi, R};
use crate::address::VirtualAddress;
use crate::decode::busio::Busio;

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_busio(&mut self, insn: Busio) -> R<()> {
        // on the S/38 the bus operations' 0D r,7 and r,8 are unassigned and dispatch traps them
        // (an implicit SVL): they never reach here
        match insn {
            Busio::Operate { block } => {
                // bus operation (as VLIC's bus manager uses it).  Where the system declares it
                // (OS/400 V1), the instruction enables task dispatching first, as ETD does: V1's
                // storage management disables dispatching, releases its lock, issues the request
                // and takes the lock back with RECC, with no ETD between -- the task waits in
                // the instruction with dispatching enabled
                let enables = self.cpu.io_enables_dispatching && !self.cpu.disp_enabled;
                if enables {
                    // the block is translated before anything changes: an instruction that
                    // takes a page fault on its block has not run, and leaves dispatching off
                    let va = self.cpu.va(block);
                    self.xlate(va, 1)?;
                    self.cpu.disp_enabled = true;
                    if self.cpu.cur.is_some_and(|c| self.timed(c.address())) {
                        self.cpu.clock.task = self.cpu.clock.task.start(self.cpu.clock.time);
                    }
                }
                match self.bus_operate(block, Issue::Synchronous) {
                    // the operation ended in the instruction and the task did not wait: the
                    // rest of ETD, the dispatcher's look at the prime TDQ -- a task made ready
                    // while dispatching was off (the lock's release just before) runs now
                    Ok(()) if enables => self.dispatch("bus operation")?,
                    // the bus refused the operation with a program exception: dispatching as
                    // the instruction found it, the task timer stopped as DTD stops it
                    Err(Fault::Prog(x)) if enables => {
                        self.cpu.disp_enabled = false;
                        self.cpu.clock.task = self.cpu.clock.task.stop(self.cpu.clock.time);
                        return Err(Fault::Prog(x));
                    }
                    other => other?,
                }
            }
            Busio::OperateAsync { block } => {
                // ASYNCHRONOUS bus operation (its issuer does not test +0xF afterwards); its
                // end comes later
                self.bus_operate(block, Issue::Asynchronous)?;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ the bus
    pub(crate) fn bus_operate(&mut self, a: Reg, issue: Issue) -> R<()> {
        let va = self.cpu.va(a);
        let real = self.xlate(va, 1)?;
        let mut block = [0u8; 0x40];
        block.copy_from_slice(&self.cpu.mem.bytes[real.index()..real.index() + 0x40]);
        let op = BusOp {
            va,
            real,
            block,
            issue,
        };
        let mut bus = self.bus.take().expect("bus present");
        let res = bus.operate(&op, self);
        self.bus = Some(bus);
        match res {
            // the bus had the issuing task wait for the operation's end (`bus_wait`): the
            // instruction completes and the task is dispatched away
            Ok(_) if self.cpu.cur.is_some_and(|c| self.cpu.bus_waits.iter().any(|(t, _, _)| *t == c)) => Err(Fault::Suspend),
            Ok(_) => Ok(()),
            Err(BusFault::Program(a)) => Err(Fault::Prog(a)),
            Err(BusFault::Stop(s)) => check(s),
        }
    }

    /// HLIC side of an incoming bus message (the shape chosen here: HLIC's is not documented): a
    /// receive buffer from the free-SRM pool VLIC keeps on CAT+0xB8, or the processor's own
    /// overflow area when it is empty; EQM on the I/O register table's queue (+0x82), SENDC its
    /// counter (+0x8A).
    pub(crate) fn deliver_bus_msg(
        &mut self,
        unit: u8,
        func: u8,
        src: u8,
        ua: u8,
        data: Option<[u8; 12]>,
    ) -> R<()> {
        let pool = self.obj(self.va6(real(0xBA)))?;
        let mut pl = self.lst(pool, List::Messages)?;
        let base = if !pl.is_empty() {
            let base = pl.remove(0);
            self.setlst(pool, List::Messages, &pl)?;
            self.w8(self.vr(base), (self.m8(base) & !0x04) as u64)?;
            base
        } else {
            let b = u64::from(self.cpu.hlic.spare_message(self.cpu.hlic_next));
            self.cpu.hlic_next += 1;
            real(b)
        };
        let mut m = [0u8; 0x20];
        m[0] = 0x60;
        m[0xC] = 0xF0;
        m[0xE] = unit;
        m[0x12] = src;
        if let Some(d) = data {
            m[0x14..0x20].copy_from_slice(&d);
        }
        m[0x11] = ua & 0x1F;
        m[0x17] = func;
        self.put_noted(base, &m);
        let iot = self.obj(self.va6(real(0x2A)))?;
        let q = self.obj(self.va6(iot + 0x82))?;
        let c = self.obj(self.va6(iot + 0x8A))?;
        self.enq_msg(q, base, 0)?;
        if self.tracing() {
            self.emit(&format!(
                "BUS MSG in: SRM {base:06X} -> {q:06X} (+C F0 +E {unit:02X} +12 {src:02X} +17 {func:02X}) + SENDC {c:06X}"
            ));
        }
        self.send_count(c, super::queue::Sender::Hlic { why: "bus message", noswitch: false })?;
        Ok(())
    }

    /// HLIC side of an IOP-originated IPCF request (`Inbound::Request`; the routing as VLIC expects it): the
    /// receive buffer as for a bus message, filled the same way (+0x10 the bus byte), enqueued on
    /// the router's SRQ `queue` and its waiters woken (as a request end wakes them).
    pub(crate) fn deliver_request(&mut self, queue: VirtualAddress, bus: u8, ua: u8, src: u8, data: [u8; 12]) -> R<()> {
        let pool = self.obj(self.va6(real(0xBA)))?;
        let mut pl = self.lst(pool, List::Messages)?;
        let base = if !pl.is_empty() {
            let base = pl.remove(0);
            self.setlst(pool, List::Messages, &pl)?;
            self.w8(self.vr(base), (self.m8(base) & !0x04) as u64)?;
            base
        } else {
            let b = u64::from(self.cpu.hlic.spare_message(self.cpu.hlic_next));
            self.cpu.hlic_next += 1;
            real(b)
        };
        let mut m = [0u8; 0x20];
        m[0] = 0x60;
        m[0xC] = 0xF0;
        m[0x10] = bus;
        m[0x11] = ua;
        m[0x12] = src;
        m[0x14..0x20].copy_from_slice(&data);
        self.put_noted(base, &m);
        let q = self.obj(queue)?;
        self.enq_msg(q, base, 0)?;
        let moved = self.wake_waiters(q)?;
        if self.tracing() {
            self.emit(&format!("BUS REQUEST in: SRM {base:06X} -> router SRQ {q:06X} (+C F0 +10 {bus:02X} +11 {ua:02X} +14 {})", hex(&data)));
        }
        if self.cpu.cur.is_none() {
            self.dispatch("inbound request")
        } else {
            self.maybe_preempt(&moved, false)
        }
    }

    /// A synchronous (`0D r,8`) request's issuing task waits in the instruction for the
    /// operation's end ([`super::BusIo::suspend`]): kept in `bus_waits` by its op block and
    /// dispatched away once the instruction completes ([`Fault::Suspend`]).  It stays on the
    /// prime TDQ, where the licensed internal code still sees it ready -- it moves TDEs itself
    /// (DQTDE, ENQTDE), and a TDE it believes ready but cannot find would end up on a wait list
    /// and the TDQ at once -- and the dispatcher passes over it until the end comes.  With task
    /// dispatching disabled, or no task, it cannot wait and runs on.
    pub(crate) fn bus_wait(&mut self, block: VirtualAddress) -> R<Suspended> {
        let Some(c) = self.cpu.cur else { return Ok(Suspended::Running) };
        if !self.cpu.disp_enabled {
            return Ok(Suspended::Running);
        }
        self.cpu.bus_waits.push((c, block, false));
        if self.tracing() {
            let n = self.tname();
            self.emit(&format!("BUS WAIT: {n} waits in 0D r,8 for the end of the operation at {block:012X}"));
        }
        Ok(Suspended::Waiting)
    }

    /// The end of a synchronous request ([`super::Inbound::SynchronousEnd`]): completed in its
    /// block as [`Self::post_reqend`] does without enqueueing, and the task waiting for it
    /// dispatchable again.  Where it then is depends on what happened during the wait:
    ///
    /// * on the prime TDQ (where it waited, or put back there by the code, as a priority change
    ///   does): nothing is enqueued; it is dispatched at once when the processor is in the wait
    ///   state, else it preempts as a send would;
    /// * taken off the TDQ by the licensed internal code and not put back (a DQTDE: it suspends
    ///   a task to resume it later itself, through a send): left where the code put it --
    ///   putting it back on the TDQ here would leave it there and, when the code resumes it, put
    ///   it there a second time;
    /// * put on a queue by the code during the wait (an EQTDE, its enqueued bit, TDE byte 0
    ///   `0x04`, set) though no DQTDE took it -- it was on no queue when it began to wait: left
    ///   there too, for the send that later releases it;
    /// * on no queue when it began to wait and still on none (a task the code runs off the
    ///   TDQ): made ready, as a send would.
    pub(crate) fn complete_sync(&mut self, va: VirtualAddress, rid: u32, blob: [u8; 16], status: u32) -> R<()> {
        self.post_reqend(va, rid, blob, status, false)?;
        let Some(i) = self.cpu.bus_waits.iter().position(|(_, b, _)| *b == va) else { return Ok(()) };
        let (t, _, taken) = self.cpu.bus_waits.remove(i);
        let t = t.address();
        let p = self.prime()?;
        let ready = self.tde_list(p)?.contains(&t);
        let placed = taken || self.m8(t) & 0x04 != 0;
        if self.tracing() {
            let what = if ready { "dispatchable on the TDQ" } else if placed { "left where the code put it" } else { "made ready" };
            self.emit(&format!("BUS WAIT over: task {t:06X} {what}, the operation at {va:012X} ended"));
        }
        if !ready {
            if placed {
                return Ok(());
            }
            self.wake(t)?;
        }
        if self.cpu.cur.is_none() {
            self.dispatch("bus completion")
        } else {
            self.maybe_preempt(&[t], false)
        }
    }

    /// The end of an asynchronous request (Inbound::RequestEnd), or with `enqueue` false the
    /// completion of a synchronous one in its op block (`0D r,8` command 01 of the disk VLIC:
    /// the same bytes as the op-end, read as soon as the instruction ends, no enqueue).
    pub(crate) fn post_reqend(&mut self, va: VirtualAddress, rid: u32, blob: [u8; 16], status: u32, enqueue: bool) -> R<()> {
        let r = self.xlate(va, 1)?;
        // the 16-byte extended reply: to the real address at the request message's +0x14 (the
        // message's real address is the op block's +0x24); the D-IPL bundle's is its request
        // slot +0x18
        let msg = self.cpu.mem.u32(r + 0x24) as u64;
        let rr = if msg != 0 && msg + 0x18 <= self.cpu.ms { self.cpu.mem.u32(real(msg + 0x14)) as u64 } else { 0 };
        let reply = if rr != 0 && rr + 16 <= self.cpu.ms {
            self.put_noted(real(rr), &blob);
            Some(real(rr))
        } else {
            let req = va - 0x40;
            self.wr(req + 0x18, &blob)?;
            None
        };
        self.observer.request_end(&view!(self), &observe::RequestEnd { id: rid, status, block: r, reply, bytes: blob });
        let mut oe = [0u8; 12];
        oe[2] = 0x80;
        oe[3] = 0x02;
        oe[4..8].copy_from_slice(&rid.to_be_bytes());
        oe[8..12].copy_from_slice(&status.to_be_bytes());
        self.put_noted(r + 0x34, &oe);
        self.put_noted(r + 0xF, &[0x02]);
        if !enqueue {
            if self.tracing() {
                self.emit(&format!(
                    "BUS REQUEST COMPLETE (synchronous): block {r:06X} +F 02, response 00008002 {rid:08X} {status:08X}, blob {}",
                    hex(&blob)
                ));
            }
            return Ok(());
        }
        let q = self.obj(self.va6(r + 0x12))?;
        self.set_msg_va(r, va);
        self.enq_msg(q, r, 0)?;
        let moved = self.wake_waiters(q)?;
        if self.tracing() {
            self.emit(&format!(
                "BUS REQUEST END: block {r:06X} +F 02, response 00008002 {rid:08X} {status:08X}, blob {} -> SRQ {q:06X}",
                hex(&blob)
            ));
        }
        if self.cpu.cur.is_none() {
            self.dispatch("request end")
        } else {
            self.maybe_preempt(&moved, false)
        }
    }

    /// The bus's look (`Bus::look`), at the step it asked for.
    pub(crate) fn bus_looks(&mut self) -> R<()> {
        if self.cpu.arch == crate::address::Arch::S38 {
            return self.stop_not_in_arch("the bus asked for a look: the S/38 has no bus".into());
        }
        let mut bus = self.bus.take().expect("bus present");
        let res = bus.look(self);
        self.bus = Some(bus);
        match res {
            Ok(()) => Ok(()),
            Err(BusFault::Program(a)) => check(format!("the bus's look raised a program exception: {a}")),
            Err(BusFault::Stop(s)) => check(s),
        }
    }
}
