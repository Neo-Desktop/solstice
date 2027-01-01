//! Character strings on the processor: the instructions of [`Character`], SCAN, the byte-string
//! logical add and subtract only they use, CVTSC's conversion, and the byte move (`move_bytes`)
//! the other families' moves use too.

use crate::decode::types::Reg;
use crate::decode::types::ByteReg;
use super::observe::Observer;
use crate::decode::types::Cc;
use super::{check, convert, prog, real, Bus, Fault, StoreBy, SysImpi, M48, R};
use crate::address::VirtualAddress;
use crate::decode::character::Character;
use crate::decode::types::{Imm4, Mask, Storage, Target};
use solstice_host::simd::{first_difference, first_other, is_zero};

/// Which of the two byte-string logical operations (ALC adds, SLC subtracts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddSub {
    Add,
    Subtract,
}

/// Logical add / subtract on byte strings of any length (ALC/SLC): CC = 2 if a carry
/// out, + 1 if the result is not zero.
fn logic_bytes(a: &[u8], b: &[u8], op: AddSub) -> (Vec<u8>, u8) {
    let n = a.len();
    let mut out = vec![0u8; n];
    let sub = op == AddSub::Subtract;
    let mut carry = sub as u32;
    for i in (0..n).rev() {
        let y = if sub { !b[i] } else { b[i] } as u32;
        let t = a[i] as u32 + y + carry;
        out[i] = t as u8;
        carry = t >> 8;
    }
    let cc = if carry != 0 { 2 } else { 0 } + if out.iter().any(|&x| x != 0) { 1 } else { 0 };
    (out, cc)
}

/// Finds the first byte where two strings are different, the shorter extended with `pad`.
///
/// Returns `None` when they are equal.
///
/// # Parameters
/// * `a`, `b`: the strings.
/// * `pad`: the byte that the shorter string continues with.
fn first_padded_difference(a: &[u8], b: &[u8], pad: u8) -> Option<usize> {
    let common = a.len().min(b.len());
    // past the common length one of the two is empty, and the other is compared with the pad
    let rest = if a.len() > common { &a[common..] } else { &b[common..] };
    first_difference(a, b).or_else(|| first_other(rest, pad).map(|k| common + k))
}

/// Whether the signed value `v` fits in `n` bytes (1 to 16).
fn fits_signed(v: i128, n: usize) -> bool {
    if n >= 16 {
        return true;
    }
    let half = 1i128 << (8 * n - 1);
    (-half..half).contains(&v)
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    pub(crate) fn exec_character(&mut self, insn: Character) -> R<()> {
        match insn {
            // ---- storage-storage
            Character::Mvc { op1, op2, len } => {
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                self.move_bytes(a1, a2, l as u64 + 1)?;
            }
            Character::Mvnz { op1, op2 } => {
                // MVNZ (SC21 p.10-280): numeric half of op2 -> zone half of op1
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v1 = self.u8_(a1)?;
                let v2 = self.u8_(a2)?;
                self.w8(a1, (v1 & 0x0F) | ((v2 & 0x0F) << 4))?;
            }
            Character::Mvzz { op1, op2 } => {
                // MVZZ (SC21 p.10-285): zone half of the op-2 byte -> zone half of op-1; one
                // byte, CC unchanged
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v1 = self.u8_(a1)?;
                let v2 = self.u8_(a2)?;
                self.w8(a1, (v1 & 0x0F) | (v2 & 0xF0))?;
            }
            Character::Mvzn { op1, op2 } => {
                // MVZN (SC21 p.10-284.2): zone half of the op-2 byte -> numeric half of op-1
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v1 = self.u8_(a1)?;
                let v2 = self.u8_(a2)?;
                self.w8(a1, (v1 & 0xF0) | (v2 >> 4))?;
            }
            Character::Mvnn { op1, op2 } => {
                // MVNN (SC21 p.10-279)
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let v1 = self.u8_(a1)?;
                let v2 = self.u8_(a2)?;
                self.w8(a1, (v1 & 0xF0) | (v2 & 0x0F))?;
            }
            Character::Zac { op1, op2, len } => {
                // ZAC (SC21 p.10-430): op1 <- op2, signed, sign-extended; CC by sign
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (n1, n2) = (len.first(), len.second());
                let b = self.rd(a2, n2)?;
                let mut raw = 0u128;
                for &c in &b {
                    raw = raw << 8 | c as u128;
                }
                let bits = 8 * n2 as u32;
                let v: i128 = if bits < 128 && raw >> (bits - 1) & 1 == 1 {
                    raw as i128 - (1i128 << bits)
                } else {
                    raw as i128
                };
                let out = (v as u128).to_be_bytes();
                self.wr(a1, &out[16 - n1..])?;
                self.cpu.cc = Cc::new(if v == 0 {
                    0
                } else if v < 0 {
                    1
                } else {
                    2
                });
                if !fits_signed(v, n1) {
                    // significant bits lost: binary overflow, completed (SC21 p.10-430)
                    self.binary_overflow("ZAC")?;
                }
            }
            Character::Scan { controls, modifiers, mask, target } => self.scan(modifiers, mask, controls, target)?,
            Character::Clcl { op1, op2, pad } => {
                // CLCL (SC21): 8-byte descriptors
                // (u16 length-1, 6-byte address; all zero = empty), the shorter operand padded
                // with I3; CC equal/low/high at the first difference; both descriptors advanced
                // past the equal part (zeros when used up)
                let (pad, a1, a2) = (pad.value(), self.ea_of(op1), self.ea_of(op2));
                let desc = |s: &mut Self, at: VirtualAddress| -> R<(u64, VirtualAddress)> {
                    let d = s.rd(at, 8)?;
                    if d.iter().all(|&c| c == 0) {
                        return Ok((0, VirtualAddress::new(0)));
                    }
                    let n = u16::from_be_bytes([d[0], d[1]]) as u64 + 1;
                    Ok((n, VirtualAddress::new(u64::from_be_bytes([0, 0, d[2], d[3], d[4], d[5], d[6], d[7]]))))
                };
                let (n1, v1) = desc(self, a1)?;
                let (n2, v2) = desc(self, a2)?;
                // a zero-length operand (an all-zero descriptor) is not fetched: SC21 p.10-66,
                // 'the operand is assumed to be of zero length and the padding character is used
                // for the entire field' (fetching at its address 0 would fault)
                let p = if n1 == 0 { Vec::new() } else { self.rd(v1, n1 as usize)? };
                let q = if n2 == 0 { Vec::new() } else { self.rd(v2, n2 as usize)? };
                let byte = |s: &[u8], k: usize| s.get(k).copied().unwrap_or(pad);
                let (k, cc) = match first_padded_difference(&p, &q, pad) {
                    Some(k) => (k as u64, Cc::compare(byte(&p, k), byte(&q, k))),
                    None => (n1.max(n2), Cc::new(0)),
                };
                for (at, n, v) in [(a1, n1, v1), (a2, n2, v2)] {
                    if k >= n {
                        self.wr(at, &[0; 8])?;
                    } else {
                        let mut d = [0u8; 8];
                        d[..2].copy_from_slice(&((n - k - 1) as u16).to_be_bytes());
                        d[2..].copy_from_slice(&(v + k).bits().to_be_bytes()[2..]);
                        self.wr(at, &d)?;
                    }
                }
                self.cpu.cc = cc;
            }
            Character::Mvcl { op1, op2, pad } => {
                // MVCL (SC21 p.10-276): 8-byte descriptors (u16 length-1, 6-byte address), pad
                // = I3; on completion op1's descriptor is zeros, op2's advanced
                let (pad, a1, a2) = (pad.value(), self.ea_of(op1), self.ea_of(op2));
                let d1 = self.rd(a1, 8)?;
                let d2 = self.rd(a2, 8)?;
                if d1.iter().all(|&c| c == 0) {
                    return Ok(());
                }
                let n1 = u16::from_be_bytes([d1[0], d1[1]]) as u64 + 1;
                let v1 = VirtualAddress::new(u64::from_be_bytes([0, 0, d1[2], d1[3], d1[4], d1[5], d1[6], d1[7]]));
                let n2 = if d2.iter().any(|&c| c != 0) {
                    u16::from_be_bytes([d2[0], d2[1]]) as u64 + 1
                } else {
                    0
                };
                let v2 = VirtualAddress::new(u64::from_be_bytes([0, 0, d2[2], d2[3], d2[4], d2[5], d2[6], d2[7]]));
                let k = n1.min(n2);
                if k > 0 {
                    self.move_bytes(v1, v2, k)?;
                }
                if n1 > k {
                    let fill = vec![pad; (n1 - k) as usize];
                    self.wr(v1 + k, &fill)?;
                }
                self.wr(a1, &[0; 8])?;
                if n2 > k {
                    let mut d = [0u8; 8];
                    d[..2].copy_from_slice(&((n2 - k - 1) as u16).to_be_bytes());
                    d[2..].copy_from_slice(&(v2 + k).bits().to_be_bytes()[2..]);
                    self.wr(a2, &d)?;
                } else {
                    self.wr(a2, &[0; 8])?;
                }
            }
            Character::Scanr { r, byte, op1, op2 } => {
                // A9 SCANR, an AS/400 form (not in SC21's S/38 opcode map; the name is this
                // crate's): scan r(byte 1 high) + 1 bytes at op1 for the byte in r(byte 1 low);
                // found: CC 0 and r(high) <- its offset; not found: CC 1, r(high) unchanged.
                // Its semantics from the licensed internal code's use; the length is in MVCR's
                // form (n - 1).  Operand 2 is unused (000(B0)); a nonzero one stops the run as
                // not implemented.
                let (h, l) = (r, byte);
                if op2.bits() != 0 {
                    return Err(Fault::NotImpl(format!("A9 scan with operand 2 {:04X}", op2.bits())));
                }
                let a1 = self.ea_of(op1);
                let n = self.rb(h) as usize + 1;
                let c = self.rb(l) as u8;
                let v = self.rd(a1, n)?;
                match v.iter().position(|&b| b == c) {
                    Some(k) => {
                        self.set_rb(h, k as u64);
                        self.cpu.cc = Cc::new(0);
                    }
                    None => self.cpu.cc = Cc::new(1),
                }
            }
            Character::Mvcr { r, op1, op2 } => {
                // MVCR (SC21 p.10-272): length = r(byte 1 high nibble) + 1 (the +1 inferred
                // from the licensed internal code's use)
                let a1 = self.ea_of(op1);
                let a2 = self.ea_of(op2);
                let n = self.rb(r) + 1;
                self.move_bytes(a1, a2, n)?;
            }
            Character::Ac { op1, op2, len } | Character::Sc { op1, op2, len } => {
                // AC / SC, ADD / SUBTRACT CHARACTERS (SC21-9037-03, SUBTRACT CHARACTERS p.10-384): signed binary
                // operands of L1 = byte 1 high nibble + 1 and L2 = low nibble + 1 bytes, the
                // shorter sign-extended; the sum or difference to op1 (its low L1 bytes); CC = the
                // sign the result would have without overflow (0 zero, 1 negative, 2 positive).
                // A result that does not fit in L1 bytes is a binary overflow (SC21 code 20,
                // completed; `binary_overflow`).
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (l1, l2) = (len.first(), len.second());
                let signed = |b: &[u8]| -> i128 {
                    let mut v: i128 = if b[0] & 0x80 != 0 { -1 } else { 0 };
                    for &c in b {
                        v = (v << 8) | c as i128;
                    }
                    v
                };
                let a = signed(&self.rd(a1, l1)?);
                let b = signed(&self.rd(a2, l2)?);
                let r = if let Character::Ac { .. } = insn { a + b } else { a - b };
                let out: Vec<u8> = (0..l1).map(|k| (r >> (8 * (l1 - 1 - k))) as u8).collect();
                self.wr(a1, &out)?;
                self.cpu.cc = Cc::compare(r, 0);
                if !fits_signed(r, l1) {
                    let what = if let Character::Ac { .. } = insn { "AC" } else { "SC" };
                    self.binary_overflow(what)?;
                }
            }
            Character::Fillr { count, fill, op1 } => {
                // FILLR (unassigned on S/38; an AS/400 addition, its semantics from the licensed
                // internal code's use): op1[0..=RB(hi)] <- RB(lo), RB = the low byte of R.
                let a1 = self.ea_of(op1);
                let (hi, lo) = (count, fill);
                let n = self.rb(hi) as usize + 1;
                let f = self.rb(lo) as u8;
                self.wr(a1, &vec![f; n])?;
            }
            Character::Tr { op1, op2, len } => {
                // TR, TRANSLATE (SC21 p.10-422): each of the L+1 bytes of op1 replaced by
                // the function byte at op2 + the byte; CC unchanged.
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                let src = self.rd(a1, l as usize + 1)?;
                let mut out = Vec::with_capacity(src.len());
                for &c in &src {
                    out.push(self.u8_(a2 + c as u64)? as u8);
                }
                self.wr(a1, &out)?;
            }
            Character::Trt { op1, op2, len } => {
                // TRT, TRANSLATE AND TEST (SC21 p.10-424): the first nonzero function byte
                // ends it: B(B1) <- the argument byte's address, byte register F <- the function
                // byte, CC 1 (2 when it was the last byte); none: CC 0, registers unchanged.
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                let src = self.rd(a1, l as usize + 1)?;
                self.cpu.cc = Cc::new(0);
                for (k, &c) in src.iter().enumerate() {
                    let f = self.u8_(a2 + c as u64)?;
                    if f != 0 {
                        self.cpu.b[op1.base.index()] = (a1 + k as u64).into();
                        self.set_rb(ByteReg::new(0xF), f);
                        self.cpu.cc = Cc::new(if k == l as usize { 2 } else { 1 });
                        break;
                    }
                }
            }
            Character::Cc { op1, op2, len } => {
                // CC, COMPARE CHARACTERS (SC21 p.10-54.2): op1 (L1 = byte 1 high nibble + 1
                // bytes) and op2 (L2 = low nibble + 1) compared algebraically as signed binary,
                // the shorter extended with its sign bit; CC 0 equal, 1 low, 2 high.
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let (l1, l2) = (len.first(), len.second());
                let signed = |b: &[u8]| -> i128 {
                    let mut v: i128 = if b[0] & 0x80 != 0 { -1 } else { 0 };
                    for &c in b {
                        v = (v << 8) | c as i128;
                    }
                    v
                };
                let a = signed(&self.rd(a1, l1)?);
                let b = signed(&self.rd(a2, l2)?);
                self.cpu.cc = Cc::compare(a, b);
            }
            Character::Clcr { r, form, op1, op2 } => {
                // CLCR, COMPARE LOGICAL CHARACTER REGISTER: CLC with the length in the byte
                // register named by byte 1's high nibble (+1, as MVCR).  Byte 1's low nibble
                // is 0 (SC21 p.10-65); the AS/400 adds form 1.  No other value is assigned:
                // SC21 p.6-7 gives a reserved extender no defined result, so the processor
                // stops on one as on any unassigned form rather than take the S/38 form.
                if form.value() > 1 {
                    return Err(Fault::NotImpl(format!("E9 e{:X}", form.value())));
                }
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let lr = r;
                let n = self.rb(lr) as usize + 1;
                let a = self.rd(a1, n)?;
                let b = self.rd(a2, n)?;
                self.cpu.cc = Cc::compare(&a, &b);
                if form.value() == 1 && self.cpu.cc != Cc::new(0) {
                    // AS/400 form 'E9 r1' (its semantics from the licensed internal code's use;
                    // SC21's S/38 CLCR changes no register and has 0 there): at the first unequal
                    // byte k the operands' base registers are advanced by k and the length
                    // register is left n - k (n = its value before): the base registers then
                    // address the differing byte.
                    let k = first_difference(&a, &b).unwrap_or(n) as u64;
                    let (b1, b2) = (op1.base, op2.base);
                    self.cpu.b[b1.index()] = (self.cpu.b[b1.index()] + k) & M48;
                    if b2 != b1 {
                        self.cpu.b[b2.index()] = (self.cpu.b[b2.index()] + k) & M48;
                    }
                    let v = self.rb(lr).wrapping_sub(k) & 0xFF;
                    self.set_rb(lr, v);
                }
            }
            Character::Clc { op1, op2, len } => {
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                let a = self.rd(a1, l as usize + 1)?;
                let b = self.rd(a2, l as usize + 1)?;
                self.cpu.cc = Cc::compare(a, b);
            }
            Character::Nc { op1, op2, len } | Character::Oc { op1, op2, len } | Character::Xc { op1, op2, len } => {
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                let a = self.rd(a1, l as usize + 1)?;
                let b = self.rd(a2, l as usize + 1)?;
                let r: Vec<u8> = a
                    .iter()
                    .zip(&b)
                    .map(|(p, q)| match insn {
                        Character::Nc { .. } => p & q,
                        Character::Oc { .. } => p | q,
                        _ => p ^ q,
                    })
                    .collect();
                self.wr(a1, &r)?;
                self.cpu.cc = Cc::new(!is_zero(&r) as u8);
            }
            Character::Alc { op1, op2, len } | Character::Slc { op1, op2, len } => {
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                let n = l as usize + 1;
                let a = self.rd(a1, n)?;
                let b = self.rd(a2, n)?;
                let op = if let Character::Alc { .. } = insn { AddSub::Add } else { AddSub::Subtract };
                let (v, cc) = logic_bytes(&a, &b, op);
                self.cpu.cc = Cc::new(cc);
                self.wr(a1, &v)?;
            }
            Character::Trr { op1, op2, r } => {
                // TRR, TRANSLATE REGISTER (SC21-9037 p.10-426: TR with op1's length in a byte
                // register, length = r + 1 in its example, CC not changed; the AS/400 encoding
                // 'BE r3 D1(B1) D2(B2)' with the register in byte 1's high nibble, inferred from
                // the licensed internal code's use).
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let n = self.rb(r) + 1;
                for j in 0..n {
                    let arg = self.u8_(a1 + j)?;
                    let v = self.u8_(a2 + arg)?;
                    self.w8(a1 + j, v)?;
                }
            }
            Character::Cvtsc { op1, op2, controls } => {
                // CVTSC, CONVERT SNA TO CHARACTER (SC21-9037 p.10-152): op1 D1(B1), op2
                // D2(B2), B3 (x[1]'s high nibble) the controls' address, lengths R(14)/R(15).
                // See `cvtsc` below.
                let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
                let ac = self.cpu.va(controls);
                let (l1, l2) = (self.r(Reg::new(14)) as usize, self.r(Reg::new(15)) as usize);
                let mut ctl = CvtscCtl::parse(&self.rd(ac, 14)?);
                let start = ctl.rcv_off;
                let src = if l2 != 0 { self.rd(a2, l2)? } else { Vec::new() };
                let mut table = [0u8; 64];
                if ctl.translates() {
                    table.copy_from_slice(&self.rd(ac + ctl.table_off as u64, 64)?);
                }
                let mut rcv = vec![0u8; l1];
                let cc = match cvtsc(&mut ctl, &src, &mut rcv, &table) {
                    Ok(cc) => cc,
                    Err(CvtscStop::Spec(why)) => return prog(0x18, format!("specification ({why})")),
                    Err(CvtscStop::Conv(why)) => {
                        return prog(0x48, format!("conversion (CVTSC: {why}; source {a2:012X} length {l2:X}, controls {ac:012X})"));
                    }
                    Err(CvtscStop::Check(why)) => return check(why),
                };
                if ctl.rcv_off > start {
                    self.wr(a1 + start as u64, &rcv[start..ctl.rcv_off])?;
                }
                self.wr(ac, &ctl.bytes()[..12])?;
                self.cpu.cc = Cc::new(cc);
            }
            Character::Cvtcs { op1, op2, controls } => {
                // CVTCS, CONVERT CHARACTER TO SNA; see `convert.rs`.
                let (a1, a2, ac, l1, l2) = self.conversion_operands(op1, op2, controls);
                let mut ctl = convert::CvtcsCtl::parse(&self.rd(ac, 15)?);
                let (start, src, mut rcv) = (ctl.rcv_off, self.rd_len(a2, l2)?, vec![0u8; l1]);
                let cc = convert::cvtcs(&mut ctl, &src, &mut rcv);
                let end = ctl.rcv_off;
                self.end_conversion("CVTCS", cc, a1, &rcv, start, end, ac, &ctl.bytes())?;
            }
            Character::Cvtcm { op1, op2, controls } => {
                // CVTCM, CONVERT CHARACTERS TO MULTI-LEAVING REMOTE JOB ENTRY; see `convert.rs`.
                let (a1, a2, ac, l1, l2) = self.conversion_operands(op1, op2, controls);
                let mut ctl = convert::CvtcmCtl::parse(&self.rd(ac, 13)?);
                let (start, src, mut rcv) = (ctl.rcv_off, self.rd_len(a2, l2)?, vec![0u8; l1]);
                let cc = convert::cvtcm(&mut ctl, &src, &mut rcv);
                let end = ctl.rcv_off;
                self.end_conversion("CVTCM", cc, a1, &rcv, start, end, ac, &ctl.bytes())?;
            }
            Character::Cvtmc { op1, op2, controls } => {
                // CVTMC, CONVERT MULTI-LEAVING REMOTE JOB ENTRY TO CHARACTER; see `convert.rs`.
                let (a1, a2, ac, l1, l2) = self.conversion_operands(op1, op2, controls);
                let mut ctl = convert::CvtmcCtl::parse(&self.rd(ac, 6)?);
                let (start, src, mut rcv) = (ctl.rcv_off, self.rd_len(a2, l2)?, vec![0u8; l1]);
                let cc = convert::cvtmc(&mut ctl, &src, &mut rcv);
                let end = ctl.rcv_off;
                self.end_conversion("CVTMC", cc, a1, &rcv, start, end, ac, &ctl.bytes())?;
            }
            Character::MoveLengthPlusOne { op1, op2, len } => {
                // An unnamed AS/400 opcode (unassigned on S/38), read as a move of L+1 bytes (its
                // semantics from the licensed internal code's use; as MVCAT, B5, a move of
                // tagged storage; tags are not modelled).
                let (l, a1, a2) = (len.byte(), self.ea_of(op1), self.ea_of(op2));
                self.move_bytes(a1, a2, l as u64 + 1)?;
            }
            Character::IndexSearchAssist { .. } => {
                // An index-search ASSIST (an AS/400 addition, its purpose inferred from the
                // licensed internal code's use), modelled 'not performed' (CC 0), the answer
                // that leaves the search to software.
                self.cpu.cc = Cc::new(0);
            }
        }
        Ok(())
    }

    /// Move `n` bytes from `a2` to `a1` one byte at a time, left to right (MVC/MVCR/MVCL: an
    /// overlap propagates, S/370-like), each byte translated (a fault mid-way leaves the bytes
    /// before it stored).
    /// The first byte of an operand with `left` bytes still to move: a translation exception's
    /// span counts the pages the move goes on into (as an access of all `left` bytes would),
    /// the translation itself the one byte.
    fn xlate_rest(&mut self, va: VirtualAddress, left: u64) -> R<crate::address::RealAddress> {
        let got = self.xlate(va, 1);
        if got.is_err() {
            self.cpu.fault_span = ((va.page_offset() as u64 + left.max(1) - 1) >> 9) as u16;
        }
        got
    }

    pub(crate) fn move_bytes(&mut self, a1: VirtualAddress, a2: VirtualAddress, n: u64) -> R<()> {
        let mut k = 0;
        while k < n {
            let (s, d) = (a2 + k, a1 + k);
            // a run of bytes within one page of each operand is the same byte loop done in
            // real storage (its reads are not each told: an observer that watches reads gets
            // the byte loop)
            let room = (512 - s.page_offset() as u64).min(512 - d.page_offset() as u64).min(n - k);
            let rs = u64::from(self.xlate_rest(s, n - k)?);
            let rd = u64::from(self.xlate_rest(d, n - k)?);
            let vr_ok = |va: VirtualAddress, r: u64| !self.is_vr(va) || r + room <= self.cpu.ms;
            let watched = self.observer.watches_reads();
            if room > 1 && vr_ok(s, rs) && vr_ok(d, rd) && !watched {
                // the bytes as a left-to-right byte loop leaves them: a source byte the loop
                // has already stored is read as stored
                let mut out: Vec<u8> = Vec::with_capacity(room as usize);
                for j in 0..room {
                    let from = rs + j;
                    let b = if from >= rd && from < rd + j { out[(from - rd) as usize] } else { self.cpu.mem.bytes[from as usize] };
                    out.push(b);
                }
                self.store(real(rd), &out, StoreBy::Instruction { va: d, from: Some(s) });
                k += room;
            } else {
                let b = self.u8_(s)?;
                self.wr(d, &[b as u8])?;
                k += 1;
            }
        }
        Ok(())
    }

    /// SCAN (SC21-9037-03 p.10-328): controls at B1D1 (8 bytes, doubleword aligned: mode
    /// byte, scan character at +2/+3, string end offset at +5..+7), the string at B(D); byte 1 =
    /// options (8 no escape branch, 4 single mode) and compare mask (8 equal, 4 scan char <
    /// string char, 2 >); bytes 4-5 the escape branch's displacement from B0.  CC 0/1/2 as
    /// compared, 3 not found.
    fn scan(&mut self, modifiers: Imm4, mask: Mask, controls: Storage, target: Target) -> R<()> {
        let (m3, m4) = (modifiers.value(), mask.bits());
        let ctl = self.ea_of(controls);
        if ctl.bits() & 7 != 0 {
            return prog(0x18, "specification (SCAN controls not doubleword aligned)".into());
        }
        let c = self.rd(ctl, 8)?;
        if c[0] & 0x3F != 0 {
            return prog(0x18, "specification (SCAN mode byte)".into());
        }
        let single = m3 & 4 != 0;
        let escape = m3 & 8 == 0;
        let scan_ext = c[0] & 0x40 != 0;
        let mut base_ext = c[0] & 0x80 != 0;
        if single && scan_ext != base_ext {
            return prog(0x18, "specification (SCAN modes differ in a single-mode scan)".into());
        }
        let end = u32::from_be_bytes([0, c[5], c[6], c[7]]) as u64;
        let mut p = self.cpu.va(Reg::new(0xD));
        let mut result: Option<u8> = None;
        let mut take_branch = false;
        if m4 & 0xE == 0 {
            result = Some(3);
        }
        while result.is_none() {
            let off = p - p.segment().base();
            if off > end {
                result = Some(3);
                break;
            }
            let ch = self.u8_(p)? as u8;
            let mut shifted = false;
            if ch < 0x40 {
                if !single && ch == 0x0E && !base_ext {
                    base_ext = true;
                    shifted = true;
                } else if !single && ch == 0x0F && base_ext {
                    base_ext = false;
                    shifted = true;
                } else if escape {
                    result = Some(3);
                    take_branch = true;
                    break;
                }
            }
            if !shifted && base_ext == scan_ext {
                let (sc, bc) = if base_ext {
                    if off >= end {
                        result = Some(3);
                        break;
                    }
                    (u16::from_be_bytes([c[2], c[3]]), self.u16_(p)? as u16)
                } else {
                    (c[3] as u16, ch as u16)
                };
                let r = match sc.cmp(&bc) {
                    std::cmp::Ordering::Equal => 0u8,
                    std::cmp::Ordering::Less => 1,
                    std::cmp::Ordering::Greater => 2,
                };
                if m4 & (8 >> r) != 0 {
                    result = Some(r);
                    break;
                }
            }
            if off == end || (base_ext && !shifted && off + 1 == end) {
                result = Some(3);
                break;
            }
            p = p + if base_ext && !shifted { 2 } else { 1 };
        }
        self.cpu.b[0xD] = p.into();
        if !single {
            let b0 = (c[0] & 0x7F) | if base_ext { 0x80 } else { 0 };
            self.w8(ctl, b0 as u64)?;
        }
        self.cpu.cc = Cc::new(result.unwrap_or(3));
        if take_branch {
            self.branch_to(target);
        }
        Ok(())
    }
}

impl<B: Bus, O: Observer> SysImpi<B, O> {
    /// The operands of CVTCS, CVTCM and CVTMC: the receiver's and source's addresses, the
    /// controls' address (in B3), and the lengths in R(14) and R(15).
    fn conversion_operands(&self, op1: Storage, op2: Storage, controls: Reg) -> (VirtualAddress, VirtualAddress, VirtualAddress, usize, usize) {
        let (a1, a2) = (self.ea_of(op1), self.ea_of(op2));
        let ac = self.cpu.va(controls);
        (a1, a2, ac, self.r(Reg::new(14)) as usize, self.r(Reg::new(15)) as usize)
    }

    /// `n` bytes at `a`; none when `n` is 0 (the conversion refuses the length).
    fn rd_len(&mut self, a: VirtualAddress, n: usize) -> R<Vec<u8>> {
        if n == 0 {
            Ok(Vec::new())
        } else {
            self.rd(a, n)
        }
    }

    /// A conversion's end: on a condition code the receiver's bytes `start..end` stored at
    /// `a1`, the controls at `ac` rewritten, the CC set; else its exception.
    #[allow(clippy::too_many_arguments)]
    fn end_conversion(
        &mut self,
        name: &str,
        cc: Result<u8, convert::ConvStop>,
        a1: VirtualAddress,
        rcv: &[u8],
        start: usize,
        end: usize,
        ac: VirtualAddress,
        ctl: &[u8],
    ) -> R<()> {
        use convert::ConvStop::*;
        let cc = match cc {
            Ok(cc) => cc,
            Err(Spec(why)) => return prog(0x18, format!("specification ({why})")),
            Err(Conv(why)) => return prog(0x48, format!("conversion ({name}: {why})")),
            Err(Length(why)) => return prog(0x3C, format!("length conformance ({why})")),
            Err(Check(why)) => return check(why),
        };
        if end > start {
            self.wr(a1 + start as u64, &rcv[start..end])?;
        }
        self.wr(ac, ctl)?;
        self.cpu.cc = Cc::new(cc);
        Ok(())
    }
}

// ---------------------------------------------------------------------- CVTSC
//
// CONVERT SNA TO CHARACTER, `BE B3 7 B1 D1 B2 D2` (SC21-9037 p.10-152..10-161, PDF pages
// 397-406): op1 the receiver (length R(14)), op2 the source (length R(15)), B(B3) the address
// of the 14-byte controls:
//   +0  receiver offset (2)          +2  source offset (2)        +4  algorithm modifier
//   +5  receiver record length       +6  record separator (RS)    +7  prime compression char
//   +8  unconverted receiver record bytes                          +9  conversion status (2;
//   bit 0 = transparency string active, 1-15 reserved)            +11 unconverted transparency
//   string bytes                     +12 offset (from the controls) to the 64-byte RS translate table.
// Modifier: bit 0 decompress; bits 1-2 00 string/(no RS in source), 01 reserved, 10 record
// processing (RS in source, blank padding), 11 = 10 + data transparency (TRN = 35 count);
// bits 3-4 RS into the receiver: 00 none, 01 move (bit 1 = 1), 10 translate (bit 1 = 1), 11 the
// controls' RS; bits 5-7 zero.  CC 0 source exhausted, 1 receiver overrun (string processing:
// its end reached, before the next SCB is examined), 3 escape code (FF in
// the translate table).  Conversion exception 0x48 (SC21 p.6-15: SCB count 0, source ending
// inside a compression string, a compression string crossing a receiver record boundary; TRN
// count 0 SC21 p.10-158).  The instruction is interruptible; modelled as running to the end.

/// The CVTSC controls operand (14 bytes; the translate table is read separately).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CvtscCtl {
    pub rcv_off: usize,
    pub src_off: usize,
    pub modifier: u8,
    pub rec_len: u8,
    pub rs: u8,
    pub prime: u8,
    pub unconv: u8,
    pub status: u16,
    pub trn_left: u8,
    pub table_off: u16,
}

impl CvtscCtl {
    pub(crate) fn parse(c: &[u8]) -> Self {
        CvtscCtl {
            rcv_off: u16::from_be_bytes([c[0], c[1]]) as usize,
            src_off: u16::from_be_bytes([c[2], c[3]]) as usize,
            modifier: c[4],
            rec_len: c[5],
            rs: c[6],
            prime: c[7],
            unconv: c[8],
            status: u16::from_be_bytes([c[9], c[10]]),
            trn_left: c[11],
            table_off: u16::from_be_bytes([c[12], c[13]]),
        }
    }
    pub(crate) fn bytes(&self) -> [u8; 14] {
        let (r, s, st, t) = (
            (self.rcv_off as u16).to_be_bytes(),
            (self.src_off as u16).to_be_bytes(),
            self.status.to_be_bytes(),
            self.table_off.to_be_bytes(),
        );
        [
            r[0], r[1], s[0], s[1], self.modifier, self.rec_len, self.rs, self.prime, self.unconv, st[0], st[1],
            self.trn_left, t[0], t[1],
        ]
    }
    /// Translate RS from source to receiver (modifier bits 3-4 = 10): the table is needed.
    pub(crate) fn translates(&self) -> bool {
        self.modifier >> 3 & 3 == 2
    }
}

/// Why CVTSC did not end with a condition code.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CvtscStop {
    /// Specification exception (0x18).
    Spec(String),
    /// Conversion exception (0x48).
    Conv(String),
    /// A case the manual leaves undefined: the run stops.
    Check(String),
}

/// One compression string (decompression) or one source byte (none): the characters it
/// stands for and the source offset after it.  `Ok(None)` at the end of the source.
fn cvtsc_unit(ctl: &CvtscCtl, src: &[u8], pos: usize) -> Result<Option<(Vec<u8>, usize)>, CvtscStop> {
    if pos >= src.len() {
        return Ok(None);
    }
    if ctl.modifier & 0x80 == 0 {
        return Ok(Some((vec![src[pos]], pos + 1)));
    }
    // SC21 p.10-156: SCB bits 0-1 00 n nonduplicates follow, 01 reserved, 10 n prime
    // characters, 11 n copies of the next byte; bits 2-7 n (0: conversion exception).
    let scb = src[pos];
    let n = (scb & 0x3F) as usize;
    if n == 0 {
        return Err(CvtscStop::Conv(format!("SCB {scb:02X} at source offset {pos:04X} has count 0")));
    }
    match scb >> 6 {
        0 => {
            if pos + 1 + n > src.len() {
                return Err(CvtscStop::Conv(format!("source ends inside the nonduplicate string at {pos:04X}")));
            }
            Ok(Some((src[pos + 1..pos + 1 + n].to_vec(), pos + 1 + n)))
        }
        2 => Ok(Some((vec![ctl.prime; n], pos + 1))),
        3 => {
            if pos + 2 > src.len() {
                return Err(CvtscStop::Conv(format!("source ends before the specimen of the SCB at {pos:04X}")));
            }
            Ok(Some((vec![src[pos + 1]; n], pos + 2)))
        }
        // NOT STATED: the reserved SCB control 01 is in neither exception list.
        _ => Err(CvtscStop::Check(format!("CVTSC: reserved SCB {scb:02X} at source offset {pos:04X} (undefined)"))),
    }
}

/// CVTSC on byte slices: `src` the whole source operand, `rcv` the whole receiver (written from
/// the receiver offset on), `table` the RS translate table (used only when translating).
/// Returns the condition code with `ctl` updated; on an exception `ctl` and `rcv` are
/// unspecified (the conversion exception terminates; the specification exceptions are found
/// before anything is stored).
pub(crate) fn cvtsc(ctl: &mut CvtscCtl, src: &[u8], rcv: &mut [u8], table: &[u8; 64]) -> Result<u8, CvtscStop> {
    use CvtscStop::*;
    let m = ctl.modifier;
    let decomp = m & 0x80 != 0;
    let mode = m >> 5 & 3; // bits 1-2
    let rsx = m >> 3 & 3; // bits 3-4
    // SC21 p.10-154 and p.6-24/25: the specification checks.
    if rcv.is_empty() || src.is_empty() {
        return Err(Spec("CVTSC: R(14) or R(15) is 0".into()));
    }
    if m & 7 != 0 || mode == 1 || (rsx == 1 || rsx == 2) && mode & 2 == 0 {
        return Err(Spec(format!("CVTSC: invalid algorithm modifier {m:02X}")));
    }
    let record = mode != 0 || rsx != 0;
    if !record && !decomp {
        // SC21 p.10-155: string processing, 'bit 0 must be equal to one'.  Not stated there,
        // taken as: an invalid modifier (specification).
        return Err(Spec(format!("CVTSC: string processing without decompression (modifier {m:02X})")));
    }
    if mode == 0 && rsx == 3 {
        // NOT STATED: record processing with no RS in the source: an RS is placed only 'when
        // a record separator is found in the source' or by the missing-RS rule, which needs bit
        // 1 = 1 -- whether each record gets the controls' RS is not said.
        return Err(Check(format!("CVTSC: modifier {m:02X} (controls RS, no RS in source) undefined")));
    }
    // SC21 p.10-153: an offset beyond the end -- specification.  SC21 p.10-160 (tie note): a
    // receiver offset EQUAL to the receiver length is an exception on the next invocation.
    if ctl.rcv_off >= rcv.len() || ctl.src_off > src.len() {
        return Err(Spec(format!(
            "CVTSC: offset beyond the operand (receiver {:04X}/{:04X}, source {:04X}/{:04X})",
            ctl.rcv_off,
            rcv.len(),
            ctl.src_off,
            src.len()
        )));
    }
    if ctl.src_off == src.len() {
        // NOT STATED: a source offset at the end of the source ('beyond the end' is ambiguous).
        return Err(Check(format!("CVTSC: source offset {:04X} = the source length", ctl.src_off)));
    }
    let trn_mode = mode == 3;
    if ctl.status & 0x7FFF != 0 {
        // SC21 p.10-155: 'Reserved. Must be zero' -- the exception is not named.
        return Err(Check(format!("CVTSC: conversion status {:04X} has reserved bits", ctl.status)));
    }
    if !trn_mode && ctl.status & 0x8000 != 0 {
        // SC21 p.6-25: bit 2 = 0 and transparency active -- specification.
        return Err(Spec("CVTSC: transparency active without transparency conversion".into()));
    }
    if !record {
        return cvtsc_string(ctl, src, rcv);
    }
    if ctl.rec_len == 0 {
        return Err(Spec("CVTSC: receiver record length 0 in record processing".into()));
    }
    if ctl.unconv > ctl.rec_len {
        return Err(Spec(format!("CVTSC: unconverted record bytes {} > record length {}", ctl.unconv, ctl.rec_len)));
    }
    if ctl.unconv != 0 && ctl.rcv_off + ctl.unconv as usize > rcv.len() {
        // NOT STATED (the manual assumes the operands valid and checks nothing): the partial
        // record's rest would
        // lie beyond the receiver.
        return Err(Check(format!(
            "CVTSC: partial record ({} bytes left) past the receiver at {:04X}/{:04X}",
            ctl.unconv,
            ctl.rcv_off,
            rcv.len()
        )));
    }
    let rs_in_src = mode & 2 != 0; // bit 1 (always set here)
    let place_rs = rsx != 0;
    let rec_len = ctl.rec_len as usize;
    let mut rcv_off = ctl.rcv_off;
    let mut pos = ctl.src_off;
    let mut unconv = ctl.unconv as usize;
    let mut trn = trn_mode && ctl.status & 0x8000 != 0;
    let mut trn_left = if trn { ctl.trn_left } else { 0 };
    let cc = 'run: loop {
        let Some((chars, next)) = cvtsc_unit(ctl, src, pos)? else {
            break 0; // source exhausted: the partial record stays described
        };
        for (i, &c) in chars.iter().enumerate() {
            // The character's kind: a TRN count byte, transparent data, ignored, an RS, a TRN
            // start or data (SC21 p.10-157/158).
            enum K {
                Count,
                Data,
                Ignore,
                Rs,
                Trn,
            }
            let k = if trn {
                if trn_left == 0 {
                    K::Count
                } else {
                    K::Data
                }
            } else if rs_in_src && !decomp && c == 0 {
                K::Ignore // SC21 p.10-160: no decompression, RS in source: 00 is ignored
            } else if trn_mode && c == 0x35 {
                K::Trn
            } else if rs_in_src && c < 0x40 {
                K::Rs
            } else {
                K::Data
            };
            match k {
                K::Ignore => continue,
                K::Count => {
                    if c == 0 {
                        return Err(Conv(format!("TRN count 0 in the string before source offset {next:04X}")));
                    }
                    trn_left = c;
                    continue;
                }
                _ => {}
            }
            if matches!(k, K::Rs) && unconv != 0 {
                // SC21 p.10-159: another RS before the record is full -- blank padding.
                if i != 0 {
                    return Err(Conv(format!("a compression string crosses a record boundary (RS {c:02X} before {next:04X})")));
                }
                rcv[rcv_off..rcv_off + unconv].fill(0x40);
                rcv_off += unconv;
                unconv = 0;
            }
            if unconv == 0 {
                // The start of a record: its first source data is accessed; then the room check
                // (SC21 p.10-157).  Not stated there, taken as: a full record is the record
                // length plus the RS when one is placed.
                if i != 0 {
                    return Err(Conv(format!("a compression string crosses a record boundary (before {next:04X})")));
                }
                if rcv_off + rec_len + place_rs as usize > rcv.len() {
                    break 'run 1;
                }
                if matches!(k, K::Rs) {
                    let out = match rsx {
                        0 => None,
                        1 => Some(c),
                        2 => {
                            let t = table[c as usize];
                            if t == 0xFF {
                                // SC21 p.10-158: the escape code; the controls describe the
                                // state just before this RS's conversion step.
                                break 'run 3;
                            }
                            Some(t)
                        }
                        _ => Some(ctl.rs),
                    };
                    if let Some(o) = out {
                        rcv[rcv_off] = o;
                        rcv_off += 1;
                    }
                    unconv = rec_len;
                    continue;
                }
                // SC21 p.10-158: the missing record separator -- the controls' RS, the RS
                // conversion function not performed.
                if place_rs {
                    rcv[rcv_off] = ctl.rs;
                    rcv_off += 1;
                }
                unconv = rec_len;
            }
            match k {
                K::Trn => {
                    trn = true;
                    trn_left = 0;
                }
                _ => {
                    rcv[rcv_off] = c;
                    rcv_off += 1;
                    unconv -= 1;
                    if trn {
                        trn_left -= 1;
                        trn = trn_left != 0;
                    }
                }
            }
        }
        pos = next;
    };
    ctl.rcv_off = rcv_off;
    ctl.src_off = pos;
    ctl.unconv = unconv as u8;
    if trn_mode {
        // Not stated: the count is left 0 when no string is active.
        ctl.status = if trn { 0x8000 } else { 0 };
        ctl.trn_left = if trn { trn_left } else { 0 };
    }
    Ok(cc)
}

/// String processing (SC21 p.10-157): whole compression strings until the source ends (CC 0)
/// or the receiver does (CC 1): the receiver's end reached, or the next string not fitting; no
/// partial string is stored.
fn cvtsc_string(ctl: &mut CvtscCtl, src: &[u8], rcv: &mut [u8]) -> Result<u8, CvtscStop> {
    loop {
        if ctl.src_off >= src.len() {
            return Ok(0);
        }
        if ctl.rcv_off == rcv.len() {
            // SC21 p.10-157: the end of the receiver is reached -- the instruction ends before
            // the next SCB is examined.  The System/38's save to diskette depends on it: it
            // fills a 1K sector with X'00' after its last compression string, and reads it back
            // with a receiver the string before the padding fills exactly.
            return Ok(1);
        }
        let Some((chars, next)) = cvtsc_unit(ctl, src, ctl.src_off)? else {
            return Ok(0);
        };
        if ctl.rcv_off + chars.len() > rcv.len() {
            return Ok(1);
        }
        rcv[ctl.rcv_off..ctl.rcv_off + chars.len()].copy_from_slice(&chars);
        ctl.rcv_off += chars.len();
        ctl.src_off = next;
    }
}

#[cfg(test)]
mod cvtsc_tests {
    use super::{cvtsc, CvtscCtl, CvtscStop};

    fn ctl(modifier: u8, rec_len: u8, rs: u8) -> CvtscCtl {
        let mut c = [0u8; 14];
        c[4] = modifier;
        c[5] = rec_len;
        c[6] = rs;
        c[7] = 0x40;
        CvtscCtl::parse(&c)
    }
    fn run(c: &mut CvtscCtl, src: &[u8], rlen: usize) -> (Result<u8, CvtscStop>, Vec<u8>) {
        let mut rcv = vec![0xEEu8; rlen];
        let r = cvtsc(c, src, &mut rcv, &[0u8; 64]);
        (r, rcv)
    }

    /// SC21-9037 p.10-161's example, byte for byte: controls 0000 0000 C005 2850 0000 0000 00,
    /// source 02F0 F1C3 F201 1785 0118 1785, R(14) = 000A, R(15) = 000C; after: controls
    /// 000A 0008 C005 2850 0000 0000 00, receiver F0F1 F2F2 F250 5050 5050, CC 1.
    #[test]
    fn manual_example() {
        let before = [0x00, 0x00, 0x00, 0x00, 0xC0, 0x05, 0x28, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let src = [0x02, 0xF0, 0xF1, 0xC3, 0xF2, 0x01, 0x17, 0x85, 0x01, 0x18, 0x17, 0x85];
        let mut c = CvtscCtl::parse(&before);
        let mut rcv = [0xEEu8; 10];
        assert_eq!(cvtsc(&mut c, &src, &mut rcv, &[0; 64]), Ok(1));
        assert_eq!(rcv, [0xF0, 0xF1, 0xF2, 0xF2, 0xF2, 0x50, 0x50, 0x50, 0x50, 0x50]);
        assert_eq!(
            c.bytes()[..13],
            [0x00, 0x0A, 0x00, 0x08, 0xC0, 0x05, 0x28, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00]
        );
    }

    /// String processing: each SCB kind (nonduplicate, prime, duplicate) expands.
    #[test]
    fn string_scb_kinds() {
        let mut c = ctl(0x80, 0, 0);
        let (r, rcv) = run(&mut c, &[0x03, 0xC1, 0xC2, 0xC3, 0x84, 0xC3, 0xF1, 0x01, 0x05], 12);
        assert_eq!(r, Ok(0));
        assert_eq!(rcv, [0xC1, 0xC2, 0xC3, 0x40, 0x40, 0x40, 0x40, 0xF1, 0xF1, 0xF1, 0x05, 0xEE]);
        assert_eq!((c.rcv_off, c.src_off), (11, 9));
        // a duplicate string that does not fit: receiver overrun, no partial string
        let mut c = ctl(0x80, 0, 0);
        let (r, rcv) = run(&mut c, &[0x02, 0xC1, 0xC2, 0xC5, 0xF0], 5);
        assert_eq!(r, Ok(1));
        assert_eq!((c.rcv_off, c.src_off, &rcv[..2]), (2, 3, &[0xC1, 0xC2][..]));
        // tie: the receiver exactly full and the source exhausted -- CC 0
        let mut c = ctl(0x80, 0, 0);
        assert_eq!(run(&mut c, &[0x83], 3).0, Ok(0));
        assert_eq!((c.rcv_off, c.src_off), (3, 1));
    }

    /// The receiver exactly full with source left: receiver overrun, the next source byte not
    /// examined -- a save's X'00' padding after its last string is no SCB with count 0.
    #[test]
    fn string_receiver_full_before_the_next_scb() {
        let mut c = ctl(0x80, 0, 0);
        let (r, rcv) = run(&mut c, &[0x83, 0x00, 0x00], 3);
        assert_eq!(r, Ok(1));
        assert_eq!((c.rcv_off, c.src_off, rcv), (3, 1, vec![0x40, 0x40, 0x40]));
        // the same byte with room left in the receiver is the conversion exception
        let mut c = ctl(0x80, 0, 0);
        assert!(matches!(run(&mut c, &[0x82, 0x00], 3).0, Err(CvtscStop::Conv(_))));
        // a full receiver resumed is still the specification exception (SC21 p.10-160)
        let mut c = ctl(0x80, 0, 0);
        c.rcv_off = 3;
        assert!(matches!(run(&mut c, &[0x83], 3).0, Err(CvtscStop::Spec(_))));
    }

    /// Record processing, RS moved, blank padding, the partial last record.
    #[test]
    fn record_move_rs_and_padding() {
        let mut c = ctl(0x48, 4, 0x1E);
        let (r, rcv) = run(&mut c, &[0x15, 0xC1, 0xC2, 0x00, 0x16, 0xC3], 12);
        assert_eq!(r, Ok(0));
        assert_eq!(&rcv[..7], &[0x15, 0xC1, 0xC2, 0x40, 0x40, 0x16, 0xC3]);
        assert_eq!((c.rcv_off, c.src_off, c.unconv), (7, 6, 3));
        // resume the partial record: the next RS pads it out
        let (r, rcv2) = {
            let mut rcv = rcv.clone();
            let r = cvtsc(&mut c, &[0x15, 0xC1, 0xC2, 0x00, 0x16, 0xC3, 0xC4, 0x17], &mut rcv, &[0; 64]);
            (r, rcv)
        };
        assert_eq!(r, Ok(1)); // RS 17's record needs 5 bytes, 2 left
        assert_eq!(&rcv2[..10], &[0x15, 0xC1, 0xC2, 0x40, 0x40, 0x16, 0xC3, 0xC4, 0x40, 0x40]);
        assert_eq!((c.rcv_off, c.src_off, c.unconv), (10, 7, 0));
    }

    /// The missing record separator (controls' RS) and the controls' RS for every record.
    #[test]
    fn record_controls_rs_and_missing_rs() {
        let mut c = ctl(0x58, 3, 0x1E);
        let (r, rcv) = run(&mut c, &[0xC1, 0xC2, 0xC3, 0x15, 0xC4], 10);
        assert_eq!(r, Ok(0));
        assert_eq!(&rcv[..6], &[0x1E, 0xC1, 0xC2, 0xC3, 0x1E, 0xC4]);
        assert_eq!((c.rcv_off, c.unconv), (6, 2));
        // move: a missing RS still takes the controls' value
        let mut c = ctl(0x48, 2, 0x1E);
        let (_, rcv) = run(&mut c, &[0xC1, 0xC2, 0x15, 0xC3], 10);
        assert_eq!(&rcv[..6], &[0x1E, 0xC1, 0xC2, 0x15, 0xC3, 0xEE]);
        // no RS into the receiver: records are the data only
        let mut c = ctl(0x40, 2, 0x1E);
        let (_, rcv) = run(&mut c, &[0x15, 0xC1, 0x15, 0xC2, 0xC3], 10);
        assert_eq!(&rcv[..4], &[0xC1, 0x40, 0xC2, 0xC3]);
    }

    /// Translated RS and the escape code.
    #[test]
    fn record_translate_and_escape() {
        let mut table = [0u8; 64];
        table[0x15] = 0x25;
        table[0x16] = 0xFF;
        let mut c = ctl(0x50, 2, 0x1E);
        let mut rcv = [0xEEu8; 10];
        let src = [0x15, 0xC1, 0x16, 0xC2];
        assert_eq!(cvtsc(&mut c, &src, &mut rcv, &table), Ok(3));
        assert_eq!(&rcv[..4], &[0x25, 0xC1, 0x40, 0xEE]);
        assert_eq!((c.rcv_off, c.src_off, c.unconv), (3, 2, 0));
    }

    /// Data transparency: TRN 35 count, data not scanned for RS; status across invocations.
    #[test]
    fn record_transparency() {
        let mut c = ctl(0x78, 5, 0x1E);
        let src = [0x15, 0x35, 0x03, 0x15, 0xC1, 0x15, 0x15, 0xC2];
        let (r, rcv) = run(&mut c, &src, 16);
        assert_eq!(r, Ok(0));
        assert_eq!(&rcv[..9], &[0x1E, 0x15, 0xC1, 0x15, 0x40, 0x40, 0x1E, 0xC2, 0xEE]);
        assert_eq!((c.rcv_off, c.unconv, c.status, c.trn_left), (8, 4, 0, 0));
        // the source ends after the TRN byte: active, count next (00)
        let mut c = ctl(0x78, 5, 0x1E);
        let (r, _) = run(&mut c, &[0x15, 0x35], 16);
        assert_eq!((r, c.status, c.trn_left, c.src_off), (Ok(0), 0x8000, 0, 2));
        // ... and inside the transparent data: the remaining count
        let mut c = ctl(0x78, 5, 0x1E);
        let mut rcv = [0xEEu8; 16];
        let src = [0x15, 0x35, 0x03, 0x15, 0x16, 0x17, 0xC1];
        assert_eq!(cvtsc(&mut c, &src[..4], &mut rcv, &[0; 64]), Ok(0));
        assert_eq!((c.status, c.trn_left, c.src_off, c.unconv), (0x8000, 2, 4, 4));
        assert_eq!(cvtsc(&mut c, &src, &mut rcv, &[0; 64]), Ok(0));
        assert_eq!(&rcv[..6], &[0x1E, 0x15, 0x16, 0x17, 0xC1, 0xEE]);
        assert_eq!((c.status, c.trn_left, c.unconv), (0, 0, 1));
    }

    /// Decompression in record processing: TRN and RS inside a nondup string; round trip of
    /// what CVTCS builds (RS, TRN and data in one nondup entry, then duplicates).
    #[test]
    fn record_decompression_with_trn() {
        let mut c = ctl(0xF8, 6, 0x1E);
        let src = [0x04, 0x15, 0x35, 0x05, 0xC1, 0xC4, 0x40, 0x03, 0x16, 0xC2, 0xC3];
        let (r, rcv) = run(&mut c, &src, 16);
        assert_eq!(r, Ok(0));
        assert_eq!(&rcv[..10], &[0x1E, 0xC1, 0x40, 0x40, 0x40, 0x40, 0x40, 0x1E, 0xC2, 0xC3]);
        assert_eq!((c.rcv_off, c.unconv, c.src_off), (10, 4, 11));
    }

    /// A tape block the IOP compressed (tape write modifier 0x40) expands back under a restore's
    /// CVTSC: string decompression, prime X'40', the source the whole record, the receiver the
    /// 0x6000-byte block.
    #[test]
    fn an_iop_compressed_tape_block_expands_back() {
        let mut block = vec![0x40u8; 0x6000];
        block[0..10].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xD8, 0xE2, 0xE8, 0xE2, 0x40, 0x40]);
        block[0x22..0x24].copy_from_slice(&[0x0E, 0x91]);
        block[0x200..0x400].fill(0);
        for (i, b) in block[0x1000..0x3000].iter_mut().enumerate() {
            *b = (i * 7 + i / 3) as u8;
        }
        let packed = solstice_formats::sna::compress(&block);
        let mut c = ctl(0x80, 0, 0);
        let (r, rcv) = run(&mut c, &packed, 0x6000);
        assert_eq!(r, Ok(0), "source exhausted");
        assert_eq!(rcv, block);
        assert_eq!((c.rcv_off, c.src_off), (0x6000, packed.len()));
        // the block as it is (the IOP that ignored the modifier): the 10-run at offset 8 has count 0
        let mut c = ctl(0x80, 0, 0);
        let (r, _) = run(&mut c, &block, 0x6000);
        assert!(matches!(r, Err(CvtscStop::Conv(ref w)) if w.contains("SCB 40 at source offset 0008")), "{r:?}");
    }

    #[test]
    fn exceptions() {
        let conv = |m: u8, l: u8, src: &[u8]| {
            let mut c = ctl(m, l, 0x1E);
            matches!(run(&mut c, src, 20).0, Err(CvtscStop::Conv(_)))
        };
        assert!(conv(0x80, 0, &[0x00])); // SCB count 0
        assert!(conv(0x80, 0, &[0x03, 0xC1])); // source ends inside a string
        assert!(conv(0x80, 0, &[0xC3])); // ... before the specimen
        assert!(conv(0xC0, 2, &[0x03, 0xC1, 0xC2, 0xC3])); // a string crosses a record boundary
        assert!(conv(0xC0, 4, &[0x03, 0xC1, 0x15, 0xC3])); // RS inside a string
        assert!(conv(0x78, 4, &[0x15, 0x35, 0x00])); // TRN count 0
        let spec = |c: &mut CvtscCtl, src: &[u8], rl: usize| matches!(run(c, src, rl).0, Err(CvtscStop::Spec(_)));
        assert!(spec(&mut ctl(0x80, 0, 0), &[0x01], 0)); // R(14) = 0
        assert!(spec(&mut ctl(0x00, 0, 0), &[0x01], 4)); // string processing, no decompression
        assert!(spec(&mut ctl(0xA0, 4, 0), &[0x01], 4)); // bits 1-2 = 01
        assert!(spec(&mut ctl(0x88, 4, 0), &[0x01], 4)); // move RS, bit 1 = 0
        assert!(spec(&mut ctl(0x81, 0, 0), &[0x01], 4)); // bits 5-7
        assert!(spec(&mut ctl(0x40, 0, 0), &[0x01], 4)); // record length 0
        let mut c = ctl(0x40, 2, 0);
        c.unconv = 3;
        assert!(spec(&mut c, &[0x01], 4)); // unconverted > record length
        let mut c = ctl(0x40, 2, 0);
        c.rcv_off = 4;
        assert!(spec(&mut c, &[0x01], 4)); // receiver offset = its length
        let mut c = ctl(0x40, 2, 0);
        c.status = 0x8000;
        assert!(spec(&mut c, &[0x01], 4)); // transparency active, bit 2 = 0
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

    /// BE e3 TRR (SC21 p.10-426): op1's r+1 bytes translated through the table at op2, CC kept.
    #[test]
    fn trr_translates_r_plus_one_bytes() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x20000..0x20006].copy_from_slice(&[0xF3, 0xF1, 0xF4, 0xF1, 0xF5, 0xF9]);
        for k in 0..0x100usize {
            c.cpu.mem.bytes[0x21000 + k] = k as u8 ^ 0xC0;
        }
        c.cpu.b[13] = VR | 0x20000;
        c.cpu.b[14] = VR | 0x21000;
        c.set_rb(ByteReg::new(15), 4);
        c.cpu.cc = Cc::new(2);
        c.execute(0xBE, &[0xBE, 0xF3, 0xD0, 0x00, 0xE0, 0x00]).unwrap(); // TRR 000(BD),000(BE),rF
        assert_eq!(&c.cpu.mem.bytes[0x20000..0x20006], &[0x33, 0x31, 0x34, 0x31, 0x35, 0xF9]);
        assert_eq!(c.cpu.cc.bits(), 2, "CC not changed");
    }

    /// `BE 86 6000 7000`, CVTCS with the controls in B8: a 512-byte page compressed in string
    /// processing (modifier 80, prime character 00, receiver 0214 bytes).  The receiver gets
    /// the SNA strings, the controls the new offsets, CC 0; CVTSC (`BE 87`) with controls of
    /// the same shape gives the page back.
    #[test]
    fn cvtcs_compresses_a_page_and_cvtsc_restores_it() {
        let mut c = sys(0);
        let (rcv, src, ctl) = (0x20000usize, 0x21000usize, 0x22000usize);
        let page: Vec<u8> = (0..0x200).map(|k| if k < 0x100 { 0 } else if k % 7 == 0 { 0xC1 } else { [0x00, 0x40, 0x80, 0xF0, 0xF1][k % 5] }).collect();
        c.cpu.mem.bytes[src..src + 0x200].copy_from_slice(&page);
        c.cpu.mem.bytes[ctl..ctl + 15].copy_from_slice(&[0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        c.cpu.b[6] = VR | rcv as u64;
        c.cpu.b[7] = VR | src as u64;
        c.cpu.b[8] = VR | ctl as u64;
        c.set_r(Reg::new(14), 0x214);
        c.set_r(Reg::new(15), 0x200);
        c.cpu.cc = Cc::new(3);
        c.execute(0xBE, &[0xBE, 0x86, 0x60, 0x00, 0x70, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0, "source exhausted");
        let used = u16::from_be_bytes([c.cpu.mem.bytes[ctl], c.cpu.mem.bytes[ctl + 1]]) as usize;
        assert_eq!(&c.cpu.mem.bytes[ctl + 2..ctl + 4], &[0x02, 0x00], "source offset = the page");
        assert_eq!(&c.cpu.mem.bytes[rcv..rcv + 5], &[0xBF, 0xBF, 0xBF, 0xBF, 0x84], "the zeros as prime strings");
        assert!(used < 0x200);
        // back: CVTSC string decompression, prime 00
        let back = 0x23000usize;
        c.cpu.mem.bytes[ctl..ctl + 14].copy_from_slice(&[0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        c.cpu.b[6] = VR | back as u64;
        c.cpu.b[7] = VR | rcv as u64;
        c.set_r(Reg::new(14), 0x200);
        c.set_r(Reg::new(15), used as u64);
        c.execute(0xBE, &[0xBE, 0x87, 0x60, 0x00, 0x70, 0x00]).unwrap();
        assert_eq!(c.cpu.cc.bits(), 0);
        assert_eq!(&c.cpu.mem.bytes[back..back + 0x200], &page[..]);
    }

    /// CVTCS's specification exception is a program exception that stores nothing, CC kept.
    #[test]
    fn cvtcs_specification_is_a_program_exception() {
        let mut c = sys(0);
        let (rcv, ctl) = (0x20000usize, 0x22000usize);
        c.cpu.mem.bytes[rcv..rcv + 4].fill(0xEE);
        c.cpu.mem.bytes[ctl..ctl + 15].copy_from_slice(&[0, 0, 0, 0, 0x81, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        c.cpu.b[4] = VR | rcv as u64;
        c.cpu.b[5] = VR | 0x21000;
        c.cpu.b[0xD] = VR | ctl as u64;
        c.set_r(Reg::new(14), 4);
        c.set_r(Reg::new(15), 4);
        c.cpu.cc = Cc::new(2);
        let r = c.execute(0xBE, &[0xBE, 0xD6, 0x40, 0x00, 0x50, 0x00]);
        assert!(matches!(r, Err(Fault::Prog(ref a)) if a.code == 0x18), "{r:?}");
        assert_eq!(&c.cpu.mem.bytes[rcv..rcv + 4], &[0xEE; 4]);
        assert_eq!(c.cpu.mem.bytes[ctl + 4], 0x81, "controls not rewritten");
        assert_eq!(c.cpu.cc.bits(), 2);
    }

    /// `BE54 4BC5 3582` (CVTCM) and `BE55 36A8 4644` (CVTMC): a record converted to MRJE and
    /// back; CVTMC's count-0 SCB is a conversion exception, an overlong record a length
    /// conformance exception.
    #[test]
    fn cvtcm_and_cvtmc_execute() {
        let mut c = sys(0);
        let (ctl, src, rcv, back) = (0x20620usize, 0x21580usize, 0x22BC0usize, 0x236A8usize);
        let record = [0x11u8; 6].iter().chain(&[0xE3, 0xC5, 0xE2, 0xE3, 0xE3, 0xC5, 0xE2, 0xE3, 0xE3, 0xE3]).copied().collect::<Vec<u8>>();
        c.cpu.mem.bytes[src + 2..src + 0x12].copy_from_slice(&record);
        c.cpu.mem.bytes[ctl..ctl + 13].copy_from_slice(&[0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0xF0]);
        c.cpu.b[3] = VR | (src - 0x580) as u64;
        c.cpu.b[4] = VR | (rcv - 0xBC0) as u64;
        c.cpu.b[5] = VR | ctl as u64;
        c.set_r(Reg::new(14), 0x20);
        c.set_r(Reg::new(15), 0x10);
        c.execute(0xBE, &[0xBE, 0x54, 0x4B, 0xC5, 0x35, 0x82]).unwrap();
        let want = [0xF0, 0x80, 0xA6, 0x11, 0xC7, 0xE3, 0xC5, 0xE2, 0xE3, 0xE3, 0xC5, 0xE2, 0xA3, 0xE3, 0x00];
        assert_eq!(&c.cpu.mem.bytes[rcv + 5..rcv + 5 + 15], &want);
        assert_eq!(&c.cpu.mem.bytes[ctl..ctl + 4], &[0x00, 0x0F, 0x00, 0x10]);
        assert_eq!(c.cpu.cc.bits(), 0);
        // back through CVTMC: B3 the receiver, B4 the source
        c.cpu.mem.bytes[ctl..ctl + 6].copy_from_slice(&[0, 0, 0, 0, 0, 0x10]);
        c.cpu.b[3] = VR | (back - 0x6A8) as u64;
        c.cpu.b[4] = VR | (rcv + 5 - 0x644) as u64;
        c.set_r(Reg::new(14), 0x10);
        c.set_r(Reg::new(15), 15);
        c.execute(0xBE, &[0xBE, 0x55, 0x36, 0xA8, 0x46, 0x44]).unwrap();
        assert_eq!(&c.cpu.mem.bytes[back..back + 0x10], &record[..]);
        assert_eq!(&c.cpu.mem.bytes[ctl..ctl + 4], &[0x00, 0x10, 0x00, 0x0F]);
        // a count-0 SCB, then a record longer than the record length
        for (scb, code) in [(0xC0u8, 0x48), (0x9F, 0x3C)] {
            c.cpu.mem.bytes[ctl..ctl + 6].copy_from_slice(&[0, 0, 0, 0, 0, 0x10]);
            c.cpu.mem.bytes[rcv + 5..rcv + 9].copy_from_slice(&[0xF0, 0x80, scb, 0x00]);
            c.set_r(Reg::new(15), 4);
            let r = c.execute(0xBE, &[0xBE, 0x55, 0x36, 0xA8, 0x46, 0x44]);
            assert!(matches!(r, Err(Fault::Prog(ref a)) if a.code == code), "{scb:02X}: {r:?}");
        }
    }

    /// `A9` SCANR scans r(high)+1 bytes for r(low): CC 0 and the offset in r(high) when found,
    /// CC 1 when not.
    #[test]
    fn a9_scans_for_a_byte_with_register_length() {
        let mut c = sys(0);
        c.cpu.mem.bytes[0x20000..0x20015].copy_from_slice(b"\xD8\xE2\xE8\xE2\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40\x40");
        c.cpu.b[9] = VR | 0x20000;
        c.set_rb(ByteReg::new(0xD), 0x14);
        c.set_rb(ByteReg::new(0xF), 0x40);
        c.execute(0xA9, &[0xA9, 0xDF, 0x90, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!((c.rb(ByteReg::new(0xD)), c.cpu.cc.bits()), (4, 0), "found at 4");
        c.set_rb(ByteReg::new(0xD), 0x03);
        c.execute(0xA9, &[0xA9, 0xDF, 0x90, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!((c.rb(ByteReg::new(0xD)), c.cpu.cc.bits()), (3, 1), "not in the first 4");
    }

    /// EA CLCL (SC21 p.10-66): the first difference sets the CC and both descriptors go past
    /// the equal part; the shorter operand continues with the pad; an operand used up has a
    /// descriptor of zeros.
    #[test]
    fn clcl_stops_at_the_first_difference_and_pads_the_shorter_operand() {
        const DESCRIPTORS: [usize; 2] = [0x20000, 0x20008];
        const OPERANDS: [usize; 2] = [0x30000, 0x50000];
        // op1's length, op2's, the byte of op1 that is changed and its value;
        // the CC, and how many bytes were equal
        for (n1, n2, changed, cc, equal) in [
            (300, 300, None, 0, 300),
            (300, 300, Some((130, 0x3F)), 1, 130),
            (300, 300, Some((299, 0x41)), 2, 299),
            (65536, 65536, Some((65535, 0x41)), 2, 65535),
            (300, 100, None, 0, 300),
            (300, 100, Some((200, 0x3F)), 1, 200),
            (100, 300, Some((99, 0x41)), 2, 99),
            (0, 300, None, 0, 300),
        ] {
            let mut c = sys(0);
            for (k, n) in [n1, n2].into_iter().enumerate() {
                let (d, at) = (DESCRIPTORS[k], OPERANDS[k]);
                c.cpu.mem.bytes[at..at + n].fill(0x40);
                if n > 0 {
                    c.cpu.mem.bytes[d..d + 2].copy_from_slice(&((n - 1) as u16).to_be_bytes());
                    c.cpu.mem.bytes[d + 2..d + 8].copy_from_slice(&(VR | at as u64).to_be_bytes()[2..]);
                }
            }
            if let Some((i, v)) = changed {
                c.cpu.mem.bytes[OPERANDS[0] + i] = v;
            }
            c.cpu.b[13] = VR | DESCRIPTORS[0] as u64;
            c.execute(0xEA, &[0xEA, 0x40, 0xD0, 0x00, 0xD0, 0x08]).unwrap();
            let case = format!("{n1} and {n2} bytes, changed {changed:?}");
            assert_eq!(c.cpu.cc.bits(), cc, "{case}");
            for (k, n) in [n1, n2].into_iter().enumerate() {
                let want = if equal >= n {
                    [0; 8]
                } else {
                    let mut d = (VR | (OPERANDS[k] + equal) as u64).to_be_bytes();
                    d[..2].copy_from_slice(&((n - equal - 1) as u16).to_be_bytes());
                    d
                };
                assert_eq!(c.cpu.mem.bytes[DESCRIPTORS[k]..DESCRIPTORS[k] + 8], want, "operand {} of {case}", k + 1);
            }
        }
    }

    #[test]
    fn a_move_one_byte_up_propagates_its_first_byte_as_a_byte_loop() {
        let mut c = sys(0);
        let at = 0x4_0000usize;
        c.cpu.mem.bytes[at..at + 8].copy_from_slice(b"ABCDEFGH");
        // V=R operands within one page: the run of bytes is moved in real storage
        let vr = |r: usize| VirtualAddress::vr(real(r as u64));
        c.move_bytes(vr(at + 1), vr(at), 7).unwrap();
        assert_eq!(&c.cpu.mem.bytes[at..at + 8], b"AAAAAAAA");
        // and down, no overlap to propagate
        c.cpu.mem.bytes[at..at + 8].copy_from_slice(b"ABCDEFGH");
        c.move_bytes(vr(at), vr(at + 1), 7).unwrap();
        assert_eq!(&c.cpu.mem.bytes[at..at + 8], b"BCDEFGHH");
    }
}
