//! The forms the processor hands to their implicit SVL (SC21-9037 appendix B, p.6-7): the
//! machine's entry for the form traps to the SVL table entry indexed by the opcode, and the
//! routine there does the work.  This crate computes these forms itself by default; each one
//! named in [`Delegated`] can instead take its implicit SVL, form by form
//! ([`SysImpi::route_implicit_svl`], the chassis's `[debug] implicit_svl`, whose default
//! routes CVSFPD and CVLFPD, whose routine gives a zero result the source's sign, and CSFMF2
//! and CLFMF2, whose routine's power differs from SC21-9037's rules, which this crate follows).

use super::linkage::SvlOperands;
use super::observe::Observer;
use super::{Bus, SysImpi, R};
use crate::address::VirtualAddress;
use crate::decode::types::Imm8;

/// A delegated form this crate also computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Delegated {
    /// AE eA, short float to packed decimal.
    Cvsfpd,
    /// AE eB, packed decimal to short float.
    Cvpdsf,
    /// CE eA, long float to packed decimal.
    Cvlfpd,
    /// CE eB, packed decimal to long float.
    Cvpdlf,
    /// AE eF, short float power (and every other MF2 function code, which takes its implicit
    /// SVL routed or not).
    Csfmf2,
    /// CE eF, long float power (and every other MF2 function code).
    Clfmf2,
}

impl Delegated {
    /// Every form, in the order of their names.
    pub const ALL: [Delegated; 6] = [Delegated::Clfmf2, Delegated::Csfmf2, Delegated::Cvlfpd, Delegated::Cvpdlf, Delegated::Cvpdsf, Delegated::Cvsfpd];

    /// The mnemonic the chassis names the form by.
    pub const fn name(self) -> &'static str {
        match self {
            Delegated::Cvsfpd => "CVSFPD",
            Delegated::Cvpdsf => "CVPDSF",
            Delegated::Cvlfpd => "CVLFPD",
            Delegated::Cvpdlf => "CVPDLF",
            Delegated::Csfmf2 => "CSFMF2",
            Delegated::Clfmf2 => "CLFMF2",
        }
    }

    /// The form of mnemonic `name`.
    pub fn named(name: &str) -> Option<Delegated> {
        Delegated::ALL.into_iter().find(|d| d.name() == name)
    }

    /// The opcode, which is the SVL table index, and the extender: byte 1's low digit.
    pub const fn encoding(self) -> (u8, u8) {
        match self {
            Delegated::Cvsfpd => (0xAE, 0xA),
            Delegated::Cvpdsf => (0xAE, 0xB),
            Delegated::Cvlfpd => (0xCE, 0xA),
            Delegated::Cvpdlf => (0xCE, 0xB),
            Delegated::Csfmf2 => (0xAE, 0xF),
            Delegated::Clfmf2 => (0xCE, 0xF),
        }
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// The delegated forms that take their implicit SVL; empty (every form computed) by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DelegatedForms(u32);

impl DelegatedForms {
    /// The set of `forms`.
    pub fn of(forms: &[Delegated]) -> DelegatedForms {
        DelegatedForms(forms.iter().fold(0, |m, d| m | d.bit()))
    }

    /// Whether `form` takes its implicit SVL.
    pub const fn routes(self, form: Delegated) -> bool {
        self.0 & form.bit() != 0
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// From here on, the delegated `forms` take their implicit SVL and every other delegated
    /// form is computed.
    pub fn route_implicit_svl(&mut self, forms: DelegatedForms) {
        self.delegated = forms;
    }

    /// The delegated forms that take their implicit SVL.
    pub fn routed_implicit_svl(&self) -> DelegatedForms {
        self.delegated
    }

    /// The implicit SVL of `form`, when it is routed: SVL index = the opcode, B1/B2 <- the
    /// operand addresses `a1`/`a2`, r(E) <- the I-byte (`high`, byte 1's high digit, and the
    /// extender), before any operand is read; the routine returns with SVX past the
    /// instruction.  False when the form is computed here.
    pub(crate) fn delegate(&mut self, form: Delegated, high: u8, a1: VirtualAddress, a2: VirtualAddress) -> R<bool> {
        if !self.delegated.routes(form) {
            return Ok(false);
        }
        let (opcode, ext) = form.encoding();
        self.svl(opcode, SvlOperands::implicit(a1, a2, Imm8::new((high << 4) | ext)), 0)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{real, NoBus, VR};
    use super::*;
    use crate::decode::types::{ByteReg, Cc, Reg};

    /// A 1 MB store with its PD at real 0x10000 and B0 = V=R 0; a task with one available CRE
    /// (0x41000) on its list, the SVL table at 0x50000 with entries AE and CE (all sixteen base
    /// registers saved, execute flag on) entering offsets 0x0300 and 0x0400 of the table's
    /// segment, and the ACQ at 0x42000.  The task's rounding mode (TDE +A0) is to nearest.
    fn sys() -> SysImpi<NoBus> {
        let mut m = vec![0u8; 1 << 20];
        m[0x1A..0x20].copy_from_slice(&0x10000u64.to_be_bytes()[2..]);
        let mut c = SysImpi::from_image(m, crate::system::test_hlic(0x9000, 0x100, 0xA000), NoBus);
        c.cpu.b[0] = VR;
        let (t, cre, tab) = (0x40000u64, 0x41000u64, 0x50000usize);
        c.cpu.cur = crate::system::test_tde(t);
        c.cpu.mem.bytes[t as usize + 0xC] = 0x08; // a CRE list
        c.cpu.mem.bytes[t as usize + 0xA0] = 0x60; // the task rounds to nearest
        c.rw6(real(t + 0xE), VR | cre).unwrap();
        c.rw6(real(0x62), VR | tab as u64).unwrap();
        c.rw6(real(0x6A), VR | 0x42000).unwrap();
        c.cpu.mem.bytes[tab + 4 * 0xAE..tab + 4 * 0xAE + 4].copy_from_slice(&[0x0F, 0x20, 0x03, 0x00]);
        c.cpu.mem.bytes[tab + 4 * 0xCE..tab + 4 * 0xCE + 4].copy_from_slice(&[0x0F, 0x20, 0x04, 0x00]);
        c
    }

    /// Each form with byte 1's high digit 5, operand 1 at 050(B4), operand 2 at 060(B4).
    fn insn(form: Delegated) -> [u8; 6] {
        let (opcode, ext) = form.encoding();
        [opcode, 0x50 | ext, 0x40, 0x50, 0x40, 0x60]
    }

    /// The six forms by their chassis names, and no other name.
    #[test]
    fn each_form_is_named_by_its_mnemonic() {
        let names: Vec<_> = Delegated::ALL.iter().map(|d| d.name()).collect();
        assert_eq!(names, ["CLFMF2", "CSFMF2", "CVLFPD", "CVPDLF", "CVPDSF", "CVSFPD"]);
        assert_eq!(Delegated::named("CLFMF1"), None, "MF1's computed codes are not routable");
        assert!(Delegated::ALL.iter().all(|&d| Delegated::named(d.name()) == Some(d)));
        assert_eq!(Delegated::named("CVSLF"), None, "computed by the processor itself");
        assert_eq!(Delegated::named("cvpdlf"), None, "the mnemonic as written");
        assert_eq!(DelegatedForms::default(), DelegatedForms::of(&[]));
        let set = DelegatedForms::of(&[Delegated::Cvpdsf, Delegated::Cvlfpd]);
        let routed: Vec<_> = Delegated::ALL.into_iter().filter(|&d| set.routes(d)).collect();
        assert_eq!(routed, [Delegated::Cvlfpd, Delegated::Cvpdsf]);
    }

    /// By default every form is computed, the SVL table armed or not: CVPDLF 12345C (R(F) = 05
    /// 02) is 123.45, CVPDSF the same in single, CVLFPD / CVSFPD of 2.5 into 3 digits 002F.
    #[test]
    fn by_default_each_form_is_computed() {
        let mut c = sys();
        assert_eq!(c.routed_implicit_svl(), DelegatedForms::default());
        c.cpu.b[4] = VR | 0x20000;
        let at = |c: &SysImpi<NoBus>, a: usize, n: usize| c.cpu.mem.bytes[0x20000 + a..0x20000 + a + n].to_vec();
        c.cpu.mem.bytes[0x20060..0x20063].copy_from_slice(&[0x12, 0x34, 0x5C]);
        c.set_r(Reg::new(15), 0x0502);
        c.execute(0xCE, &insn(Delegated::Cvpdlf)).unwrap();
        assert_eq!(at(&c, 0x50, 8), 123.45f64.to_bits().to_be_bytes());
        c.execute(0xAE, &insn(Delegated::Cvpdsf)).unwrap();
        assert_eq!(at(&c, 0x50, 4), 123.45f32.to_bits().to_be_bytes());
        c.set_r(Reg::new(15), 0x0300);
        c.cpu.mem.bytes[0x20060..0x20068].copy_from_slice(&2.5f64.to_bits().to_be_bytes());
        c.execute(0xCE, &[0xCE, 0x0A, 0x40, 0x50, 0x40, 0x60]).unwrap();
        assert_eq!(at(&c, 0x50, 2), [0x00, 0x2F], "CVLFPD");
        c.cpu.mem.bytes[0x20060..0x20064].copy_from_slice(&2.5f32.to_bits().to_be_bytes());
        c.execute(0xAE, &[0xAE, 0x0A, 0x40, 0x50, 0x40, 0x60]).unwrap();
        assert_eq!(at(&c, 0x50, 2), [0x00, 0x2F], "CVSFPD");
        assert_eq!(c.cpu.iar, 0, "no SVL");
    }

    /// A routed form is its implicit SVL: entry AE (short) or CE (long), B1/B2 the operand
    /// addresses, r(E) the I-byte (5 and the extender), B(E) the CRE with the caller's IAR
    /// (past the instruction) and R(F) saved in it, no operand read (operand 2 is outside
    /// storage) and nothing stored; SVX returns past the instruction with the registers and
    /// the CC as they were.  MF2's R(F) is 0001, power, the one MF2 code computed unrouted.
    #[test]
    fn a_routed_form_is_its_implicit_svl() {
        for form in Delegated::ALL {
            let rf = if matches!(form, Delegated::Csfmf2 | Delegated::Clfmf2) { 0x0001 } else { 0x0502 };
            let mut c = sys();
            c.route_implicit_svl(DelegatedForms::of(&[form]));
            c.cpu.b[4] = VR | 0x20000;
            c.cpu.b[5] = VR | 0xFFFF_0000; // beyond the 1 MB store
            let mut i = insn(form);
            c.cpu.mem.bytes[0x20050..0x20058].copy_from_slice(&[0xA5; 8]);
            c.set_r(Reg::new(15), rf);
            c.cpu.cc = Cc::new(1);
            c.cpu.iar = 0x0596;
            let caller = c.cpu.b;
            c.execute(i[0], &i).unwrap();
            let (opcode, ext) = form.encoding();
            let entry = if opcode == 0xAE { 0x0300 } else { 0x0400 };
            assert_eq!((c.cpu.iar, c.cpu.b[0] & 0xFFFF), (entry, entry as u64), "{form:?} entered its routine");
            assert_eq!((c.cpu.b[1], c.cpu.b[2]), (VR | 0x20050, VR | 0x20060), "{form:?} B1/B2");
            assert_eq!(c.rb(ByteReg::new(0xE)), 0x50 | ext as u64, "{form:?} r(E) = the I-byte");
            assert_eq!(c.cpu.b[0xE], VR | 0x41000, "{form:?} B(E) = the CRE");
            assert_eq!(c.cpu.mem.u16(real(0x41000 + 0xC)), 0x0596, "{form:?} the saved IAR");
            assert_eq!(c.cpu.mem.u16(real(0x41000 + 0x6C)), rf as u16, "{form:?} R(F) saved with BF");
            assert_eq!(&c.cpu.mem.bytes[0x20050..0x20058], &[0xA5; 8], "{form:?} nothing stored");
            c.execute(0x3E, &[0x3E, 0x00]).unwrap(); // the routine's SVX
            assert_eq!((c.cpu.iar, c.cpu.b, c.cpu.cc.bits()), (0x0596, caller, 1), "{form:?} back");
            // operand 2 beyond storage: read first, it would be an addressing exception
            i[4] = 0x50;
            c.execute(i[0], &i).unwrap();
            assert_eq!((c.cpu.iar, c.cpu.b[2]), (entry, VR | 0xFFFF_0060), "{form:?} no operand read");
        }
    }

    /// Routing one form leaves its pair and the other width computed: with CVPDLF routed,
    /// CVPDSF and CVLFPD still store their results.
    #[test]
    fn routing_one_form_leaves_the_others_computed() {
        let mut c = sys();
        c.route_implicit_svl(DelegatedForms::of(&[Delegated::Cvpdlf]));
        c.cpu.b[4] = VR | 0x20000;
        c.cpu.mem.bytes[0x20060..0x20063].copy_from_slice(&[0x12, 0x34, 0x5C]);
        c.set_r(Reg::new(15), 0x0502);
        c.execute(0xAE, &insn(Delegated::Cvpdsf)).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20050..0x20054], 123.45f32.to_bits().to_be_bytes());
        assert_eq!(c.cpu.iar, 0);
        c.set_r(Reg::new(15), 0x0300);
        c.cpu.mem.bytes[0x20060..0x20068].copy_from_slice(&2.5f64.to_bits().to_be_bytes());
        c.execute(0xCE, &insn(Delegated::Cvlfpd)).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20050..0x20052], [0x00, 0x2F]);
        assert_eq!(c.cpu.iar, 0);
        c.execute(0xCE, &insn(Delegated::Cvpdlf)).unwrap();
        assert_eq!(c.cpu.iar, 0x0400, "the routed one");
    }

    /// MF2 power (R(F) = 0001) is computed unless its form is routed, and routing one width
    /// leaves the other computed: 2 ** 0.5 (the exponent at 000(B6)) stores sqrt 2 in each
    /// width unrouted; with CLFMF2 routed, CLFMF2 enters entry CE with r(E) = 6F and stores
    /// nothing, while CSFMF2 still stores.
    #[test]
    fn mf2_power_is_computed_unless_routed() {
        let mf2 = |op: u8| [op, 0x6F, 0x40, 0x50, 0x40, 0x60];
        let mut c = sys();
        c.cpu.b[4] = VR | 0x20000;
        c.cpu.b[6] = VR | 0x20100;
        let long = |c: &mut SysImpi<NoBus>| {
            c.cpu.mem.bytes[0x20060..0x20068].copy_from_slice(&2.0f64.to_bits().to_be_bytes());
            c.cpu.mem.bytes[0x20100..0x20108].copy_from_slice(&0.5f64.to_bits().to_be_bytes());
            c.cpu.mem.bytes[0x20050..0x20058].copy_from_slice(&[0xA5; 8]);
        };
        let short = |c: &mut SysImpi<NoBus>| {
            c.cpu.mem.bytes[0x20060..0x20064].copy_from_slice(&2.0f32.to_bits().to_be_bytes());
            c.cpu.mem.bytes[0x20100..0x20104].copy_from_slice(&0.5f32.to_bits().to_be_bytes());
            c.cpu.mem.bytes[0x20050..0x20058].copy_from_slice(&[0xA5; 8]);
        };
        c.set_r(Reg::new(15), 0x0001);
        long(&mut c);
        c.execute(0xCE, &mf2(0xCE)).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20050..0x20058], 2.0f64.sqrt().to_bits().to_be_bytes(), "CLFMF2 computed");
        short(&mut c);
        c.execute(0xAE, &mf2(0xAE)).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20050..0x20054], (2.0f64.sqrt() as f32).to_bits().to_be_bytes(), "CSFMF2 computed");
        assert_eq!(c.cpu.iar, 0, "no SVL");
        c.route_implicit_svl(DelegatedForms::of(&[Delegated::Clfmf2]));
        short(&mut c);
        c.execute(0xAE, &mf2(0xAE)).unwrap();
        assert_eq!(c.cpu.mem.bytes[0x20050..0x20054], (2.0f64.sqrt() as f32).to_bits().to_be_bytes(), "CSFMF2 still computed");
        assert_eq!(c.cpu.iar, 0, "no SVL for CSFMF2");
        long(&mut c);
        c.execute(0xCE, &mf2(0xCE)).unwrap();
        assert_eq!(c.cpu.iar, 0x0400, "CLFMF2 entered entry CE");
        assert_eq!(c.rb(ByteReg::new(0xE)), 0x6F, "r(E) = the I-byte");
        assert_eq!(&c.cpu.mem.bytes[0x20050..0x20058], &[0xA5; 8], "nothing stored");
    }

    /// A routed form whose SVL table entry has the execute flag off is a no-operation (SC21
    /// p.6-7): nothing stored, no exception, the IAR unchanged.
    #[test]
    fn a_routed_form_with_its_entry_off_does_nothing() {
        let mut c = sys();
        c.cpu.mem.bytes[0x50000 + 4 * 0xAE + 1] = 0x00;
        c.route_implicit_svl(DelegatedForms::of(&Delegated::ALL));
        c.cpu.b[4] = VR | 0x20000;
        c.cpu.mem.bytes[0x20050..0x20058].copy_from_slice(&[0xA5; 8]);
        c.cpu.mem.bytes[0x20060..0x20063].copy_from_slice(&[0x12, 0x34, 0x5C]);
        c.set_r(Reg::new(15), 0x0502);
        c.cpu.iar = 0x0123;
        c.execute(0xAE, &insn(Delegated::Cvpdsf)).unwrap();
        assert_eq!((c.cpu.iar, &c.cpu.mem.bytes[0x20050..0x20058]), (0x0123, &[0xA5u8; 8][..]));
    }
}
