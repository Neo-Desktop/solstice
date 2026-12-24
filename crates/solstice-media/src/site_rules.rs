//! The rules that find each role's site in the placed image by the SHAPE of its code.
//!
//! A role names the function it is in (`symbol`, a name from the image's traceback records) and
//! a RULE.  The rule reads that function's instructions and returns every candidate site it
//! recognises, with the operands it read off the code (the register a delivery reads, a field
//! offset, a table-of-contents slot).  [`apply`] takes the one candidate or refuses: none, or
//! more than one, is a [`RuleRefused`] that names the candidates, never a guess.
//!
//! No rule carries an instruction word of any release.  What a rule needs beyond the shape (a
//! byte offset, how far apart two instructions may be) is a parameter of the role in the role
//! table.
//!
//! The image is read through [`Code`]: the functions the role's symbol names, as `(lo, hi)`
//! real ranges, and a reader of main store.

use std::collections::BTreeMap;
use std::fmt;

pub const NOP: u32 = 0x6000_0000;
pub const BLR: u32 = 0x4E80_0020;
const M64: u64 = 0xFFFF_FFFF_FFFF_FFFF;

/// A rule that does not find exactly one site.  `candidates` are the sites it did find.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRefused {
    pub why: String,
    pub candidates: Vec<u64>,
}

impl RuleRefused {
    fn new(why: String, candidates: Vec<u64>) -> RuleRefused {
        RuleRefused { why, candidates }
    }
}

impl fmt::Display for RuleRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)
    }
}

/// One role's site in the placed image, with the operands its rule read there.
///
/// `real` is the instruction the machine acts at.  `register` is the general register that
/// holds the pointer a delivery uses (or the register a test reads), `field` an offset from
/// that pointer, `pointer_register` a second register naming the role's fixed area, `toc_slot`
/// the table-of-contents displacement of the global the code reads (signed), `value` what the
/// machine gives `register` there, and `span` the first address and the words of the
/// instructions the rule matched, kept so a site can be checked again when it is reached.  A
/// linked site's addresses are effective ones.  `toc` is the table-of-contents address the code
/// reads `toc_slot` from (effective), and `limit` a bound the code compares a value against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Site {
    pub role: String,
    pub real: u64,
    pub rule: &'static str,
    pub register: Option<u32>,
    pub field: Option<i64>,
    pub pointer_register: Option<u32>,
    pub toc_slot: Option<i64>,
    pub value: Option<u64>,
    pub span: (u64, Vec<u32>),
    pub toc: Option<u64>,
    pub limit: Option<u64>,
}

impl Site {
    fn at(role: &str, real: u64, rule: &'static str, span: (u64, Vec<u32>)) -> Site {
        Site { role: role.to_string(), real, rule, span, ..Site::default() }
    }

    /// The operands, for the trace.
    pub fn operands(&self) -> String {
        let mut out = Vec::new();
        if let Some(r) = self.register {
            out.push(format!("register r{r}"));
        }
        if let Some(r) = self.pointer_register {
            out.push(format!("pointer register r{r}"));
        }
        if let Some(f) = self.field {
            out.push(format!("field {}", signed_hex(f)));
        }
        if let Some(s) = self.toc_slot {
            out.push(format!("toc slot {}", signed_hex(s)));
        }
        if let Some(v) = self.value {
            out.push(format!("value {v:#x}"));
        }
        if let Some(t) = self.toc {
            out.push(format!("toc {t:#x}"));
        }
        if let Some(l) = self.limit {
            out.push(format!("limit {l:#x}"));
        }
        out.join(", ")
    }
}

/// `-0x10` / `0x10`.
pub fn signed_hex(v: i64) -> String {
    if v < 0 {
        format!("-{:#x}", v.unsigned_abs())
    } else {
        format!("{v:#x}")
    }
}

// ---- instruction fields (PowerPC AS, big-endian words) ------------------------------------------

pub fn op(w: u32) -> u32 {
    w >> 26
}

pub fn rt(w: u32) -> u32 {
    (w >> 21) & 31
}

pub fn ra(w: u32) -> u32 {
    (w >> 16) & 31
}

/// The signed 16-bit displacement.
pub fn d16(w: u32) -> i64 {
    (w & 0xFFFF) as u16 as i16 as i64
}

/// The displacement of a DS-form load or store (the low two bits are its extended op).
pub fn ds(w: u32) -> i64 {
    d16(w & !3)
}

/// The prologue's table-of-contents load: `lis r2,imm`, or `oris r2,r13,imm`.
pub fn is_toc_load(w: u32) -> bool {
    (op(w) == 15 && rt(w) == 2 && ra(w) == 0) || (op(w) == 25 && ra(w) == 2 && rt(w) == 13)
}

pub fn is_ld(w: u32) -> bool {
    op(w) == 58 && w & 3 == 0
}

pub fn is_lwz(w: u32) -> bool {
    op(w) == 32
}

/// `addi rT,rA,K` (with rA = 0 it is `li`).
pub fn is_addi(w: u32) -> bool {
    op(w) == 14
}

pub fn is_lbz(w: u32) -> bool {
    op(w) == 34
}

/// `cmpldi crN,r,0`.
pub fn is_cmpldi0(w: u32, r: u32) -> bool {
    op(w) == 10 && (w >> 21) & 1 == 1 && ra(w) == r && w & 0xFFFF == 0
}

/// `cmpdi crN,r,0`.
pub fn is_cmpdi0(w: u32, r: u32) -> bool {
    op(w) == 11 && (w >> 21) & 1 == 1 && ra(w) == r && w & 0xFFFF == 0
}

/// A conditional branch taken when a condition register field says equal.
pub fn is_beq(w: u32) -> bool {
    op(w) == 16 && rt(w) == 12 && ra(w) & 3 == 2
}

/// `twi`, `tdi`, `tw` or `td`.
pub fn is_trap(w: u32) -> bool {
    matches!(op(w), 2 | 3) || (op(w) == 31 && matches!((w >> 1) & 0x3FF, 4 | 68))
}

/// An absolute call: `bla target`.
pub fn is_bla(w: u32) -> bool {
    op(w) == 18 && w & 3 == 3
}

/// A call: `bl`, `bla`, `bcl`, or a call through the link or count register.
pub fn is_call(w: u32) -> bool {
    w & 1 == 1 && (matches!(op(w), 16 | 18) || (op(w) == 19 && matches!((w >> 1) & 0x3FF, 16 | 528)))
}

/// The target of a relative `b`/`bl` at `at`, or `None` for any other instruction.
pub fn branch_target(w: u32, at: u64) -> Option<u64> {
    if op(w) != 18 || w & 2 != 0 {
        return None;
    }
    let mut li = (w & 0x03FF_FFFC) as i64;
    if li & 0x0200_0000 != 0 {
        li -= 0x0400_0000;
    }
    Some(at.wrapping_add(li as u64))
}

/// The target of a conditional branch at `at`.
pub fn bc_target(w: u32, at: u64) -> u64 {
    at.wrapping_add(d16(w & !3) as u64)
}

/// Whether `w` may set general register `r` (conservative: a load, an arithmetic or a logical
/// immediate, or an X-form with `r` as its target).
pub fn writes(w: u32, r: u32) -> bool {
    let o = op(w);
    if matches!(o, 7 | 8 | 12 | 13 | 14 | 15 | 32 | 33 | 34 | 35 | 40 | 41 | 42 | 43 | 58) {
        return rt(w) == r;
    }
    if (24..=31).contains(&o) {
        return ra(w) == r || (o == 31 && rt(w) == r);
    }
    false
}

/// A compare with an immediate: `cmpwi`/`cmpdi` or `cmplwi`/`cmpldi`, any field.
pub fn is_cmpi(w: u32) -> bool {
    matches!(op(w), 10 | 11)
}

/// A trap taken whatever the operands: `tdi`/`twi`/`td`/`tw` with all five conditions.
pub fn is_trap_always(w: u32) -> bool {
    is_trap(w) && rt(w) == 31
}

/// The condition register field a compare sets.
fn crf(w: u32) -> u32 {
    (w >> 23) & 7
}

// ---- the image, as the rules read it ------------------------------------------------------------

/// The reader of main store a rule reads code through: `n` bytes at a real address.
pub type Read<'a> = dyn Fn(u64, usize) -> Option<Vec<u8>> + 'a;

/// The functions a role's symbol names, and their words.
pub struct Code<'a> {
    pub functions: Vec<(u64, u64)>,
    read: &'a Read<'a>,
}

impl<'a> Code<'a> {
    pub fn new(functions: Vec<(u64, u64)>, read: &'a Read<'a>) -> Code<'a> {
        Code { functions, read }
    }

    /// The words of the function `(lo, hi)`.
    pub fn words(&self, (lo, hi): (u64, u64)) -> Result<Vec<u32>, RuleRefused> {
        let n = (hi.saturating_sub(lo) / 4) as usize;
        match (self.read)(lo, 4 * n) {
            Some(b) if b.len() >= 4 * n => {
                Ok(b.chunks_exact(4).take(n).map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect())
            }
            _ => Err(RuleRefused::new(format!("the function at {lo:#x} does not read"), vec![lo])),
        }
    }

    /// The one function the symbol names.
    pub fn sole(&self, symbol: &str) -> Result<(u64, u64), RuleRefused> {
        if self.functions.len() != 1 {
            return Err(RuleRefused::new(
                format!("{} functions named {symbol}, expected exactly 1", self.functions.len()),
                self.functions.iter().map(|(lo, _)| *lo).collect(),
            ));
        }
        Ok(self.functions[0])
    }
}

fn span(lo: u64, ws: &[u32], first: usize, last: usize) -> (u64, Vec<u32>) {
    (lo + 4 * first as u64, ws[first..=last].to_vec())
}

/// A call, or an unconditional relative or absolute branch.
fn transfers(w: u32) -> bool {
    op(w) == 18 || is_call(w)
}

/// Every word where a caller that has loaded the table of contents itself may enter the
/// function, by the shape of the code: there must be exactly one.
///
/// * A function with a TOC load is entered past its prologue's TOC load.  A TOC load right
///   before a call or a branch (`b`, `bl`, `bla`, a call through the link or count register) is
///   the target's TOC (a call, or a tail call), and one right after a call is the TOC restored
///   on its return: neither is a prologue, and neither counts.  A run of TOC loads counts once,
///   and the entry is the instruction after its last.  Leading words of any kind (zeros, the
///   descriptor's data) may come before the prologue.
/// * A leaf with no TOC load is entered at the first instruction of its code: a word whose
///   primary opcode is not 0, at the function's start or right after a word whose primary
///   opcode is 0 (zeros and the descriptor's length and flag words, which no instruction is),
///   before the first `blr`.  Leading data with words of opcode 0 among the words of other
///   opcodes gives more than one such word, and the function has no entry by shape.
pub fn entry_indexes(ws: &[u32]) -> Vec<usize> {
    let mut out = Vec::new();
    for i in 0..ws.len().saturating_sub(1) {
        if !is_toc_load(ws[i]) || is_toc_load(ws[i + 1]) || transfers(ws[i + 1]) {
            continue;
        }
        let mut first = i;
        while first > 0 && is_toc_load(ws[first - 1]) {
            first -= 1;
        }
        if first == 0 || !is_call(ws[first - 1]) {
            out.push(i + 1);
        }
    }
    if !out.is_empty() || ws.iter().any(|w| is_toc_load(*w)) {
        return out;
    }
    let end = ws.iter().position(|w| *w == BLR).unwrap_or(ws.len());
    (0..end).filter(|&i| op(ws[i]) != 0 && (i == 0 || op(ws[i - 1]) == 0)).collect()
}

/// The one entry [`entry_indexes`] finds in the function at `lo`; `None` when it finds none.
/// Refused, naming the candidates, when it finds more than one.
pub fn entry_index(ws: &[u32], lo: u64) -> Result<Option<usize>, RuleRefused> {
    let got = entry_indexes(ws);
    if got.len() > 1 {
        return Err(RuleRefused::new(
            format!("the function at {lo:#x} has {} entries by shape, expected exactly 1", got.len()),
            got.iter().map(|i| lo + 4 * *i as u64).collect(),
        ));
    }
    Ok(got.first().copied())
}

// ---- the rules ----------------------------------------------------------------------------------

/// What a rule is handed: the role's name, its function's name and its parameters.
pub struct RuleRole<'r> {
    pub name: &'r str,
    pub symbol: &'r str,
    pub params: &'r BTreeMap<String, i64>,
}

impl RuleRole<'_> {
    fn param(&self, key: &str) -> Result<i64, RuleRefused> {
        self.params
            .get(key)
            .copied()
            .ok_or_else(|| RuleRefused::new(format!("the rule's parameter {key} is not given"), Vec::new()))
    }

    fn window(&self, key: &str) -> Result<usize, RuleRefused> {
        Ok(self.param(key)?.max(0) as usize)
    }
}

type Rule = fn(&Code<'_>, &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused>;

/// The entry a caller uses after loading the table of contents itself: every word
/// [`entry_indexes`] finds (exactly one is the site).
fn rule_entry_past_toc(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    Ok(entry_indexes(&ws)
        .into_iter()
        .map(|i| Site::at(role.name, f.0 + 4 * i as u64, "entry_past_toc", span(f.0, &ws, i, i)))
        .collect())
}

/// At the entry past the TOC load: `ld rT,F(rA)` ; `lwz rT,0(rT)` ; `blr` -- the reader of a
/// word through a pointer at field F of the object in rA.  A field beyond a 16-bit displacement
/// is reached through a base register first: `addi` or `addis rB,rA,K` ; `ld rT,F(rB)` ;
/// `lwz rT,0(rT)` ; `blr`.  Register rA, field F plus the signed (and for addis shifted) K.
fn rule_vpd_reader(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    let Some(i) = entry_index(&ws, f.0)? else { return Ok(Vec::new()) };
    if i + 2 >= ws.len() {
        return Ok(Vec::new());
    }
    let (mut at, mut base, mut k) = (i, None, 0);
    if (is_addi(ws[i]) || op(ws[i]) == 15) && ra(ws[i]) != 0 {
        let shift = if is_addi(ws[i]) { 0 } else { 16 };
        (at, base, k) = (i + 1, Some(ws[i]), d16(ws[i]) << shift);
    }
    let get = |n: usize| ws.get(n).copied();
    let (w, nxt, ret) = (get(at), get(at + 1), get(at + 2));
    let fits = match (w, nxt, ret) {
        (Some(w), Some(nxt), Some(ret)) => {
            is_ld(w)
                && ra(w) != 0
                && rt(w) != 0
                && is_lwz(nxt)
                && ra(nxt) == rt(w)
                && rt(nxt) == rt(w)
                && d16(nxt) == 0
                && ret == BLR
                && base.map_or(true, |b| ra(w) == rt(b))
        }
        _ => false,
    };
    if !fits {
        let shown: Vec<String> = ws[i..(at + 3).min(ws.len())].iter().map(|x| format!("{x:08x}")).collect();
        return Err(RuleRefused::new(
            format!(
                "the entry {:#x} is {}, not [`addi` or `addis rB,rA,K` ;] `ld rT,F(rA)` ; `lwz rT,0(rT)` ; `blr`",
                f.0 + 4 * i as u64,
                shown.join(" ")
            ),
            Vec::new(),
        ));
    }
    let w = w.unwrap_or(0);
    let mut site = Site::at(role.name, f.0 + 4 * i as u64, "vpd_reader", span(f.0, &ws, i, at + 2));
    site.register = Some(base.map_or(ra(w), ra));
    site.field = Some(k + ds(w));
    Ok(vec![site])
}

/// A global reached through the table of contents and tested for null: `ld rX,D(r2)`, then
/// within `load_window` instructions (rX unchanged) `ld rY,0(rX)`, then within `test_window`
/// (rY unchanged) `cmpldi rY,0` with a `beq` right after.  The site is the `ld rY,0(rX)`;
/// register rX (the pointer to the cell), toc slot D.
fn rule_null_tested_global(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let (load_window, test_window) = (role.window("load_window")?, role.window("test_window")?);
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    let mut out = Vec::new();
    for (j, &w) in ws.iter().enumerate() {
        if !(is_ld(w) && ds(w) == 0 && ra(w) != 2) {
            continue;
        }
        let (rx, ry) = (ra(w), rt(w));
        let mut found = None;
        for k in (j.saturating_sub(load_window)..j).rev() {
            let p = ws[k];
            if is_ld(p) && ra(p) == 2 && rt(p) == rx {
                found = Some((ds(p), k));
                break;
            }
            if writes(p, rx) {
                break;
            }
        }
        let Some((slot, first)) = found else { continue };
        for k in j + 1..ws.len().min(j + 1 + test_window) {
            if is_cmpldi0(ws[k], ry) {
                if k + 1 < ws.len() && is_beq(ws[k + 1]) {
                    let mut s = Site::at(role.name, f.0 + 4 * j as u64, "null_tested_global", span(f.0, &ws, first, k + 1));
                    s.register = Some(rx);
                    s.toc_slot = Some(slot);
                    out.push(s);
                }
                break;
            }
            if writes(ws[k], ry) {
                break;
            }
        }
    }
    Ok(out)
}

/// A trap instruction followed by `blr`.
fn rule_trap_return(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    Ok((0..ws.len().saturating_sub(1))
        .filter(|&i| is_trap(ws[i]) && ws[i + 1] == BLR)
        .map(|i| Site::at(role.name, f.0 + 4 * i as u64, "trap_return", span(f.0, &ws, i, i + 1)))
        .collect())
}

/// A call the linker could not bind, made only when a global is not null: `ld rX,D(r2)`, then
/// within `guard_window` instructions `cmpldi rX,0` and a `beq` past the call, a `nop`, and the
/// absolute call `bla`.  The site is the `bla`; toc slot D (the global's).
fn rule_guarded_unbound_call(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let window = role.window("guard_window")?;
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    let mut out = Vec::new();
    for (j, &w) in ws.iter().enumerate() {
        if !is_bla(w) || j < 2 || ws[j - 1] != NOP {
            continue;
        }
        // from j - 2 down to j - window
        let low = j.saturating_sub(window);
        for k in (low..=j - 2).rev() {
            let p = ws[k];
            if !(is_ld(p) && ra(p) == 2) {
                continue;
            }
            let rx = rt(p);
            let between = k + 1..j - 1;
            let tested: Vec<usize> = between.clone().filter(|&m| is_cmpldi0(ws[m], rx)).collect();
            let skips: Vec<usize> = between
                .filter(|&m| is_beq(ws[m]) && bc_target(ws[m], f.0 + 4 * m as u64) > f.0 + 4 * j as u64)
                .collect();
            if let (Some(t), Some(s)) = (tested.first(), skips.last()) {
                if t < s {
                    let mut site = Site::at(role.name, f.0 + 4 * j as u64, "guarded_unbound_call", span(f.0, &ws, k, j));
                    site.toc_slot = Some(ds(p));
                    out.push(site);
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// A test of the environment-mode byte that, when it is zero, reads the IPL type: `lbz
/// rA,M(rB)` (M the mode byte's offset), then in order within `chain_window` instructions, with
/// unrelated instructions between: `cmpdi rA,0` (rA unchanged), `beq` on its field, `ld rY,0(rX)`, `lbz
/// rZ,Y(rY)` (Y the IPL type's offset), where rX holds what `ld rX,T(r2)` loaded: that load may
/// come anywhere after the `lbz` (a compiler may schedule it ahead of the compare), with rX not
/// set again before the `ld rY,0(rX)`.  The site is the `cmpdi`; register rA, pointer register
/// rB, toc slot T (the IPL parameters').
fn rule_mode_gate(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    #[derive(PartialEq)]
    enum Want {
        Cmp,
        Beq,
        Deref,
        Type,
    }
    let (mode, ipl_type) = (role.param("mode_byte")?, role.param("type_byte")?);
    let window = role.window("chain_window")?;
    let f = code.sole(role.symbol)?;
    let ws = code.words(f)?;
    let mut out = Vec::new();
    for (j, &a) in ws.iter().enumerate() {
        if !(is_lbz(a) && d16(a) == mode) {
            continue;
        }
        let r = rt(a);
        let (mut want, mut cmp_at, mut field, mut slot, mut pointer) = (Want::Cmp, 0, 0, 0i64, 0u32);
        // register -> the TOC slot it was loaded from
        let mut toc: BTreeMap<u32, i64> = BTreeMap::new();
        for k in j + 1..ws.len().min(j + 1 + window) {
            let w = ws[k];
            if want == Want::Cmp && is_cmpdi0(w, r) {
                (want, cmp_at, field) = (Want::Beq, k, crf(w));
                continue;
            }
            if want == Want::Beq && is_beq(w) && ra(w) >> 2 == field {
                want = Want::Deref;
                continue;
            }
            if want == Want::Deref && is_ld(w) && ds(w) == 0 && toc.contains_key(&ra(w)) {
                (want, slot, pointer) = (Want::Type, toc[&ra(w)], rt(w));
                continue;
            }
            if want == Want::Type && is_lbz(w) && ra(w) == pointer && d16(w) == ipl_type {
                let mut s = Site::at(role.name, f.0 + 4 * cmp_at as u64, "mode_gate", span(f.0, &ws, j, cmp_at));
                s.register = Some(r);
                s.pointer_register = Some(ra(a));
                s.toc_slot = Some(slot);
                out.push(s);
                break;
            }
            if matches!(want, Want::Cmp | Want::Beq) && writes(w, r) {
                break;
            }
            if want == Want::Type && writes(w, pointer) {
                break;
            }
            toc.retain(|x, _| !writes(w, *x));
            if is_ld(w) && ra(w) == 2 {
                toc.insert(rt(w), ds(w));
            }
        }
    }
    Ok(out)
}

/// The one form of an overloaded function the others forward to: every relative `b` or `bl`
/// from one function the symbol names into another lands at the same address, which must be
/// that function's entry past its TOC load.  A symbol that names one function only is that
/// function's entry past its TOC load.
fn rule_forwarded_entry(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let fns = &code.functions;
    if fns.is_empty() {
        return Err(RuleRefused::new(format!("no function named {}", role.symbol), Vec::new()));
    }
    if fns.len() == 1 {
        return rule_entry_past_toc(code, role);
    }
    let mut words = Vec::new();
    for f in fns {
        words.push(code.words(*f)?);
    }
    // target -> the index of the function it lands in (the first seen)
    let mut targets: BTreeMap<u64, usize> = BTreeMap::new();
    for (fi, f) in fns.iter().enumerate() {
        for (i, &w) in words[fi].iter().enumerate() {
            let Some(t) = branch_target(w, f.0 + 4 * i as u64) else { continue };
            for (oi, other) in fns.iter().enumerate() {
                if oi != fi && other.0 <= t && t < other.1 {
                    targets.entry(t).or_insert(oi);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (&t, &oi) in &targets {
        let (f, ws) = (fns[oi], &words[oi]);
        let i = entry_index(ws, f.0)?;
        if i.map(|i| f.0 + 4 * i as u64) != Some(t) {
            return Err(RuleRefused::new(
                format!("a form forwards to {t:#x}, which is not the entry past the TOC load of the function at {:#x}", f.0),
                targets.keys().copied().collect(),
            ));
        }
        let i = i.unwrap_or(0);
        out.push(Site::at(role.name, t, "forwarded_entry", span(f.0, ws, i, i)));
    }
    Ok(out)
}

/// The immediate a compare tests against (signed for `cmpwi`/`cmpdi`).
fn cmpi_value(w: u32) -> i64 {
    if op(w) == 11 {
        d16(w)
    } else {
        (w & 0xFFFF) as i64
    }
}

/// The test of the environment mode that chooses between building the simulator's object and
/// the hardware path, and the value the hardware mode presents to it.
///
/// A compare of rX with an immediate I (`cmpwi`/`cmpdi`, or their logical forms), where rX
/// holds the environment-mode byte or a call's answer: going back from the compare within
/// `source_window` instructions, the last instruction that sets rX is `lbz rX,M(rB)` (M the
/// mode byte's offset) or a call (then rX must be r3, its result).  Within `test_window`
/// instructions after the compare, the first conditional branch on its field tests the equal
/// bit (`beq` or `bne`), and it is taken forward, to the simulator's path: within
/// `alloc_window` instructions of the target, an absolute call (`bla`) whose result is tested
/// for null -- `cmpldi r3,0` and a `beq` on that field, within `null_window` instructions of the
/// call: a new object built.  The hardware path is the fall-through, so the value the hardware
/// mode presents is the one under which the branch is not taken: I when it is `bne` (rX equal
/// to I), I + 1 when it is `beq` (rX other than I: for I = 0 a non-zero answer, 1).
///
/// The site is the compare: register rX, `value` as above, pointer register rB (the inline
/// byte's form only).
fn rule_simulator_choice(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let mode = role.param("mode_byte")?;
    let (source_window, test_window) = (role.window("source_window")?, role.window("test_window")?);
    let (alloc_window, null_window) = (role.window("alloc_window")?, role.window("null_window")?);
    let f = code.sole(role.symbol)?;
    let lo = f.0;
    let ws = code.words(f)?;
    let mut out = Vec::new();
    for (j, &c) in ws.iter().enumerate() {
        if !is_cmpi(c) {
            continue;
        }
        let (r, field) = (ra(c), crf(c));
        let (mut source, mut pointer) = (None, None);
        for k in (j.saturating_sub(source_window)..j).rev() {
            let p = ws[k];
            if is_call(p) {
                source = (r == 3).then_some(k);
                break;
            }
            if is_lbz(p) && rt(p) == r {
                if d16(p) == mode {
                    (source, pointer) = (Some(k), Some(ra(p)));
                }
                break;
            }
            if writes(p, r) {
                break;
            }
        }
        let Some(source) = source else { continue };
        let mut branch = None;
        for (k, &w) in ws.iter().enumerate().take(j + 1 + test_window).skip(j + 1) {
            if is_cmpi(w) && crf(w) == field {
                break; // the field is set again first
            }
            if op(w) == 16 && ra(w) >> 2 == field {
                branch = Some(k);
                break;
            }
        }
        let Some(branch) = branch else { continue };
        let w = ws[branch];
        let bo = rt(w) & 0x1C;
        if ra(w) & 3 != 2 || w & 3 != 0 || !matches!(bo, 0x0C | 0x04) {
            continue; // not a plain test of the equal bit
        }
        let t = (bc_target(w, lo + 4 * branch as u64).wrapping_sub(lo) as i64) / 4;
        if !((branch as i64) < t && t < ws.len() as i64) || !builds_an_object(&ws, t as usize, alloc_window, null_window) {
            continue;
        }
        let imm = cmpi_value(c);
        let value = (if bo == 0x0C { imm + 1 } else { imm }) as u64 & M64;
        let mut s = Site::at(role.name, lo + 4 * j as u64, "simulator_choice", span(lo, &ws, source, branch));
        s.register = Some(r);
        s.value = Some(value);
        s.pointer_register = pointer;
        out.push(s);
    }
    Ok(out)
}

/// Whether, within `alloc_window` instructions from `t`, an absolute call's result (r3) is
/// tested for null: `cmpldi crN,r3,0` and then a `beq` on crN, both within `null_window`
/// instructions of the call, with r3 not set between the call and the test.
fn builds_an_object(ws: &[u32], t: usize, alloc_window: usize, null_window: usize) -> bool {
    for a in t..ws.len().min(t + alloc_window) {
        if !is_bla(ws[a]) {
            continue;
        }
        let end = ws.len().min(a + 1 + null_window);
        for k in a + 1..end {
            let w = ws[k];
            if is_cmpldi0(w, 3) {
                let field = crf(w);
                return ws[k + 1..end].iter().any(|x| is_beq(*x) && ra(*x) >> 2 == field);
            }
            if writes(w, 3) || is_call(w) {
                return false;
            }
        }
        return false;
    }
    false
}

/// The registers a call does not preserve.
fn volatile(r: u32) -> bool {
    r == 0 || (3..=12).contains(&r)
}

/// `or rX,rX,rX` (`mr rX,rX`).
fn is_self_move(w: u32) -> bool {
    op(w) == 31 && (w >> 1) & 0x3FF == 444 && rt(w) == ra(w) && ra(w) == (w >> 11) & 31
}

/// The index of the last instruction before `end`, within `window` instructions, that may set
/// `r`, and whether a call lies between it and `end`; `(None, ..)` when there is none.
fn last_writer(ws: &[u32], end: usize, r: u32, window: usize) -> (Option<usize>, bool) {
    let mut called = false;
    for k in (end.saturating_sub(window)..end).rev() {
        if is_self_move(ws[k]) {
            continue; // `mr rX,rX` (a priority hint) leaves rX as it was
        }
        if writes(ws[k], r) {
            return (Some(k), called);
        }
        called = called || is_call(ws[k]);
    }
    (None, called)
}

/// The value `r` holds at `end`, set by `lis` (optionally followed by `ori` of the same
/// register) or `li`; `None` when another instruction sets it.
fn constant(ws: &[u32], end: usize, r: u32, window: usize) -> Option<u64> {
    let mut k = last_writer(ws, end, r, window).0?;
    let mut w = ws[k];
    let mut low = 0u64;
    if op(w) == 24 && ra(w) == r && rt(w) == r {
        // ori r,r,imm after a lis
        low = (w & 0xFFFF) as u64;
        k = last_writer(ws, k, r, window).0?;
        w = ws[k];
        if !(op(w) == 15 && ra(w) == 0) {
            return None;
        }
    }
    if op(w) == 15 && ra(w) == 0 {
        return Some(((d16(w) << 16) as u64 | low) & M64);
    }
    if op(w) == 14 && ra(w) == 0 && low == 0 {
        return Some(d16(w) as u64);
    }
    None
}

/// What the assertion branch at `k` (a branch to a trap-always) tests: the compare that sets
/// its field, the value loaded through a global and the limit it is held to, each found going
/// back from its use within `window` instructions.  Returns (field
/// displacement, toc slot, toc, limit); refused when any of them does not follow from the code.
fn checked_value(ws: &[u32], lo: u64, k: usize, window: usize) -> Result<(i64, i64, u64, u64), RuleRefused> {
    let x = ws[k];
    let at = lo + 4 * k as u64;
    let refuse = |why: String| Err(RuleRefused::new(format!("the assertion at {at:#x}: {why}"), vec![at]));
    let (field, bit) = (ra(x) >> 2, ra(x) & 3);
    if rt(x) & 0x1C != 0x0C || bit > 1 {
        return refuse("its branch is not taken on greater-than or less-than".into());
    }
    let c_at = (k.saturating_sub(window)..k).rev().find(|&m| {
        let w = ws[m];
        matches!(op(w), 10 | 11 | 31) && crf(w) == field && (op(w) != 31 || matches!((w >> 1) & 0x3FF, 0 | 32))
    });
    let Some(c_at) = c_at else { return refuse("no compare sets the field its branch tests".into()) };
    let c = ws[c_at];
    let (value_reg, limit);
    if op(c) == 31 {
        let (a, b) = (ra(c), (c >> 11) & 31);
        let limit_reg;
        (value_reg, limit_reg) = if bit == 1 { (a, b) } else { (b, a) };
        match constant(ws, c_at, limit_reg, window) {
            Some(l) => limit = l,
            None => return refuse(format!("the limit (r{limit_reg}) is not a constant the code loads")),
        }
    } else {
        if bit != 1 {
            return refuse("a compare with an immediate that traps when less".into());
        }
        value_reg = ra(c);
        limit = if op(c) == 10 { (c & 0xFFFF) as u64 } else { d16(c) as u64 };
    }
    let logical = op(c) == 10 || (op(c) == 31 && (c >> 1) & 0x3FF == 32);
    if !logical && limit >> 63 != 0 {
        return refuse("a negative limit".into());
    }
    let load_at = last_writer(ws, c_at, value_reg, window).0;
    let w = load_at.map_or(0, |i| ws[i]);
    if !((op(w) == 58 && w & 3 == 2) || op(w) == 32) {
        return refuse(format!("the value compared (r{value_reg}) is not a word loaded through a pointer"));
    }
    let load_at = load_at.unwrap_or(0);
    let (disp, base) = (if op(w) == 58 { ds(w) } else { d16(w) }, ra(w));
    let (got_at, called) = last_writer(ws, load_at, base, window);
    let g = got_at.map_or(0, |i| ws[i]);
    if !(is_ld(g) && ra(g) == 2) {
        return refuse(format!("the pointer (r{base}) is not a global loaded from the table of contents"));
    }
    if called && volatile(base) {
        return refuse(format!("the pointer (r{base}) does not survive a call before its use"));
    }
    let toc_at = last_writer(ws, got_at.unwrap_or(0), 2, window).0;
    let t = toc_at.map_or(0, |i| ws[i]);
    if !(op(t) == 15 && rt(t) == 2 && ra(t) == 0) {
        return refuse("the table of contents it reads is not set by `lis r2`".into());
    }
    Ok((disp, ds(g), (d16(t) << 16) as u64, limit))
}

/// A check the guest makes only in the simulator mode: a test of the environment-mode byte
/// whose branch, taken in the hardware mode, goes past an assertion -- a conditional branch to a
/// trap taken whatever its operands, both between the test's branch and its target.
///
/// `lbz rA,M(rB)` (M the mode byte's offset); within `test_window` instructions, rA unchanged,
/// a compare of rA with an immediate I (`cmpwi`/`cmpdi`); the first conditional branch on its
/// field, within `test_window` instructions of the compare, tests the equal bit and is taken
/// forward to T, within `guard_window` instructions; between that branch and T, a conditional
/// branch to a trap-always instruction that is itself between the branch and T.  The simulator
/// mode (rA = 0) falls through to the check; the hardware mode's value is the one under which
/// the branch is taken: I + 1 when it is `bne` (rA other than I), I when it is `beq`.
///
/// What the assertion holds to its limit is read off the code too: the compare that sets the
/// field its branch tests (the branch taken on greater-than, or less-than with the operands the
/// other way round); the limit, a constant (`lis` [`ori`], `li`, or the compare's immediate);
/// the value, a word loaded (`lwa`/`lwz` at displacement D) through a pointer that is a global
/// loaded from the table of contents (`ld rP,S(r2)`, with r2 set by `lis r2`), each found going
/// back from its use within `operand_window` instructions.  A candidate whose assertion does
/// not read this way is refused, never guessed at.
///
/// The site is the compare: register rA, pointer register rB, `value` as above; `field` D,
/// `toc_slot` S, `toc` the table of contents' address, `limit` the limit.
fn rule_simulator_mode_check(code: &Code<'_>, role: &RuleRole<'_>) -> Result<Vec<Site>, RuleRefused> {
    let mode = role.param("mode_byte")?;
    let (test_window, guard_window) = (role.window("test_window")?, role.window("guard_window")?);
    let operand_window = role.window("operand_window")?;
    let f = code.sole(role.symbol)?;
    let lo = f.0;
    let ws = code.words(f)?;
    let mut out = Vec::new();
    for (j, &a) in ws.iter().enumerate() {
        if !(is_lbz(a) && d16(a) == mode) {
            continue;
        }
        let r = rt(a);
        let mut cmp_at = None;
        for (k, &w) in ws.iter().enumerate().take(j + 1 + test_window).skip(j + 1) {
            if op(w) == 11 && ra(w) == r {
                cmp_at = Some(k);
                break;
            }
            if writes(w, r) {
                break;
            }
        }
        let Some(cmp_at) = cmp_at else { continue };
        let c = ws[cmp_at];
        let field = crf(c);
        let mut branch = None;
        for (k, &w) in ws.iter().enumerate().take(cmp_at + 1 + test_window).skip(cmp_at + 1) {
            if is_cmpi(w) && crf(w) == field {
                break;
            }
            if op(w) == 16 && ra(w) >> 2 == field {
                branch = Some(k);
                break;
            }
        }
        let Some(branch) = branch else { continue };
        let w = ws[branch];
        let bo = rt(w) & 0x1C;
        if ra(w) & 3 != 2 || w & 3 != 0 || !matches!(bo, 0x0C | 0x04) {
            continue; // not a plain test of the equal bit
        }
        let t = (bc_target(w, lo + 4 * branch as u64).wrapping_sub(lo) as i64) / 4;
        if !((branch as i64) < t && t <= ws.len().min(branch + guard_window) as i64) {
            continue;
        }
        let t = t as usize;
        let mut assertion = None;
        for k in branch + 1..t {
            let x = ws[k];
            if op(x) == 16 && x & 3 == 0 {
                let tt = (bc_target(x, lo + 4 * k as u64).wrapping_sub(lo) as i64) / 4;
                if (branch as i64) < tt && tt < t as i64 && is_trap_always(ws[tt as usize]) {
                    assertion = Some(k);
                    break;
                }
            }
        }
        let Some(assertion) = assertion else { continue };
        let (disp, slot, toc, limit) = checked_value(&ws, lo, assertion, operand_window)?;
        let imm = d16(c);
        let value = (if bo == 0x0C { imm } else { imm + 1 }) as u64;
        let mut s = Site::at(role.name, lo + 4 * cmp_at as u64, "simulator_mode_check", span(lo, &ws, j, branch));
        s.register = Some(r);
        s.pointer_register = Some(ra(a));
        s.value = Some(value);
        s.field = Some(disp);
        s.toc_slot = Some(slot);
        s.toc = Some(toc);
        s.limit = Some(limit);
        out.push(s);
    }
    Ok(out)
}

/// Every rule, by the name a role gives it.
pub const RULES: [(&str, Rule); 9] = [
    ("entry_past_toc", rule_entry_past_toc),
    ("vpd_reader", rule_vpd_reader),
    ("null_tested_global", rule_null_tested_global),
    ("trap_return", rule_trap_return),
    ("guarded_unbound_call", rule_guarded_unbound_call),
    ("mode_gate", rule_mode_gate),
    ("forwarded_entry", rule_forwarded_entry),
    ("simulator_choice", rule_simulator_choice),
    ("simulator_mode_check", rule_simulator_mode_check),
];

/// The parameters each rule needs from the role table.
pub const PARAMETERS: [(&str, &[&str]); 5] = [
    ("null_tested_global", &["load_window", "test_window"]),
    ("guarded_unbound_call", &["guard_window"]),
    ("mode_gate", &["mode_byte", "type_byte", "chain_window"]),
    ("simulator_choice", &["mode_byte", "source_window", "test_window", "alloc_window", "null_window"]),
    ("simulator_mode_check", &["mode_byte", "test_window", "guard_window", "operand_window"]),
];

/// Whether `rule` is one of [`RULES`].
pub fn is_rule(rule: &str) -> bool {
    RULES.iter().any(|(n, _)| *n == rule)
}

/// The names of every rule, sorted.
pub fn rule_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = RULES.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    names
}

/// The parameters `rule` needs.
pub fn parameters(rule: &str) -> &'static [&'static str] {
    PARAMETERS.iter().find(|(n, _)| *n == rule).map_or(&[], |(_, p)| p)
}

/// The one site `role`'s rule finds in `functions`.  Refused on none or more.
pub fn apply(role: &RuleRole<'_>, rule: &str, functions: Vec<(u64, u64)>, read: &Read<'_>) -> Result<Site, RuleRefused> {
    let Some((_, f)) = RULES.iter().find(|(n, _)| *n == rule) else {
        return Err(RuleRefused::new(format!("no rule {rule}"), Vec::new()));
    };
    let code = Code::new(functions, read);
    let mut got = f(&code, role)?;
    if got.len() != 1 {
        return Err(RuleRefused::new(
            format!("rule {rule} found {} site(s), expected exactly 1", got.len()),
            got.iter().map(|s| s.real).collect(),
        ));
    }
    Ok(got.remove(0))
}

#[cfg(test)]
mod tests;
