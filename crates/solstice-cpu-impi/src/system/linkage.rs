//! Supervisor linkage on the processor: the instructions of [`Linkage`], and the EE trace-hook
//! test only they use.  The linkage itself (`svl`, `svx`, the CRE chain) is the processor's,
//! below: the exception path uses it too.

use crate::decode::types::Reg;
use crate::decode::types::ByteReg;
use super::observe::{self, Observer};
use crate::decode::types::Cc;
use super::view::List;
use super::{check, prog, real, Bus, Fault, SysImpi, M48, R};
use crate::address::{Arch, RealAddress, VirtualAddress};
use crate::decode::linkage::Linkage;
use crate::decode::types::{Imm16, Imm8};

/// A FRAT entry's form (FNC2's table at CAT+A2).  `Ten`: the System/38's 10 bytes, the IAR, B0
/// and 2 bytes FNC2 ignores (SC21 p.10-222/223), which V2R1 and V2R2 keep.  `Eight`: the IAR
/// then B0, V3's (inferred from the licensed internal code's use).  A System/38 always takes
/// `Ten`; an AS/400 takes the form the system declares, else `Eight`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FratEntry {
    /// 10 bytes: the IAR, B0, 2 bytes ignored.
    Ten,
    /// 8 bytes: the IAR, B0.
    Eight,
}

/// What an SVL form loads for the routine it links to, besides B(E) (the CRE) and B0/IAR (the
/// entry): B1 and B2 take the addresses of the operands the form names (SVL1 one, SVL2 both),
/// and the implicit SVLs (MPL, DPL, PPR) put their immediate byte in byte register E.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SvlOperands {
    pub b1: Option<VirtualAddress>,
    pub b2: Option<VirtualAddress>,
    pub ibyte: Option<Imm8>,
}

impl SvlOperands {
    /// SVL0 and the exception SVL: nothing loaded.
    pub const NONE: SvlOperands = SvlOperands { b1: None, b2: None, ibyte: None };
    /// SVL1: B1 <- `a`.
    pub const fn one(a: VirtualAddress) -> SvlOperands {
        SvlOperands { b1: Some(a), b2: None, ibyte: None }
    }
    /// SVL2: B1 <- `a1`, B2 <- `a2`.
    pub const fn two(a1: VirtualAddress, a2: VirtualAddress) -> SvlOperands {
        SvlOperands { b1: Some(a1), b2: Some(a2), ibyte: None }
    }
    /// An implicit SVL (MPL, DPL, PPR): SVL2's loads and byte register E <- `ibyte`.
    pub const fn implicit(a1: VirtualAddress, a2: VirtualAddress, ibyte: Imm8) -> SvlOperands {
        SvlOperands { b1: Some(a1), b2: Some(a2), ibyte: Some(ibyte) }
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_linkage(&mut self, insn: Linkage) -> R<()> {
        match insn {
            // ---- stack (SC21 p.10-360/10-428)
            Linkage::Stack { stack, size } => {
                let (a, b) = (stack, size);
                let curva = self.cpu.va(a);
                let nxt_off = self.u16_(curva)?;
                let limit = self.u16_(curva + 2)?;
                let size = self.r(b);
                let t = nxt_off + size;
                if t > 0xFFFF {
                    return prog(0x1C, "STACK overflow".into());
                }
                if t > limit {
                    return prog(0x32, format!("stack exception (limit): stack {:012X} next {nxt_off:04X} + {size:X} > limit {limit:04X}", self.cpu.b[a.index()]));
                }
                let nxtva = VirtualAddress::new((curva.bits() & !0xFFFF) | nxt_off);
                self.w16(nxtva, t)?;
                self.w16(nxtva + 2, limit)?;
                self.w16(nxtva + 4, curva.bits() & 0xFFFF)?;
                self.w16(nxtva + 6, 0)?;
                self.set_r(a, nxt_off);
            }
            Linkage::Unstk { stack } => {
                let a = stack;
                let curva = self.cpu.va(a);
                if self.u16_(curva + 6)? & 1 != 0 {
                    return prog(0x32, "stack exception (flag)".into());
                }
                let v = self.u16_(curva + 4)?;
                self.set_r(a, v);
            }
            // ---- SVL family (SC21 ch.6)
            Linkage::Svl0 { index } => {
                self.svl(index.value(), SvlOperands::NONE, 0)?;
            }
            Linkage::Svl0c { mask, index } => {
                // SVL0C (6B X'xx', m): SVL0 to X'xx' (byte 2) when the condition code is in mask
                // m (byte 1's low digit, as BC's); byte 3 unused.  An AS/400 addition; its
                // semantics from the licensed internal code's use.
                if self.cc_in(mask) {
                    self.svl(index.value(), SvlOperands::NONE, 0)?;
                }
            }
            Linkage::Svlm { index } => {
                if self.cpu.ctl & 0x01 != 0 {
                    self.svl(index.value(), SvlOperands::NONE, 0)?;
                }
            }
            Linkage::Svl1 { index, op } => {
                let a = self.ea_of(op);
                self.svl(index.value(), SvlOperands::one(a), 0)?;
            }
            Linkage::Svlm1 { index, op } => {
                if self.cpu.ctl & 0x10 != 0 {
                    let a = self.ea_of(op);
                    self.svl(index.value(), SvlOperands::one(a), 0)?;
                }
            }
            Linkage::Svl2 { index, op1, op2 } => {
                let (i, a1, a2) = (index.value(), self.ea_of(op1), self.ea_of(op2));
                self.svl(i, SvlOperands::two(a1, a2), 0)?;
            }
            Linkage::Svx => self.svx()?,
            Linkage::Mpl { ibyte, op1, op2 } | Linkage::Dpl { ibyte, op1, op2 } => {
                let op: u8 = if matches!(insn, Linkage::Mpl { .. }) { 0xF9 } else { 0xFA };
                // MPL / DPL: implicit SVLs with index = opcode (SC21 p.6-7), as E8 PPR
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                self.svl(op, SvlOperands::implicit(a1, a2, ibyte), 0)?;
            }
            Linkage::Ppr { ibyte, op1, op2 } => {
                // PPR, perform paging request: an implicit SVL with index = opcode (SC21 p.6-7,
                // p.10-306); the SVL table entry E8 does the work
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                self.svl(0xE8, SvlOperands::implicit(a1, a2, ibyte), 0)?;
            }
            Linkage::Trace { kind, hook, word } => {
                if !self.ee_hook_ok(kind, hook, word) {
                    // an EE of another shape is not implemented
                    return Err(Fault::NotImpl("opcode EE".into()));
                }
                // EE ff hhhh tttt: a trace hook (an AS/400 addition, its meaning from the licensed
                // internal code's use), a no-op with tracing off; only the shapes ee_hook_ok
                // admits pass.
            }
            Linkage::Fnc2 { index, op1, op2 } => {
                // FNC2, FUNCTION CALL DOUBLE (SC21 p.9-44, 10-222): the stack entry at B3
                // (its first halfword = the next entry, at least 128 bytes on) saves B1-B2 at
                // +18, the updated IAR at +78 and B0 at +7A; B1/B2 <- the operands' effective
                // addresses; B0 and the IAR <- the FRAT entry selected by byte 1, the FRAT at
                // CAT+A2, its entries `FratEntry` long.
                let (idx, a1, a2) = (index.value(), self.ea_of(op1), self.ea_of(op2));
                let s = self.cpu.va(Reg::new(3));
                if s.bits() & 7 != 0 {
                    return prog(0x18, format!("FNC2: stack entry {s:012X} not doubleword aligned"));
                }
                let next = self.u16_(s)?;
                if next.wrapping_sub(s.bits() & 0xFFFF) & 0xFFFF < 128 {
                    return prog(0x18, format!("FNC2: stack entry {s:012X} shorter than 128 bytes"));
                }
                let entry = match self.cpu.arch {
                    Arch::S38 => FratEntry::Ten,
                    Arch::As400 => self.cpu.frat_entry,
                };
                let (iar, b0) = match entry {
                    // 256 10-byte entries (IAR, B0, 2 unused), the index times X'A', in virtual
                    // storage (SC21 p.9-44, 10-222/223): read through translation, as the table
                    // spans pages
                    FratEntry::Ten => {
                        let e = self.va6(real(0xA2)) + 10 * idx as u64;
                        (self.u16_(e)?, self.a6(e + 2)?)
                    }
                    FratEntry::Eight => {
                        let frat = self.obj(self.va6(real(0xA2)))?;
                        let e = frat + 8 * idx as u32;
                        (self.cpu.mem.u16(e) as u64, self.cpu.mem.u48(e + 2))
                    }
                };
                if iar & 1 != 0 || b0 & 1 != 0 {
                    return prog(0x18, format!("FNC2 {idx:02X}: FRAT entry {iar:04X} {b0:012X} not halfword aligned"));
                }
                self.w48(s + 0x18, self.cpu.b[1])?;
                self.w48(s + 0x1E, self.cpu.b[2])?;
                self.w16(s + 0x78, self.cpu.iar as u64)?;
                self.w48(s + 0x7A, self.cpu.b[0])?;
                self.cpu.b[1] = a1.into();
                self.cpu.b[2] = a2.into();
                self.cpu.b[0] = b0 & M48;
                self.cpu.iar = iar as u16;
            }
            Linkage::Trylk { function, lock } => self.try_lock(function.value(), lock)?,
            Linkage::ModeSet { .. } => {
                // An unnamed AS/400 extender, read as setting (r1 = 1) or resetting a processor
                // mode: a no-op on one processor with no asynchronous interrupts between
                // instructions; its operand unused.
            }
            Linkage::Form6d9 { op } => {
                let ad = self.ea_of(op);
                // An unnamed AS/400 extender, a no-op reading its halfword operand (read as an
                // IPL sequence number handed to the processor).
                self.u16_(ad)?;
            }
            Linkage::Setpem { .. } => {
                // SETPEM (6D.D 'Hn, X'x'': an AS/400 addition, not in SC21).  SC21 p.9-3:
                // program event monitoring = a range check of each instruction fetch against the
                // TDE's PEM start/stop addresses, enabled by TDE control mode bit 6, raising the PEM
                // exception.  PEM is not modelled (no range check, no exception), so setting its
                // controls has no effect here (read as the debug/trace facility, left off in
                // normal running).
            }
        }
        Ok(())
    }

    /// Whether an `EE` of `kind`, `hook` and `word` is a trace hook of a shape this crate
    /// models: EE 01 (a trace point), or EE 02 with a zero trailing word and a
    /// hook id whose top nibble is 4/C (routine entry/exit), 1/9 (program call/terminate), 3/B
    /// (the SVL router) or 7/F (V2R2's routine entry/exit, `7FFF`/`FFFF`).  Anything else is left
    /// to stop the run as unimplemented.
    fn ee_hook_ok(&self, kind: Imm8, hook: Imm16, word: Imm16) -> bool {
        match kind.value() {
            0x01 => true,
            0x02 => word.value() == 0 && matches!(hook.value() >> 12, 0x4 | 0xC | 0x1 | 0x9 | 0x3 | 0xB | 0x7 | 0xF),
            // EE 21 / EE 22 Fnnn tttt: a routine's entry and exit hooks (an AS/400 addition, its
            // meaning from the licensed internal code's use), admitted in EE 02's shape.
            0x21 | 0x22 => hook.value() >> 12 == 0xF,
            _ => false,
        }
    }
}

/// A call/return element on a TDE's list: its frame, and the address the list's link names it
/// by (V=R for an ACQ CRE, a process's own CREs by their virtual address).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cre {
    real: RealAddress,
    named: VirtualAddress,
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    // ------------------------------------------------------------------ SVL (SC21 ch.6)
    /// The CREs on TDE `t`'s list, first to last, each with the address its link names it by
    /// (TDE +0xE for the first, the element before's +2 for the rest).  A process's own CREs are
    /// chained by their virtual addresses and told from the ACQ's CREs by that form, so the
    /// processor keeps every link as it found it.
    fn cre_list(&mut self, t: RealAddress) -> R<Vec<Cre>> {
        let mut out: Vec<Cre> = Vec::new();
        if self.m8(t + 0xC) & 0x08 == 0 {
            return Ok(out);
        }
        let mut named = self.va6(t + 0xE);
        loop {
            let real = self.obj(named)?;
            if out.iter().any(|c| c.real == real) {
                return check(format!("CRE list of TDE {t:06X}: loop at {real:06X}"));
            }
            out.push(Cre { real, named });
            if self.m8(real) & 0x08 == 0 {
                return Ok(out);
            }
            named = self.va6(real + 2);
        }
    }

    fn set_cre_list(&mut self, t: RealAddress, l: &[Cre]) -> R<()> {
        if l.is_empty() {
            return self.w8(self.vr(t + 0xC), (self.m8(t + 0xC) & !0x08) as u64);
        }
        self.w8(self.vr(t + 0xC), (self.m8(t + 0xC) | 0x08) as u64)?;
        self.rw6(t + 0xE, l[0].named.into())?;
        for i in 0..l.len() {
            let x = l[i].real;
            if i + 1 < l.len() {
                self.rw6(x + 2, l[i + 1].named.into())?;
                self.w8(self.vr(x), (self.m8(x) | 0x08 | 0x04) as u64)?;
            } else {
                self.w8(self.vr(x), ((self.m8(x) & !0x08) | 0x04) as u64)?;
            }
        }
        Ok(())
    }

    fn acq(&mut self) -> R<RealAddress> {
        self.obj(self.va6(real(0x6A)))
    }

    /// A supervisor linkage through SVL table entry `idx`: byte 0 = first register saved and
    /// count - 1, byte 1 flag 0x20 = execute (else a no-op, except index 0), 0x80 = HMC routine,
    /// u16 = the offset in the table's segment.  The caller is saved in the last available CRE
    /// before the first in-use one (or the ACQ's first, put first on the TDE's list); the saved
    /// IAR is the IAR now (past the instruction, or at it when nullified).  B(E) <- the CRE;
    /// B1/B2/r(E) as the form loads them.
    pub(crate) fn svl(&mut self, idx: u8, operands: SvlOperands, mut exc: u16) -> R<()> {
        let next_iar = self.cpu.iar;
        let t = self.task();
        let tab0 = self.obj(self.va6(real(0x62)))?;
        let e0 = (tab0 + 4 * idx as u32).index();
        let ent: [u8; 4] = self.cpu.mem.bytes[e0..e0 + 4].try_into().unwrap();
        if idx != 0 && ent[1] & 0x20 == 0 {
            return Ok(());
        }
        if ent[1] & 0x80 != 0 {
            return check(format!(
                "SVL {idx:02X}: HMC CSAR entry (flag 80) -- not emulated"
            ));
        }
        if !self.cpu.disp_enabled && idx != 0 && self.tracing() {
            self.emit(&format!(
                "NOTE SVL {idx:02X} with dispatching disabled (SC21 p.10-411: machine check)"
            ));
        }
        let mut l = self.cre_list(t)?;
        let mut avail = None;
        for x in &l {
            if self.m8(x.real + 8) & 0x80 != 0 {
                break;
            }
            avail = Some(x.real);
        }
        let c = match avail {
            Some(c) => c,
            None => {
                let a = self.obj_q(self.va6(real(0x6A)))?;
                let mut al = self.lst(a, List::Messages)?;
                if al.is_empty() {
                    return self.wait_on(a, "SVL (ACQ empty)", None);
                }
                let c = al.remove(0);
                self.setlst(a, List::Messages, &al)?;
                let monitored = self.m8(c + 1) != 0;
                if monitored && self.cpu.arch == Arch::As400 {
                    // V3's CRE generation task waits on the SRC at CAT+0x88 (inferred from the
                    // licensed internal code's use; zero on V2R1 and V2R2)
                    self.monitored_cre_taken(a, c, true)?;
                }
                self.observer.queue(&view!(self), &observe::QueueEvent::Taken { queue: a, element: c, named: None });
                // An enqueue first: the element's next field takes the header's first
                // field.  On an empty list that leaves the last CRE's link at what the TDE
                // held -- zero for a newly built TDE -- not at the CRE's previous ACQ link: a
                // walk that follows the last CRE's link without testing descriptor bit 4 would
                // loop on a link to the task's next CRE.
                if l.is_empty() {
                    let first = self.ra6(t + 0xE);
                    self.rw6(c + 2, first)?;
                }
                // named as the ACQ named it (the list walk above remembered it)
                let named = self.named_message(c);
                l.insert(0, Cre { real: c, named });
                self.set_cre_list(t, &l)?;
                if monitored {
                    // received and chained without a save: available, whatever status it
                    // carried on the ACQ (inferred, not from the book: the licensed internal
                    // code returns CREs to the ACQ still marked in use; left so, the exception
                    // SVL would pass it for another CRE and a later SVX would resume its stale
                    // save)
                    self.w8(self.vr(c + 8), (self.m8(c + 8) & 0x7F) as u64)?;
                    // a monitored CRE (SVL receive), CRE byte X'74' bit 6 (SC21 p.6-5, 2-19,
                    // 6-10, 6-16), on the S/38 and the AS/400 alike.  An exception SVL records
                    // it in the CRE it is building.  An SVL0/1/2 is a descriptor access
                    // exception: the CRE, already received, stays chained to the TDE as
                    // available, the SVL is suspended (nullified, ILC 0) and the exception
                    // presented; the handler's SVX resumes it, and it finds that CRE without a
                    // receive.  On V2R1 and V2R2 the handler of the bit is what builds CREs
                    // onto the ACQ (inferred from the licensed internal code's use).
                    if idx == 0 {
                        exc |= 0x0200;
                    } else {
                        self.pending_concurrent |= 0x0200;
                        self.cpu.ilc = 0;
                        return Err(Fault::Prog(super::Access { code: 0x00, why: format!("monitored CRE {c:06X} (byte 1 {:02X}) received by SVL {idx:02X}", self.m8(c + 1)), nullify: true, va: None }));
                    }
                }
                c
            }
        };
        let (first, cnt) = ((ent[0] >> 4) as usize, (ent[0] & 15) as usize + 1);
        // status bit 1: an HMC procedure CRE (SC21 p.6-4), an S/38 OU task's exception
        let hmc = if self.cpu.hmc_cre { 0x4000_0000u64 } else { 0 };
        let st = 0x8000_0000u64
            | hmc
            | ((ent[0] as u64) << 16)
            | ((self.cpu.ilc as u64 & 7) << 8)
            | self.cpu.cc.to_status() as u64;
        self.w32(self.vr(c + 8), st)?;
        self.w16(self.vr(c + 0xC), next_iar as u64)?;
        for k in 0..cnt {
            let n = (first + k) & 15;
            self.w48(self.vr(c + 0xE + 6 * n as u32), self.cpu.b[n])?;
        }
        let acq = self.acq()?;
        self.w48(self.vr(c + 0x6E), self.vr(acq).into())?;
        self.w16(self.vr(c + 0x74), exc as u64)?;
        let tab = self.obj(self.va6(real(0x62)))?;
        self.cpu.b[0xE] = self.vr(c).into();
        if let Some(v) = operands.b1 {
            self.cpu.b[1] = v.into();
        }
        if let Some(v) = operands.b2 {
            self.cpu.b[2] = v.into();
        }
        if let Some(v) = operands.ibyte {
            self.set_rb(ByteReg::new(0xE), v.value() as u64);
        }
        let off = u16::from_be_bytes([ent[2], ent[3]]);
        // SC21 p.6-10: S[0] holds the SID of the SVL table, R[0] the entry's offset.  On the
        // S/38 that SID is the one CAT+0x62 names (SM1's: 0000 0100); the AS/400 form is the
        // table's V=R segment
        let sid = match self.cpu.arch {
            Arch::As400 => u64::from(self.vr(tab)),
            Arch::S38 => u64::from(self.va6(real(0x62))),
        };
        self.cpu.b[0] = (sid & !0xFFFF) | off as u64;
        self.cpu.iar = off;
        Ok(())
    }

    /// SVX: restore CC, IAR and the saved registers from the first in-use CRE and mark it
    /// available; if the available CREs passed are >= TDE byte 0xD (the maximum) and >= 1,
    /// return the first CRE to the ACQ (an implicit send).
    pub(crate) fn svx(&mut self) -> R<()> {
        let t = self.task();
        let mut l = self.cre_list(t)?;
        let mut navail = 0u32;
        let mut used = None;
        for x in &l {
            if self.m8(x.real + 8) & 0x80 != 0 {
                used = Some(x.real);
                break;
            }
            navail += 1;
        }
        let Some(u) = used else {
            return prog(0x18, "SVX without an in-use CRE".into());
        };
        let st = self.cpu.mem.u32(u + 8);
        let (first, cnt) = (((st >> 20) & 15) as usize, ((st >> 16) & 15) as usize + 1);
        self.cpu.cc = Cc::from_status(st as u8);
        self.cpu.iar = self.cpu.mem.u16(u + 0xC);
        for k in 0..cnt {
            let n = (first + k) & 15;
            self.cpu.b[n] = self.ra6(u + 0xE + 6 * n as u32);
        }
        // an HMC procedure CRE (an S/38 OU task's exception, status bit 1, SC21 p.6-4): SVX
        // restores the CSAR, so the task runs its HMC procedure again (TDE status bit 1)
        if self.cpu.arch == Arch::S38 && self.m8(u + 8) & 0x40 != 0 {
            self.w8(self.vr(t + 0x2C), (self.m8(t + 0x2C) | 0x40) as u64)?;
        }
        self.w8(self.vr(u + 8), (self.m8(u + 8) & 0x7F) as u64)?;
        let mx = self.m8(t + 0xD) as u32;
        if navail >= mx && navail >= 1 {
            let ret = l.remove(0).real;
            self.set_cre_list(t, &l)?;
            self.w8(self.vr(ret), (self.m8(ret) & !0x04) as u64)?;
            let a = self.obj(self.va6(ret + 0x6E))?;
            let mut al = self.lst(a, List::Messages)?;
            al.insert(0, ret);
            self.setlst(a, List::Messages, &al)?;
            self.observer.queue(&view!(self), &observe::QueueEvent::Enqueued { queue: a, element: ret, named: None });
            self.w8(self.vr(ret), (self.m8(ret) | 0x04) as u64)?;
            let mut moved = Vec::new();
            for w in self.tde_list(a)? {
                self.deq_tde(a, w)?;
                self.wake(w)?;
                moved.push(w);
            }
            self.maybe_preempt(&moved, false)?;
        }
        Ok(())
    }

    /// A MONITORED element (byte 1 nonzero) was taken from queue `q`.  When `q` is the ACQ
    /// (CAT+0x68) and the element's byte 1 bit 01 is set -- a low-water CRE, the first of a
    /// batch the CRE-generation task added -- the processor sends a count to the SRC named at
    /// **CAT+0x88**, on which the CRE generation task waits.  Not documented: taken as the
    /// AS/400's HLIC counterpart of SC21's monitored-CRE exception.  Without it the ACQ runs dry.
    ///
    /// On the S/38 CAT+0x88 is the hold hash table (Fig. 2-2).  A RECM/DQM that takes a
    /// monitored element from the ACQ (`by_svl` false) is the S/38's ordinary monitored SRM
    /// descriptor exception X'0C' (SC21 p.2-19), which the caller presents: nothing more here.
    /// An SVL's implicit receive of a monitored CRE is concurrent exception bit 6 in CRE byte
    /// X'74' (p.6-5, 2-19), which the SVL presents on every machine (`svl`); a System/38 that
    /// gets here stops instead.  OS/400 V1 has the S/38's CAT here too (the hold hash table at
    /// CAT+88): no count is sent.
    pub(crate) fn monitored_cre_taken(&mut self, q: RealAddress, m: RealAddress, by_svl: bool) -> R<()> {
        if self.cpu.arch == Arch::S38 && !by_svl {
            return Ok(());
        }
        if self.cpu.arch == Arch::S38 {
            let acq = self.obj(self.va6(real(0x6A)))?;
            if q == acq && self.m8(m + 1) != 0 {
                return self.stop_not_in_arch(format!(
                    "monitored CRE {m:06X} (byte 1 {:02X}) taken from the ACQ {q:06X}: the S/38's concurrent exception (CRE+74 bit 6, SC21 p.6-10) is not modelled, and the AS/400's CAT+0x88 SENDC is not the S/38's",
                    self.m8(m + 1)
                ));
            }
            return Ok(());
        }
        // OS/400 V1 keeps the System/38's hold tables in the CAT: its CAT+88 names the hold hash
        // table, not a counter.  A count sent there would add one to the table's entry 4 at every
        // low-water CRE, turning it into a chain head that names whatever record has that index
        if self.hold_tables_in_cat() {
            return Ok(());
        }
        if self.m8(m + 1) & 0x01 == 0 {
            return Ok(());
        }
        let acq = self.obj(self.va6(real(0x6A)))?;
        if q != acq {
            return Ok(());
        }
        let src = self.va6(real(0x8A));
        if src == VirtualAddress::new(0) {
            return Ok(());
        }
        let src = self.obj(src)?;
        if self.tracing() {
            self.emit(&format!("MONITORED CRE {m:06X} taken from the ACQ {q:06X}: SENDC {src:06X} (CAT+0x88, CRE generation)"));
        }
        self.send_count(src, super::queue::Sender::Hlic { why: "monitored CRE", noswitch: true })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NoBus, VR};
    use super::*;

    const PD: u64 = 0x10000;
    const OPW: u64 = 0x8000; // the operand word: a frame's real address

    /// A 1 MB store with its PD at real 0x10000 (pointer at 0x1A) and B0 = V=R 0.
    fn sys(frame: u64) -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
        m[OPW as usize..OPW as usize + 4].copy_from_slice(&(frame as u32).to_be_bytes());
        let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR;
        c
    }

    /// A lock at real 0x60000 named by B1 (V=R), the current task at 0x40000: TRYLK 2,000(B1).
    fn trylk(descriptor: u8, count: u16, limit: u16) -> (SysImpi<NoBus>, usize, Result<(), Fault>) {
        trylk_f(2, descriptor, count, limit)
    }

    fn trylk_f(function: u8, descriptor: u8, count: u16, limit: u16) -> (SysImpi<NoBus>, usize, Result<(), Fault>) {
        let (l, t) = (0x60000usize, 0x40000u64);
        let mut c = sys(0);
        c.cpu.cur = crate::system::test_tde(t);
        c.cpu.b[1] = VR | l as u64;
        c.cpu.mem.bytes[l] = descriptor;
        c.cpu.mem.bytes[l + 8..l + 10].copy_from_slice(&count.to_be_bytes());
        c.cpu.mem.bytes[l + 10..l + 12].copy_from_slice(&limit.to_be_bytes());
        c.cpu.mem.bytes[l + 0x20..l + 0x24].copy_from_slice(&[0, 0, 0, 7]); // the caller's recursion count
        c.cpu.cc = Cc::new(2);
        let r = c.execute(0x6D, &[0x6D, function << 4 | 0xF, 0x10, 0x00]);
        (c, l, r)
    }

    /// TRYLK on a free lock takes it as RECC with immediate 0x20 does: the count received, the
    /// current TDE at +0x12, CC 0 -- the fast path every caller skips its own locking on.  The
    /// recursion count at +0x20 is the licensed internal code's and stays.
    #[test]
    fn trylk_takes_a_free_lock_and_records_the_holder() {
        let (c, l, r) = trylk(0x81, 1, 1);
        r.unwrap();
        assert_eq!(c.cpu.cc, Cc::new(0));
        assert_eq!(c.cpu.mem.u16(real(l as u64 + 8)), 0, "the count received");
        let holder = c.tde_va_of(real(0x40000)).bits().to_be_bytes();
        assert_eq!(&c.cpu.mem.bytes[l + 0x12..l + 0x18], &holder[2..], "the holder is the current task");
        assert_eq!(&c.cpu.mem.bytes[l + 0x20..l + 0x24], &[0, 0, 0, 7]);
        assert_eq!(c.cpu.cur, crate::system::test_tde(0x40000), "the task runs on");
    }

    /// TRYLK on a held lock changes nothing and does not wait: CC 1.  The callers then compare
    /// the holder with their own TDE (a recursive hold), take the lock with RECC 0x20, or give up
    /// with a busy result.
    #[test]
    fn trylk_on_a_held_lock_gives_cc_1_and_does_not_wait() {
        let (mut c, l, _) = trylk(0x81, 0, 1);
        c.cpu.mem.bytes[l + 0x12..l + 0x18].copy_from_slice(&[0, 0, 0, 0x05, 0x00, 0x00]); // another holder
        let before = c.cpu.mem.bytes[l..l + 0x24].to_vec();
        c.cpu.cc = Cc::new(2);
        c.execute(0x6D, &[0x6D, 0x2F, 0x10, 0x00]).unwrap();
        assert_eq!(c.cpu.cc, Cc::new(1));
        assert_eq!(c.cpu.mem.bytes[l..l + 0x24].to_vec(), before, "nothing changes");
        assert_eq!(c.cpu.cur, crate::system::test_tde(0x40000), "the task does not wait");
    }

    /// Function 2 records the holder whatever the descriptor, as RECC 0x20 does: descriptor
    /// bit 7 (0x01) only chooses whether a send wakes the first waiter or all of them.
    #[test]
    fn trylk_records_the_holder_whatever_the_descriptor() {
        for descriptor in [0x80, 0x81, 0x90, 0x91] {
            let (c, l, r) = trylk(descriptor, 3, 1);
            r.unwrap();
            let holder = c.tde_va_of(real(0x40000)).bits().to_be_bytes();
            assert_eq!(c.cpu.cc, Cc::new(0), "descriptor {descriptor:02X}");
            assert_eq!(c.cpu.mem.u16(real(l as u64 + 8)), 2, "descriptor {descriptor:02X}");
            assert_eq!(&c.cpu.mem.bytes[l + 0x12..l + 0x18], &holder[2..], "descriptor {descriptor:02X}");
        }
    }

    /// Function 0 receives the counter without waiting as function 2 does, but writes no
    /// holder, even on a lock: the try-receive the licensed internal code uses where it keeps
    /// no holder (a result of 0 or busy 5).
    #[test]
    fn trylk_function_0_receives_without_recording_a_holder() {
        let (c, l, r) = trylk_f(0, 0x81, 1, 1);
        r.unwrap();
        assert_eq!(c.cpu.cc, Cc::new(0));
        assert_eq!(c.cpu.mem.u16(real(l as u64 + 8)), 0);
        assert_eq!(&c.cpu.mem.bytes[l + 0x12..l + 0x18], &[0; 6]);
        let (c, _, r) = trylk_f(0, 0x81, 0, 1);
        r.unwrap();
        assert_eq!(c.cpu.cc, Cc::new(1), "not available: CC 1, no wait");
        assert_eq!(c.cpu.cur, crate::system::test_tde(0x40000));
    }

    /// The licensed internal code uses functions 0 and 2; another stops the run and names it.
    #[test]
    fn trylk_with_another_function_stops_the_run() {
        let mut c = sys(0);
        c.cpu.b[1] = VR | 0x60000;
        match c.execute(0x6D, &[0x6D, 0x3F, 0x10, 0x00]) {
            Err(Fault::NotImpl(why)) => assert!(why.contains("function 3"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// SVX restores the CC, the IAR and the base registers from the CRE and nothing of the TDE
    /// (SC21-9037-03 p.10-402): a change a routine entered by SVL makes to TDE +0x92 outlives
    /// its return, whether the task's state that STTDH stores (a user-state task stays in user
    /// state) or OS/400 V1R1's lock count, which its lock and unlock routines count there.
    #[test]
    fn svx_leaves_the_tde_alone() {
        for (inside, after) in [(Some(0x0001u16), 0x0001u16), (None, 0x0002)] {
            let mut c = sys(0);
            let (t, cre, tab) = (0x40000u64, 0x41000u64, 0x50000u64);
            c.cpu.cur = crate::system::test_tde(t);
            c.cpu.mem.bytes[t as usize + 0xC] = 0x08; // a CRE list
            c.rw6(real(t + 0xE), VR | cre).unwrap();
            c.rw6(real(0x62), VR | tab).unwrap(); // the SVL table
            c.rw6(real(0x6A), VR | 0x42000).unwrap(); // the ACQ
            c.cpu.mem.bytes[tab as usize + 4..tab as usize + 8].copy_from_slice(&[0x00, 0x20, 0x01, 0x00]);
            let before: u16 = if inside.is_some() { 0x0080 } else { 0x0001 };
            c.cpu.mem.bytes[t as usize + 0x92..t as usize + 0x94].copy_from_slice(&before.to_be_bytes());
            c.execute(0x3F, &[0x3F, 0x01]).unwrap(); // SVL0 01
            assert_eq!(c.cpu.iar, 0x0100, "entered the routine");
            match inside {
                Some(v) => {
                    c.cpu.b[1] = (c.cpu.b[1] & !0xFFFF) | u64::from(v);
                    c.execute(0x79, &[0x79, 0x1E, 0x00, 0x00]).unwrap(); // STTDH 1
                }
                None => c.cpu.mem.bytes[t as usize + 0x93] = 0x02, // the lock count: 1 -> 2
            }
            c.execute(0x3E, &[0x3E, 0x00]).unwrap(); // SVX
            assert_eq!(c.cpu.mem.u16(real(t + 0x92)), after, "SVX leaves TDE +0x92 as the routine left it");
        }
    }

    /// A process's own CRE linked by its virtual address keeps that link through an SVL that
    /// puts an ACQ CRE before it and the SVX that gives the ACQ CRE back: the two kinds are told
    /// apart by the link's form, so relinking every CRE in the V=R form would send a walk past
    /// the process's own CREs.
    #[test]
    fn the_cre_list_keeps_the_virtual_links_vlic_made() {
        use super::super::M48;
        let (fr, page) = (0x2Au64, 0xB001_2E00_0200u64);
        let mut c = sys(0);
        let e = (PD + 32 * fr) as usize;
        c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
        c.cpu.mem.bytes[e + 0x0D] = 0x80; // mapped: valid
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((fr << 9) as u32).to_be_bytes()[1..]);
        let own = (fr << 9) as usize; // the process's CRE, in use, alone on the list
        let (t, acq, free, tab) = (0x40000usize, 0x42000usize, 0x43000usize, 0x50000usize);
        c.cpu.cur = crate::system::test_tde(t as u64);
        c.cpu.mem.bytes[t + 0xC] = 0x08;
        c.rw6(real(t as u64 + 0xE), page).unwrap();
        c.cpu.mem.bytes[own] = 0x04;
        c.cpu.mem.bytes[own + 8] = 0x80;
        c.rw6(real(0x62), VR | tab as u64).unwrap();
        c.rw6(real(0x6A), VR | acq as u64).unwrap();
        c.cpu.mem.bytes[acq] = 0x08;
        c.rw6(real(acq as u64 + 0xA), VR | free as u64).unwrap();
        c.cpu.mem.bytes[tab + 4..tab + 8].copy_from_slice(&[0x00, 0x20, 0x01, 0x00]);
        c.execute(0x3F, &[0x3F, 0x01]).unwrap(); // SVL0 01: the ACQ's CRE goes first
        assert_eq!(c.ra6(real(t as u64 + 0xE)) & M48, VR | free as u64, "the TDE names the ACQ CRE");
        assert_eq!(c.ra6(real(free as u64 + 2)) & M48, page, "its link names the process's CRE as VLIC did");
        c.execute(0x3E, &[0x3E, 0x00]).unwrap(); // SVX: the ACQ CRE is available again
        c.execute(0x3E, &[0x3E, 0x00]).unwrap(); // SVX: it goes back to the ACQ
        assert_eq!(c.ra6(real(t as u64 + 0xE)) & M48, page, "the TDE names its own CRE virtually again");
        assert_eq!(c.ra6(real(acq as u64 + 0xA)) & M48, VR | free as u64, "the ACQ has its CRE back");
    }

    /// A machine whose CAT names the ACQ at 0x50000 and, at CAT+88, `cat88`; a low-water CRE
    /// (byte 1 bit 01) at 0x51000.  `v1`: declared OS/400 V1.
    fn low_water(v1: bool, cat88: u64) -> SysImpi<NoBus> {
        let mut c = SysImpi::from_image(vec![0u8; 1 << 20], crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        if v1 {
            c.cpu.declare_v1();
        }
        c.cpu.b[0] = VR;
        c.cpu.mem.bytes[0x6A..0x70].copy_from_slice(&(VR | 0x50000).to_be_bytes()[2..]);
        c.cpu.mem.bytes[0x8A..0x90].copy_from_slice(&(VR | cat88).to_be_bytes()[2..]);
        c.cpu.mem.bytes[0x51001] = 0x01;
        c.cpu.cur = crate::system::test_tde(0x40000);
        c
    }

    /// OS/400 V1's CAT+88 names the hold hash table (the System/38's CAT, SC21-9037-03): taking
    /// a low-water CRE from the ACQ sends no count there.  A count sent there added one to the
    /// table's entry 4 at every low-water CRE, so that a hold on an object hashing to entry 4
    /// found a chain starting at whatever record had that index.
    #[test]
    fn a_low_water_cre_leaves_v1s_hold_hash_table_alone() {
        let hht = 0x7E600;
        let mut c = low_water(true, hht);
        assert!(c.hold_tables_in_cat(), "V1's hold tables are the CAT's");
        assert_eq!(c.va6(real(0x8A)), VirtualAddress::new(VR | hht), "the hold instructions' hash table is CAT+88's");
        let before = c.cpu.mem.bytes[hht as usize..hht as usize + 0x1000].to_vec();
        for _ in 0..3 {
            c.monitored_cre_taken(real(0x50000), real(0x51000), true).unwrap();
        }
        assert_eq!(c.cpu.mem.u16(real(hht + 8)), 0, "entry 4 is still empty");
        assert!(c.cpu.mem.bytes[hht as usize..hht as usize + 0x1000] == before[..], "the hold hash table is unchanged");
    }

    /// Where the hold tables are not the CAT's (V2 and later name them in registers), CAT+88
    /// names the counter the CRE generation task waits on, and each low-water CRE taken from
    /// the ACQ adds one to it.
    #[test]
    fn a_low_water_cre_counts_on_cat_88_where_the_hold_tables_are_not_the_cat() {
        let src = 0x52000;
        let mut c = low_water(false, src);
        assert!(!c.hold_tables_in_cat());
        c.monitored_cre_taken(real(0x50000), real(0x51000), true).unwrap();
        c.monitored_cre_taken(real(0x50000), real(0x51000), true).unwrap();
        assert_eq!(c.cpu.mem.u16(real(src + 8)), 2, "two counts");
    }
}
