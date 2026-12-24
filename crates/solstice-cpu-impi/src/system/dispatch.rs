//! The dispatch of the system-level processor: a decoded instruction to its family's executor
//! (`system/<family>.rs`, the semantics with their sources), and the bytes no family decodes to
//! the not-implemented stop with the text that names them.

use super::linkage::SvlOperands;
use super::{prog, Bus, Fault, SysImpi, R};
use crate::address::Arch;
use crate::decode::types::{Imm8, Storage};
use crate::decode::{ilen, Insn, Instruction, Op, Status};
use super::observe::Observer;

/// The operation exception's code (SC21-9037-03 p.2-20): an invalid operation code, the
/// instruction suppressed.
const OPERATION: u8 = 0x30;

/// What the System/38's processor does with an operation code (SC21-9037-03 p.6-7, Appendix B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum S38Operation {
    /// A basic operation code: the processor executes it.
    Basic,
    /// 00, 40 and FF: reserved, the operation exception.
    Invalid,
    /// Any other operation code, or an extender, the processor does not implement: trapped,
    /// an implicit SVL whose index is the operation code.
    Trapped,
}

/// The System/38's treatment of `i` (SC21-9037-03 p.6-7; Appendix B, Figures B-1 and B-2).
/// The forms this crate names as the manual's (`Status::Documented`) are basic, except those
/// Figure B-2 marks as implicit SVLs: SSCA (BE 8) and the short and long floating-point
/// conversions and compares AE/CE 7 and A-F.  MPL, DPL and PPR, the implicit SVLs of Figure
/// B-1, are trapped by their own executors.  0D with extender E or F is reserved for
/// development testing with unpredictable results: it stays the not-implemented stop.  9F is
/// ALHBL whatever its extender (p.10-20), though this crate names extenders 0 and 1 by the
/// AS/400's BALTN and BTF and leaves 2-F unnamed: it is basic.  Every
/// other form -- an unassigned byte, an extender the figure leaves blank, an AS/400 addition --
/// is trapped.
fn s38_operation(i: &Insn) -> S38Operation {
    use S38Operation::*;
    match (i.op(), i.lo1()) {
        (0x00 | 0x40 | 0xFF, _) => Invalid,
        (0x0D, 0xE | 0xF) => Basic,
        (0xE8 | 0xF9 | 0xFA, _) => Basic,
        (0x9F, _) => Basic,
        (0xAE | 0xCE, 0x7 | 0xA..=0xF) | (0xBE, 0x8) => Trapped,
        _ => match i.name() {
            Some(n) if n.status == Status::Documented => Basic,
            _ => Trapped,
        },
    }
}

/// [`s38_operation`] for every operation code and extender, by `op << 4 | extender`.  The
/// treatment depends on nothing else in the instruction (the test
/// `s38_operation_is_the_opcode_and_extenders`, and the check in
/// [`SysImpi::execute_insn`]), and working it out decodes the instruction again and names it:
/// done on every step, that was an eighth of an IPL's processor time.  The processor holds the
/// table from when it is set to follow the System/38 ([`Cpu::set_arch`]).
pub(crate) struct S38Operations(Box<[S38Operation; 4096]>);

impl S38Operations {
    pub(crate) fn new() -> Self {
        let mut t = Box::new([S38Operation::Basic; 4096]);
        for (k, e) in t.iter_mut().enumerate() {
            let (op, extender) = ((k >> 4) as u8, (k & 0xF) as u8);
            *e = s38_operation(&Insn { addr: 0, raw: [op, extender, 0, 0, 0, 0], len: ilen(op) as u8 });
        }
        S38Operations(t)
    }

    fn of(&self, op: u8, extender: u8) -> S38Operation {
        self.0[usize::from(op) << 4 | usize::from(extender & 0xF)]
    }
}

/// The text the processor stops with (`Fault::NotImpl`) on bytes no family decodes: the extended
/// opcode and its extender, or the opcode.  `arch` decides only DIAG's: the System/38 manual
/// defines it, the AS/400's effect (its EMSMC) is not established.
pub(crate) fn unassigned_text(i: &Insn, arch: Arch) -> String {
    let (op, e) = (i.op(), i.lo1());
    if (op, e) == (0x6D, 0x7) {
        return match arch {
            Arch::S38 => "6D e7 DIAG (SC21-9037-03 p.10-167; not modelled)".to_string(),
            Arch::As400 => "6D e7 DIAG, the AS/400's EMSMC (a processor-assist form whose effect is not established)".to_string(),
        };
    }
    if matches!((op, e), (0x0D, 0xE | 0xF) | (0x6D, 0xC) | (0xBE, 0xD)) {
        // the interrupt-assist, machine-check and exception-handler forms: named, but what they
        // do to the processor's state is not established, so none of it is guessed at.  SETEH
        // takes the processor's path for an extender it does not define, as 5A e7-eF do: the
        // implicit SVL with index BE (as the delegated AE/CE forms), which is not taken here.
        let mn = i.name().map_or("?", |n| n.mnemonic);
        let why = if op == 0xBE { "an implicit SVL with index BE, not taken" } else { "a processor-assist form whose effect is not established" };
        return format!("{op:02X} e{e:X} {mn} ({why})");
    }
    match op {
        0x0E if matches!(e, 0x7 | 0xB) => format!("0E e{e:X} (float one-register group: SPSFR 7, SETTM B)"),
        0xA1 => format!("A1 {:X}{e:X}", i.hi1()),
        // an extended opcode whose extender no family takes
        _ if i.def().extended => format!("{op:02X} e{e:X}"),
        _ => format!("opcode {op:02X}"),
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// Execute the instruction in `x` (its first byte `op`), decoded here: the tests' entry.
    /// The processor's step decodes once and calls [`Self::execute_insn`].
    #[cfg(test)]
    pub(crate) fn execute(&mut self, op: u8, x: &[u8]) -> R<()> {
        debug_assert_eq!(op, x[0]);
        let insn = Instruction::decode(x, self.ipc).expect("a whole instruction");
        self.execute_insn(&insn)
    }

    /// Execute a decoded instruction: the family's executor for a typed form; bytes no family
    /// decodes stop the run as not implemented.
    pub(crate) fn execute_insn(&mut self, i: &Instruction) -> R<()> {
        debug_assert_eq!(self.cpu.s38_operations.is_some(), self.cpu.arch == Arch::S38, "the architecture is set by Cpu::set_arch");
        if let Some(operations) = &self.cpu.s38_operations {
            let operation = operations.of(i.insn.op(), i.insn.lo1());
            debug_assert_eq!(operation, s38_operation(&i.insn), "the table and the rule differ on {:02X?}", i.insn.raw);
            match operation {
                S38Operation::Basic => {}
                S38Operation::Invalid => {
                    return prog(OPERATION, format!("operation: opcode {:02X} is reserved", i.insn.op()));
                }
                S38Operation::Trapped => return self.implicit_svl(&i.insn),
            }
        }
        match i.op {
            Op::Branch(b) => self.exec_branch(b),
            Op::Pointer(p) => self.exec_pointer(p),
            Op::Busio(b) => self.exec_busio(b),
            Op::Clock(c) => self.exec_clock(c),
            Op::Hold(h) => self.exec_hold(h),
            Op::Queue(q) => self.exec_queue(q),
            Op::Linkage(l) => self.exec_linkage(l),
            Op::Binary(b) => self.exec_binary(b),
            Op::Character(c) => self.exec_character(c),
            Op::Decimal(d) => self.exec_decimal(d),
            Op::Float(f) => self.exec_float(f),
            Op::Translate(t) => {
                let done = self.exec_translate(t);
                // what can take a page off its chain or change its entry purges the cache
                // (the address forms, the page-present test and the compare facility change
                // neither).  Not on the S/38: its translation instructions change the tables
                // only by stores, and each store is compared with what the cache's walks read
                // (`tlb_stored`), so one that changes none of it -- EPDE setting the purge
                // indicator, RRCRR resetting a reference bit, HVVA pinning -- keeps the cache
                use crate::decode::translate::Translate::*;
                let s38 = self.cpu.arch == crate::address::Arch::S38;
                if !s38 && !matches!(t, Lpdear { .. } | Lpdea { .. } | Lhtea { .. } | PagePresent { .. } | RealAddress { .. } | Sacm { .. } | Racm) {
                    self.cpu.tlb.flush(super::tlb::Flush::Instruction);
                }
                done
            }
            Op::Unassigned => self.exec_unassigned(&i.insn),
        }
    }

    /// A trapped operation on the System/38: the implicit SVL with the operation code as its
    /// index (SC21-9037-03 p.6-7), loading what p.6-8's table gives the instruction's length:
    /// byte register E <- byte 1 (whose low digit is the extender of an extended operation
    /// code); a 4-byte instruction B1 <- the address bytes 2-3 form; a 6-byte instruction B1
    /// and B2 <- the addresses bytes 2-3 and 4-5 form.  Nothing is fetched: the SVL routine
    /// simulates the instruction.
    fn implicit_svl(&mut self, i: &Insn) -> R<()> {
        let r = i.raw;
        let at = |s: &Self, k: usize| s.ea_of(Storage::from_bytes(r[k], r[k + 1]));
        let operands = match ilen(r[0]) {
            2 => SvlOperands { b1: None, b2: None, ibyte: Some(Imm8::new(r[1])) },
            4 => SvlOperands { b1: Some(at(self, 2)), b2: None, ibyte: Some(Imm8::new(r[1])) },
            _ => SvlOperands { b1: Some(at(self, 2)), b2: Some(at(self, 4)), ibyte: Some(Imm8::new(r[1])) },
        };
        self.svl(r[0], operands, 0)
    }

    /// Bytes no family decodes: not implemented, the run stops ([`unassigned_text`] names
    /// them).
    fn exec_unassigned(&mut self, i: &Insn) -> R<()> {
        // the 80 and 71 extenders no family takes read their operand before they stop on the
        // extender, so a page fault comes first
        match i.op() {
            0x80 => {
                let ad = self.ea_of(Storage::from_bytes(i.raw[2], i.raw[3]));
                self.u16_(ad)?;
            }
            0x71 => {
                let ad = self.ea_of(Storage::from_bytes(i.raw[2], i.raw[3]));
                self.u8_(ad)?;
            }
            _ => {}
        }
        Err(Fault::NotImpl(unassigned_text(i, self.cpu.arch)))
    }
}

#[cfg(test)]
mod pd_status_tests {
    use super::super::{real, NoBus, M48, VR};
    use super::*;
    use crate::address::{Frame, VirtualAddress};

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

    /// An SRQ at V=R 0x6000 whose one SRM sits at the start of page B0012E000200 (frame 0x2A),
    /// linked by its virtual address, while the emulator still remembers the frame's earlier V=R
    /// name for that real address; another SRM (V=R 0x7000) is enqueued last.
    fn srq_with_a_stale_vr_name() -> SysImpi<NoBus> {
        let (fr, page) = (0x2Au64, 0xB001_2E00_0200u64);
        let mut c = sys(0);
        let e = (PD + 32 * fr) as usize;
        c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
        c.cpu.mem.bytes[e + 0x0D] = 0x80; // mapped: valid, as VLIC's 'OPDESI ..,80' after a page-in
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((fr << 9) as u32).to_be_bytes()[1..]);
        assert_eq!(c.xlate(VirtualAddress::new(page), 1).unwrap(), real(fr << 9));
        let q = 0x6000usize;
        c.cpu.mem.bytes[q] = 0x08;
        c.cpu.mem.bytes[q + 0xA..q + 0x10].copy_from_slice(&page.to_be_bytes()[2..]);
        c.cpu.msg_va.insert(fr << 9, VR | (fr << 9));
        c.enq_msg(real(0x6000), real(0x7000), 0).unwrap();
        c
    }

    #[test]
    fn a_peek_reads_a_mapped_page_and_leaves_its_reference_bit_alone() {
        use crate::address::{RealAddress, VirtualAddress};
        let (fr, page) = (0x2Au64, 0xB001_2E00_0200u64);
        let mut c = sys(0);
        let e = (PD + 32 * fr) as usize;
        c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
        c.cpu.mem.bytes[e + 0x0D] = 0x80; // mapped: valid, as VLIC's 'OPDESI ..,80' after a page-in
        let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
        c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((fr << 9) as u32).to_be_bytes()[1..]);
        c.cpu.mem.bytes[(fr << 9) as usize + 0x10..(fr << 9) as usize + 0x13].copy_from_slice(&[1, 2, 3]);
        let va = VirtualAddress::new(page + 0x10);
        assert_eq!(c.cpu.translate(va), Some(RealAddress::new((fr << 9) as u32 + 0x10)));
        assert_eq!(c.cpu.peek(va, 3), Some(vec![1, 2, 3]));
        assert!(!c.take_ref(Frame::new(fr as u32)), "a peek does not reference the frame");
        c.xlate(va, 1).unwrap();
        assert!(c.take_ref(Frame::new(fr as u32)), "a translation by the processor does");
        assert_eq!(c.cpu.translate(VirtualAddress::new(page + 0x200)), None, "the next page is not in store");
    }

    #[test]
    fn a_view_walks_a_queue_as_the_processor_does_and_names_nothing() {
        use crate::address::RealAddress;
        use crate::system::view::List;
        let mut c = srq_with_a_stale_vr_name();
        let names = c.cpu.msg_va.clone();
        let viewed = c.cpu.queue_elements(RealAddress::new(0x6000), List::Messages).unwrap();
        assert_eq!(c.cpu.msg_va, names, "the view remembers no names");
        let walked = c.lst(RealAddress::new(0x6000), crate::system::view::List::Messages).unwrap();
        assert_eq!(viewed, walked);
    }

    #[test]
    fn an_enqueue_keeps_the_virtual_link_it_walked() {
        let c = srq_with_a_stale_vr_name();
        assert_eq!(c.ra6(real(0x6000 + 0xA)) & M48, 0xB001_2E00_0200, "the head link stays virtual");
    }

    /// A TDE's remembered VA is used only while it still names the frame; a stale one (the
    /// frame reused) gives V=R, as msg_va_of.
    #[test]
    fn a_stale_tde_va_is_not_used() {
        let mut c = sys(0);
        let t = 0x40000u64;
        c.cpu.tde_va.insert(t, 0xB0020E000200);
        assert_eq!(c.tde_va_of(real(t)), VirtualAddress::vr(real(t)), "the dead VA does not translate");
    }

    /// Bytes no family decodes stop with these texts; 80 and 71 read their operand first, so a
    /// page fault comes before.
    #[test]
    fn unassigned_bytes_stop_with_their_texts() {
        let cases: [(&[u8], &str); 18] = [
            (&[0x83, 0x1F, 0x00, 0x10], "83 eF"),
            (&[0x0E, 0x17], "0E e7 (float one-register group: SPSFR 7, SETTM B)"),
            (&[0x5A, 0x1F, 0x00, 0x10], "5A eF"),
            (&[0x51, 0x10, 0x00, 0x10], "51 e0"),
            (&[0x91, 0x11, 0x00, 0x10], "91 e1"),
            (&[0x79, 0x13, 0x00, 0x10], "79 e3"),
            (&[0xCE, 0x15, 0x00, 0x10, 0x00, 0x20], "CE e5"),
            (&[0x0E, 0x1B], "0E eB (float one-register group: SPSFR 7, SETTM B)"),
            (&[0x0E, 0x19], "0E e9"),
            (&[0x80, 0x1B, 0x00, 0x10], "80 eB"),
            (&[0x71, 0x13, 0x00, 0x10], "71 e3"),
            (&[0xA1, 0x13, 0x00, 0x10, 0x00, 0x20], "A1 13"),
            (&[0x6D, 0x17, 0x00, 0x10], "6D e7 DIAG, the AS/400's EMSMC (a processor-assist form whose effect is not established)"),
            (&[0x00, 0x00], "opcode 00"),
            (&[0x41, 0x11, 0x00, 0x10], "opcode 41"),
            (&[0xAE, 0x15, 0x00, 0x10, 0x00, 0x20], "AE e5"),
            (&[0xEE, 0x11, 0x00, 0x10, 0x00, 0x20], "opcode EE"),
            (&[0xFF, 0x11, 0x00, 0x10, 0x00, 0x20], "opcode FF"),
        ];
        for (b, want) in cases {
            let mut c = sys(0);
            match c.execute(b[0], b) {
                Err(Fault::NotImpl(t)) => assert_eq!(t, want, "{b:02X?}"),
                Err(Fault::Prog(a)) => panic!("{b:02X?}: program exception {a}"),
                r => panic!("{b:02X?}: {}", if r.is_ok() { "executed" } else { "stopped otherwise" }),
            }
        }
        // the operand of 80 / 71 on a page not in store: the page fault, not the NotImpl
        for b in [[0x80u8, 0x1B, 0x20, 0x00], [0x71, 0x13, 0x20, 0x00]] {
            let mut c = sys(0);
            c.cpu.b[2] = 0xB000_0000_0000;
            assert!(matches!(c.execute(b[0], &b), Err(Fault::Prog(_))), "{b:02X?}");
        }
    }

    /// EE 02 trace hooks pass as no-ops in the hook-id classes the licensed internal code uses:
    /// V3R2's 4nnn/Cnnn routine entry/exit and V2R2's 7FFF/FFFF; a class no release uses still
    /// stops the run.
    #[test]
    fn ee_02_hooks_pass_in_their_known_classes_only() {
        for hook in [[0x4Fu8, 0x12], [0xC3, 0x66], [0x7F, 0xFF], [0xFF, 0xFF]] {
            let b = [0xEE, 0x02, hook[0], hook[1], 0x00, 0x00];
            let mut c = sys(0);
            assert!(c.execute(0xEE, &b).is_ok(), "{b:02X?}");
        }
        for b in [[0xEEu8, 0x02, 0x50, 0x00, 0x00, 0x00], [0xEE, 0x02, 0x7F, 0xFF, 0x00, 0x01]] {
            let mut c = sys(0);
            assert!(matches!(c.execute(0xEE, &b), Err(Fault::NotImpl(t)) if t == "opcode EE"), "{b:02X?}");
        }
    }
}

#[cfg(test)]
mod observer_tests {
    use super::super::observe::{Flow, Observer, Resume, StopReason, Store, Tag, Trapped, View};
    use super::super::Halt;
    use super::super::{real, BusIo, NoBus, StoreBy};
    use super::*;
    use crate::address::{Frame, RealAddress, VirtualAddress};

    /// What an observer that watches stores is told.
    #[derive(Default)]
    struct Recorder {
        stores: Vec<(RealAddress, Vec<u8>, Vec<u8>, StoreBy)>,
        tags: Vec<Tag>,
    }

    impl Observer for Recorder {
        fn watches_stores(&self) -> bool {
            true
        }
        fn store(&mut self, _view: &View<'_>, s: &Store<'_>) {
            self.stores.push((s.at, s.old.unwrap_or_default().to_vec(), s.new.to_vec(), s.by));
        }
        fn tag(&mut self, _view: &View<'_>, t: &Tag) {
            self.tags.push(*t);
        }
    }

    /// Writes a byte when the run pauses, and answers `resume`.
    struct Poker {
        resume: Resume,
        seen: Vec<StoreBy>,
    }

    impl Observer for Poker {
        fn store(&mut self, _view: &View<'_>, s: &Store<'_>) {
            self.seen.push(s.by);
        }
        fn trapped(&mut self, machine: &mut Trapped<'_>) -> Resume {
            assert!(machine.write(RealAddress::new(0x4_0001), None, b"Z"));
            assert_eq!(machine.cpu.mem.bytes[0x4_0001], b'Z', "visible at once");
            self.resume
        }
    }

    #[test]
    fn a_write_made_in_a_pause_is_stored_by_the_processor() {
        let poker = Poker { resume: Resume::Run, seen: Vec::new() };
        let mut c = SysImpi::from_image_observed(vec![0u8; 1 << 20], crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus, poker);
        assert!(!c.changed(Frame::new(0x4_0000 >> 9)));
        assert_eq!(c.observed(Flow::Trap, false).unwrap(), Resume::Run);
        assert_eq!(c.cpu.mem.bytes[0x4_0001], b'Z');
        assert_eq!(c.observer.seen, [StoreBy::Observer { va: None }]);
        assert!(c.changed(Frame::new(0x4_0000 >> 9)), "the frame is changed, as by any store");
        c.observer.resume = Resume::Quit;
        assert!(matches!(c.observed(Flow::Trap, false), Err(Fault::Halt(Halt::Observed(StopReason::Quit)))));
    }

    #[test]
    fn every_store_and_tag_reaches_the_observer() {
        let mut c = SysImpi::from_image_observed(vec![0u8; 1 << 20], crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus, Recorder::default());
        let at = 0x4_0000u64;
        c.cpu.mem.bytes[at as usize..at as usize + 4].copy_from_slice(b"WXYZ");
        let vr = |r: u64| VirtualAddress::vr(real(r));
        c.wr(vr(at), b"AB").unwrap();
        c.put_noted(real(at + 2), b"C");
        c.move_bytes(vr(at + 0x10), vr(at), 4).unwrap();
        BusIo::dma(&mut c, crate::system::real(at + 0x20), b"D");
        c.set_tag(real(at), true);
        let s = &c.observer.stores;
        assert_eq!(s.len(), 4, "{s:?}");
        assert_eq!((s[0].0, &s[0].1[..], &s[0].2[..]), (RealAddress::new(0x4_0000), &b"WX"[..], &b"AB"[..]));
        assert!(matches!(s[0].3, StoreBy::Instruction { from: None, .. }));
        assert_eq!((&s[1].2[..], s[1].3), (&b"C"[..], StoreBy::Processor));
        assert_eq!(&s[2].2[..], b"ABCZ");
        assert!(matches!(s[2].3, StoreBy::Instruction { from: Some(_), .. }), "a move names its source");
        assert_eq!((&s[3].2[..], s[3].3), (&b"D"[..], StoreBy::Dma));
        assert_eq!(c.observer.tags, [Tag { at: RealAddress::new(0x4_0000), on: true }]);
    }
}

#[cfg(test)]
mod processor_assist_tests {
    use super::super::{real, Halt, MachineCheckMode, NoBus, VR};
    use super::*;

    const CODE: usize = 0x1000;

    /// A 1 MB V=R store holding `code` at 0x1000, B0 the segment, base registers 1-F at
    /// distinct addresses in patterned storage, a (zeroed) current task at 0x3000, CC 2.
    fn sys(code: &[u8]) -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[CODE..CODE + code.len()].copy_from_slice(code);
        m[0x8000..0x8100].iter_mut().enumerate().for_each(|(k, b)| *b = k as u8);
        let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x80000, 0x100, 0x90000), NoBus);
        c.cpu.b[0] = VR;
        for (k, b) in c.cpu.b.iter_mut().enumerate().skip(1) {
            *b = VR | 0x8000 | (k as u64) << 4;
        }
        c.cpu.iar = CODE as u16;
        c.cpu.cur = crate::system::test_tde(0x3000);
        c.cpu.cc = crate::decode::types::Cc::new(2);
        c
    }

    /// The forms whose effect is not established, by the name the disassembler gives them.
    const FORMS: [(&str, &[u8]); 6] = [
        ("EIAS", &[0x0D, 0x0E]),
        ("DIAS", &[0x0D, 0x0F]),
        ("DIAG", &[0x6D, 0x07, 0x00, 0x00]),
        ("INJMCK", &[0x6D, 0x4C, 0x30, 0x20]),
        ("INJMCK", &[0x6D, 0x0C, 0x20, 0x10]),
        ("SETEH", &[0xBE, 0x0D, 0x20, 0x10, 0x30, 0x20]),
    ];

    /// Each stops the run before it executes, naming itself and its extender: the IAR stays on
    /// it, and the registers, the CC, the dispatcher, the machine-check mode, the task and main
    /// storage are as they were.
    #[test]
    fn the_unestablished_processor_assist_forms_stop_before_they_execute() {
        for (mn, code) in FORMS {
            let mut c = sys(code);
            let (b, mem) = (c.cpu.b, c.cpu.mem.bytes.clone());
            let r = c.run_to(1);
            let Err(Halt::Unknown { insn, what, .. }) = r else { panic!("{mn}: not an UNIMPLEMENTED stop: {r:?}") };
            assert_eq!(insn.addr & 0xFFFF_FFFF, CODE as u64, "{mn}");
            assert_eq!(&insn.raw[..code.len()], code, "{mn}");
            let why = if mn == "SETEH" { "an implicit SVL with index BE, not taken" } else { "a processor-assist form whose effect is not established" };
            let named = if mn == "DIAG" { "DIAG, the AS/400's EMSMC" } else { mn };
            let want = format!("{:02X} e{:X} {named} ({why})", code[0], code[1] & 15);
            assert_eq!(what, want);
            assert_eq!(c.cpu.iar, CODE as u16, "{mn}: the IAR stays on the instruction");
            assert_eq!(c.cpu.b, b, "{mn}: the registers");
            assert_eq!(c.cpu.cc.bits(), 2, "{mn}: the CC");
            assert!(c.cpu.disp_enabled, "{mn}: the dispatcher");
            assert_eq!(c.cpu.machine_check, MachineCheckMode::Normal, "{mn}: the machine-check mode");
            assert_eq!(c.cpu.cur.map(|t| t.address()), Some(real(0x3000)), "{mn}: the task");
            assert!(c.cpu.mem.bytes == mem, "{mn}: main storage");
        }
    }

    /// The stop does not depend on the operands: with every base register past main storage
    /// (an operand would fault) the run still stops on the form, and the high nibble of byte 1
    /// does not change that.
    #[test]
    fn the_stop_comes_before_any_operand_is_used() {
        for (mn, code) in FORMS {
            for hi in [0u8, 0x5, 0xF] {
                let mut b = code.to_vec();
                b[1] = (hi << 4) | (b[1] & 15);
                let mut c = sys(&b);
                c.cpu.b[1..16].fill(VR | 0x7FF_F000);
                let r = c.run_to(1);
                assert!(matches!(&r, Err(Halt::Unknown { what, .. }) if what.contains(mn)), "{mn} {b:02X?}: {r:?}");
            }
        }
    }

    /// On the System/38 DIAG is the manual's (SC21-9037-03 p.10-167): the stop names it there and
    /// does not call its effect unestablished; it still stops before its operand is used.
    #[test]
    fn diag_on_the_system_38_stops_as_the_manuals_form() {
        let code = [0x6D, 0x07, 0x20, 0x10];
        let mut c = sys(&code);
        c.set_arch(Arch::S38);
        c.cpu.b[1..16].fill(VR | 0x7FF_F000);
        let r = c.execute(code[0], &code);
        let Err(Fault::NotImpl(what)) = r else { panic!("not a not-implemented stop: {r:?}") };
        assert_eq!(what, "6D e7 DIAG (SC21-9037-03 p.10-167; not modelled)");
    }

    /// The neighbouring extenders of the shared opcodes still execute: 0D eD, 6D e8, 6D eD,
    /// BE eC, BE eE.
    #[test]
    fn the_neighbouring_extenders_still_execute() {
        for code in [
            &[0x0D, 0x2D][..],
            &[0x6D, 0x08, 0x00, 0x00],
            &[0x6D, 0x2D, 0x20, 0x00],
            &[0xBE, 0x0C, 0xCB, 0x00, 0x20, 0x08],
            &[0xBE, 0x0E, 0x20, 0x00, 0x30, 0x10],
        ] {
            let mut c = sys(code);
            c.cpu.iar = (CODE + code.len()) as u16;
            c.cpu.ilc = code.len() as u8;
            let r = c.execute(code[0], code);
            assert!(!matches!(r, Err(Fault::NotImpl(_))), "{code:02X?}: {r:?}");
        }
    }
}

#[cfg(test)]
mod s38_operation_tests {
    use super::*;

    /// The table's premise: every byte 1, with several operand bytes and fetch addresses, is
    /// treated as its operation code and extender alone are.
    #[test]
    fn s38_operation_is_the_opcode_and_extenders() {
        let tails: [[u8; 4]; 5] = [[0; 4], [0xFF; 4], [0x12, 0x34, 0x56, 0x78], [0x80, 0x01, 0xF0, 0x0F], [0x5A, 0xA5, 0x3C, 0xC3]];
        let table = S38Operations::new();
        for b0 in 0..=255u8 {
            for b1 in 0..=255u8 {
                for (n, t) in tails.iter().enumerate() {
                    let addr = [0, 0x1000, 0x7FFF_FFFE, 0xFFFF_FFFF_FE00, 0x2A][n];
                    let i = Insn { addr, raw: [b0, b1, t[0], t[1], t[2], t[3]], len: ilen(b0) as u8 };
                    assert_eq!(table.of(b0, b1 & 0xF), s38_operation(&i), "{b0:02X} {b1:02X} {t:02X?} at {addr:X}");
                }
            }
        }
    }
}
