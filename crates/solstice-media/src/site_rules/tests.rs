//! The site rules on synthetic code: each finds its one site and reads its operands, and each
//! refuses -- naming the role and the candidates -- when it finds none or more than one.

use std::collections::BTreeMap;

use super::*;
use crate::profile::{derive_linked, Kind, PlacedImage, Profile, ProfileError, Resolver, Role};

const TRAP: u32 = 0x7FE0_0008; // tw 31,0,0

fn lis_r2(imm: i32) -> u32 {
    (15 << 26) | (2 << 21) | (imm as u32 & 0xFFFF)
}

fn oris_r2_r13(imm: u32) -> u32 {
    (25 << 26) | (13 << 21) | (2 << 16) | (imm & 0xFFFF)
}

fn ld(rt: u32, d: i32, ra: u32) -> u32 {
    (58 << 26) | (rt << 21) | (ra << 16) | (d as u32 & 0xFFFC)
}

fn lwz(rt: u32, d: i32, ra: u32) -> u32 {
    (32 << 26) | (rt << 21) | (ra << 16) | (d as u32 & 0xFFFF)
}

fn lbz(rt: u32, d: i32, ra: u32) -> u32 {
    (34 << 26) | (rt << 21) | (ra << 16) | (d as u32 & 0xFFFF)
}

fn li(rt: u32, v: i32) -> u32 {
    (14 << 26) | (rt << 21) | (v as u32 & 0xFFFF)
}

fn addi(rt: u32, ra: u32, v: i32) -> u32 {
    (14 << 26) | (rt << 21) | (ra << 16) | (v as u32 & 0xFFFF)
}

fn addis(rt: u32, ra: u32, v: i32) -> u32 {
    (15 << 26) | (rt << 21) | (ra << 16) | (v as u32 & 0xFFFF)
}

fn cmpldi0(ra: u32) -> u32 {
    (10 << 26) | (1 << 21) | (ra << 16)
}

fn cmpdi0(ra: u32) -> u32 {
    (11 << 26) | (1 << 21) | (ra << 16)
}

fn beq(off: i32) -> u32 {
    (16 << 26) | (12 << 21) | (2 << 16) | (off as u32 & 0xFFFC)
}

fn bne(off: i32) -> u32 {
    (16 << 26) | (4 << 21) | (2 << 16) | (off as u32 & 0xFFFC)
}

fn bla(target: u32) -> u32 {
    (18 << 26) | (target & 0x03FF_FFFC) | 3
}

fn bl(off: i64) -> u32 {
    (18 << 26) | (off as u32 & 0x03FF_FFFC) | 1
}

fn b(off: i64) -> u32 {
    (18 << 26) | (off as u32 & 0x03FF_FFFC)
}

/// Functions laid out one after another from 0x1000, each in an object.
struct Image {
    mem: Vec<u8>,
    rows: Vec<(String, u64, u64, String)>,
}

impl Image {
    fn new(functions: &[(&str, Vec<u32>)]) -> Image {
        Image::in_objects(&functions.iter().map(|(n, w)| (*n, w.clone(), "80900701")).collect::<Vec<_>>())
    }

    fn in_objects(functions: &[(&str, Vec<u32>, &str)]) -> Image {
        let mut img = Image { mem: vec![0; 0x10000], rows: Vec::new() };
        let mut at = 0x1000u64;
        for (name, words, obj) in functions {
            img.put(at, words);
            img.rows.push((name.to_string(), at, at + 4 * words.len() as u64, obj.to_string()));
            at += 4 * words.len() as u64 + 0x100;
        }
        img
    }

    fn put(&mut self, at: u64, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            let a = at as usize + 4 * i;
            self.mem[a..a + 4].copy_from_slice(&w.to_be_bytes());
        }
    }

    fn start(&self, name: &str) -> u64 {
        self.rows.iter().find(|r| r.0 == name).map(|r| r.1).unwrap()
    }
}

impl PlacedImage for Image {
    fn ranges(&self, prefix: &str) -> Vec<(u64, u64, Option<String>)> {
        self.rows.iter().filter(|r| r.0.starts_with(prefix)).map(|r| (r.1, r.2, Some(r.3.clone()))).collect()
    }

    fn read(&self, real: u64, n: usize) -> Option<Vec<u8>> {
        self.mem.get(real as usize..real as usize + n).map(<[u8]>::to_vec)
    }
}

fn role_of(kind: &str, symbol: &str, rule: &str, params: &[(&str, i64)]) -> String {
    let params: Vec<String> = params.iter().map(|(k, v)| format!("{k} = {v}")).collect();
    format!(
        "[roles.\"test.role\"]\nkind = \"{kind}\"\nsymbol = \"{symbol}\"\nrule = \"{rule}\"\nparams = {{ {} }}\n",
        params.join(", ")
    )
}

fn profile(rule: &str, symbol: &str, params: &[(&str, i64)]) -> Profile {
    Profile::from_text(&role_of("site", symbol, rule, params), "test.toml").unwrap()
}

fn resolve_with(img: &Image, rule: &str, symbol: &str, params: &[(&str, i64)]) -> Result<Site, ProfileError> {
    let p = profile(rule, symbol, params);
    let mut r = Resolver::new(&p, img);
    r.found("test.role").cloned()
}

fn resolve(img: &Image, rule: &str, params: &[(&str, i64)]) -> Site {
    resolve_with(img, rule, "fn", params).unwrap()
}

/// The refusal, which names the role first and contains each of `parts`.
fn refused_with(img: &Image, rule: &str, symbol: &str, params: &[(&str, i64)], parts: &[&str]) -> String {
    let e = resolve_with(img, rule, symbol, params).unwrap_err().0;
    assert!(e.starts_with("test.role: "), "{e}");
    for part in parts {
        assert!(e.contains(part), "{part:?} not in {e}");
    }
    e
}

fn refused(img: &Image, rule: &str, params: &[(&str, i64)], parts: &[&str]) -> String {
    refused_with(img, rule, "fn", params, parts)
}

// ---- entry_past_toc -----------------------------------------------------------------------------

#[test]
fn the_entry_is_the_instruction_after_the_toc_load_past_leading_words() {
    let img = Image::new(&[("fn", vec![0, 0, lis_r2(0x8033), ld(6, 0x10, 3), BLR])]);
    let s = resolve(&img, "entry_past_toc", &[]);
    assert_eq!(s.real, img.start("fn") + 12);
    assert_eq!(s.span, (s.real, vec![ld(6, 0x10, 3)]));
    assert_eq!((s.rule, s.operands()), ("entry_past_toc", String::new()));
}

#[test]
fn the_entry_follows_a_toc_load_from_r13() {
    let img = Image::new(&[("fn", vec![oris_r2_r13(0xC), ld(6, 0x10, 3), BLR])]);
    assert_eq!(resolve(&img, "entry_past_toc", &[]).real, img.start("fn") + 4);
}

#[test]
fn a_leaf_without_a_toc_load_is_entered_at_its_first_instruction() {
    let img = Image::new(&[("fn", vec![0, ld(6, 0x10, 3), BLR])]);
    assert_eq!(resolve(&img, "entry_past_toc", &[]).real, img.start("fn") + 4);
}

#[test]
fn a_toc_load_for_a_call_or_after_one_is_not_the_prologue() {
    // the prologue, then the callee's TOC before a call, the TOC restored after it, and the
    // target's TOC before a tail call: one entry, past the prologue
    let words = vec![0, lis_r2(1), ld(6, 0x10, 3), lis_r2(7), bla(0xFF00_4000), lis_r2(1), NOP, lis_r2(9), b(0x100)];
    let img = Image::new(&[("fn", words)]);
    assert_eq!(resolve(&img, "entry_past_toc", &[]).real, img.start("fn") + 8);
}

#[test]
fn a_run_of_toc_loads_is_one_prologue() {
    let img = Image::new(&[("fn", vec![lis_r2(1), oris_r2_r13(2), ld(6, 0x10, 3), BLR])]);
    assert_eq!(resolve(&img, "entry_past_toc", &[]).real, img.start("fn") + 8);
}

#[test]
fn two_prologues_by_shape_are_refused_and_both_named() {
    let img = Image::new(&[("fn", vec![lis_r2(1), NOP, BLR, lis_r2(1), NOP, BLR])]);
    let lo = img.start("fn");
    refused(&img, "entry_past_toc", &[], &["found 2 site(s)", &format!("candidates: {:#x}, {:#x}", lo + 4, lo + 16)]);
}

#[test]
fn a_leaf_with_leading_data_is_not_entered_at_a_data_word() {
    // a descriptor's words (some of primary opcode 0, some not) ahead of the code, no TOC
    // load: the code's first word is not the only candidate, and the leaf has no entry by shape
    let mut words = vec![0x0000_D4E3, 0x0604_0522, 0x2800_D994, 0x0000_0000, 0x0000_0778];
    words.extend([ld(6, 0x10, 3), BLR]);
    let img = Image::new(&[("fn", words)]);
    let lo = img.start("fn");
    refused(&img, "entry_past_toc", &[], &["found 2 site(s)", &format!("candidates: {:#x}, {:#x}", lo + 4, lo + 20)]);
}

#[test]
fn a_leaf_entry_ignores_what_follows_its_return() {
    // the words after the `blr` (a traceback table) are not an entry
    let img = Image::new(&[("fn", vec![0, ld(6, 0x10, 3), BLR, 0, 0x2000_C000, 0x1234_5678])]);
    assert_eq!(resolve(&img, "entry_past_toc", &[]).real, img.start("fn") + 4);
}

#[test]
fn an_empty_function_has_no_entry() {
    let img = Image::new(&[("fn", vec![0, 0, 0])]);
    refused(&img, "entry_past_toc", &[], &["found 0 site(s)", "candidates: none"]);
}

#[test]
fn two_functions_of_the_name_are_refused() {
    let img = Image::new(&[("fn_a", vec![lis_r2(1), BLR]), ("fn_b", vec![lis_r2(1), BLR])]);
    let e = refused(&img, "entry_past_toc", &[], &["2 functions named fn, expected exactly 1"]);
    assert!(e.contains(&format!("{:#x}", img.start("fn_a"))) && e.contains(&format!("{:#x}", img.start("fn_b"))));
}

#[test]
fn no_function_of_the_name_is_refused() {
    let img = Image::new(&[("other", vec![lis_r2(1), BLR])]);
    refused(&img, "entry_past_toc", &[], &["0 functions named fn", "no function"]);
}

#[test]
fn a_function_that_does_not_read_is_refused() {
    let mut img = Image::new(&[("fn", vec![lis_r2(1), BLR])]);
    img.rows[0].2 = 0x2_0000;
    refused(&img, "entry_past_toc", &[], &["the function at 0x1000 does not read"]);
}

// ---- vpd_reader ---------------------------------------------------------------------------------

#[test]
fn the_vpd_reader_gives_its_register_and_field() {
    let img = Image::new(&[("fn", vec![0, 0, lis_r2(0x8033), ld(3, 0x2440, 3), lwz(3, 0, 3), BLR])]);
    let s = resolve(&img, "vpd_reader", &[]);
    assert_eq!((s.real, s.register, s.field), (img.start("fn") + 12, Some(3), Some(0x2440)));
    assert_eq!(s.operands(), "register r3, field 0x2440");
}

#[test]
fn a_vpd_reader_through_a_base_register_gives_the_whole_field() {
    // a field beyond a 16-bit displacement: addi r3,r3,0x730 ; ld r3,0x7ff0(r3)
    let img =
        Image::new(&[("fn", vec![0, 0, lis_r2(0x8042), addi(3, 3, 0x730), ld(3, 0x7FF0, 3), lwz(3, 0, 3), BLR])]);
    let s = resolve(&img, "vpd_reader", &[]);
    assert_eq!((s.real, s.register, s.field), (img.start("fn") + 12, Some(3), Some(0x8720)));
    assert_eq!(s.span.1.len(), 4);
}

#[test]
fn a_vpd_reader_whose_load_is_not_through_the_base_register_is_refused() {
    let img = Image::new(&[("fn", vec![lis_r2(1), addi(4, 3, 0x730), ld(3, 0x7FF0, 3), lwz(3, 0, 3), BLR])]);
    refused(&img, "vpd_reader", &[], &["not [`addi` or `addis rB,rA,K` ;] `ld rT,F(rA)`"]);
}

#[test]
fn a_vpd_reader_with_an_unshifted_base_sign_extends_both_displacements() {
    for (base, field) in [(0x1234, 0x1200), (-0x1234, 0x1200), (0x1234, -0x1200), (-0x8000, -0x8000), (0x7fff, 0x7ffc)] {
        let img = Image::new(&[("fn", vec![lis_r2(1), addi(9, 7, base), ld(5, field, 9), lwz(5, 0, 5), BLR])]);
        let s = resolve(&img, "vpd_reader", &[]);
        assert_eq!(
            (s.real, s.register, s.field),
            (img.start("fn") + 4, Some(7), Some(i64::from(base) + i64::from(field)))
        );
        assert_eq!(s.span.1.len(), 4);
    }
}

#[test]
fn a_vpd_reader_with_a_shifted_base_sign_extends_before_shifting() {
    for (high, low) in [(3, 0x1240), (-3, 0x1240), (3, -0x1240), (-0x8000, -0x8000), (0x7fff, 0x7ffc)] {
        let img = Image::new(&[("fn", vec![lis_r2(1), addis(9, 7, high), ld(5, low, 9), lwz(5, 0, 5), BLR])]);
        let s = resolve(&img, "vpd_reader", &[]);
        assert_eq!(
            (s.real, s.register, s.field),
            (img.start("fn") + 4, Some(7), Some((i64::from(high) << 16) + i64::from(low)))
        );
        assert_eq!(s.span.1.len(), 4);
    }
}

#[test]
fn an_adjusted_vpd_reader_requires_the_register_chain_and_object_base() {
    for adjust in [addi as fn(u32, u32, i32) -> u32, addis] {
        for words in [
            vec![lis_r2(1), adjust(9, 7, 3), ld(5, 0x1240, 7), lwz(5, 0, 5), BLR],
            vec![lis_r2(1), adjust(9, 0, 3), ld(5, 0x1240, 9), lwz(5, 0, 5), BLR],
            vec![lis_r2(1), adjust(0, 7, 3), ld(5, 0x1240, 0), lwz(5, 0, 5), BLR],
            vec![lis_r2(1), adjust(9, 7, 3), ld(5, 0x1240, 9), lwz(6, 0, 5), BLR],
            vec![lis_r2(1), adjust(9, 7, 3), ld(5, 0x1240, 9), lwz(5, 4, 5), BLR],
            vec![lis_r2(1), adjust(9, 7, 3), ld(0, 0x1240, 9), lwz(0, 0, 0), BLR],
            vec![lis_r2(1), adjust(9, 7, 3), ld(5, 0x1240, 9) | 1, lwz(5, 0, 5), BLR],
            vec![lis_r2(1), adjust(9, 7, 3), ld(5, 0x1240, 9), lwz(5, 0, 5), NOP],
        ] {
            refused(&Image::new(&[("fn", words)]), "vpd_reader", &[], &["not [`addi` or `addis"]);
        }
    }
}

#[test]
fn a_direct_vpd_reader_requires_an_object_base_and_dereference_register() {
    for words in [
        vec![lis_r2(1), ld(5, 0x1240, 0), lwz(5, 0, 5), BLR],
        vec![lis_r2(1), ld(0, 0x1240, 7), lwz(0, 0, 0), BLR],
    ] {
        refused(&Image::new(&[("fn", words)]), "vpd_reader", &[], &["not [`addi` or `addis"]);
    }
}

#[test]
fn a_shifted_vpd_reader_can_be_a_leaf_without_a_toc_load() {
    let img = Image::new(&[("fn", vec![0, 0, addis(11, 8, 4), ld(6, -0x1200, 11), lwz(6, 0, 6), BLR])]);
    let s = resolve(&img, "vpd_reader", &[]);
    assert_eq!((s.real, s.register, s.field), (img.start("fn") + 8, Some(8), Some(0x3ee00)));
}

#[test]
fn two_shifted_vpd_reader_entries_are_refused() {
    let entry = vec![lis_r2(1), addis(9, 7, 3), ld(5, 0x1240, 9), lwz(5, 0, 5), BLR];
    let words = [entry.clone(), entry].concat();
    refused(&Image::new(&[("fn", words)]), "vpd_reader", &[], &["2 entries by shape"]);
}

#[test]
fn a_vpd_reader_with_no_entry_or_two_is_refused() {
    refused(&Image::new(&[("fn", vec![0, 0, 0])]), "vpd_reader", &[], &["found 0 site(s)"]);
    let two = vec![lis_r2(1), ld(3, 0x10, 3), lwz(3, 0, 3), BLR, lis_r2(1), NOP, BLR];
    refused(&Image::new(&[("fn", two)]), "vpd_reader", &[], &["2 entries by shape"]);
}

#[test]
fn a_vpd_reader_of_another_shape_is_refused() {
    let img = Image::new(&[("fn", vec![lis_r2(0x8033), ld(3, 0x2440, 3), lwz(4, 0, 5), BLR])]);
    refused(&img, "vpd_reader", &[], &["not [`addi` or `addis rB,rA,K` ;] `ld rT,F(rA)`"]);
}

// ---- null_tested_global -------------------------------------------------------------------------

const PRESENCE: [(&str, i64); 2] = [("load_window", 6), ("test_window", 3)];

fn presence_test(rx: u32, ry: u32, slot: i32) -> Vec<u32> {
    vec![ld(rx, slot, 2), li(12, 0), ld(ry, 0, rx), li(12, 0), cmpldi0(ry), beq(0x40)]
}

#[test]
fn the_null_tested_global_gives_the_cell_register_and_slot() {
    let mut words = vec![lis_r2(1), NOP];
    words.extend(presence_test(30, 11, -0x35F8));
    words.push(BLR);
    let img = Image::new(&[("fn", words)]);
    let s = resolve(&img, "null_tested_global", &PRESENCE);
    assert_eq!((s.real, s.register, s.toc_slot), (img.start("fn") + 16, Some(30), Some(-0x35F8)));
    assert_eq!(s.operands(), "register r30, toc slot -0x35f8");
}

#[test]
fn a_pointer_overwritten_before_the_load_is_no_candidate() {
    let words = vec![lis_r2(1), ld(30, 0x10, 2), li(30, 0), ld(11, 0, 30), cmpldi0(11), beq(0x40), BLR];
    refused(&Image::new(&[("fn", words)]), "null_tested_global", &PRESENCE, &["found 0 site(s)"]);
}

#[test]
fn two_null_tested_globals_are_refused_and_both_named() {
    let mut words = vec![lis_r2(1)];
    words.extend(presence_test(30, 11, 0x10));
    words.extend(presence_test(7, 5, 0x18));
    let img = Image::new(&[("fn", words)]);
    let lo = img.start("fn");
    refused(&img, "null_tested_global", &PRESENCE, &["found 2 site(s)", &format!("candidates: {:#x}, {:#x}", lo + 12, lo + 36)]);
}

// ---- trap_return --------------------------------------------------------------------------------

#[test]
fn the_trap_followed_by_a_return_is_found() {
    let img = Image::new(&[("fn", vec![0x1122_3344, NOP, TRAP, BLR])]);
    assert_eq!(resolve(&img, "trap_return", &[]).real, img.start("fn") + 8);
}

#[test]
fn no_trap_or_two_traps_are_refused() {
    refused(&Image::new(&[("fn", vec![NOP, BLR])]), "trap_return", &[], &["found 0 site(s)"]);
    refused(&Image::new(&[("fn", vec![TRAP, BLR, TRAP, BLR])]), "trap_return", &[], &["found 2 site(s)"]);
}

// ---- guarded_unbound_call -----------------------------------------------------------------------

const GUARD: [(&str, i64); 1] = [("guard_window", 5)];

fn guarded_call(slot: i32) -> Vec<u32> {
    // ld rX,slot(r2) ; mr r3,r28 ; cmpldi rX,0 ; beq past ; nop ; bla
    vec![ld(9, slot, 2), 0x7F83_E378, cmpldi0(9), beq(0xC), NOP, bla(0xFF00_4000)]
}

#[test]
fn the_guarded_unbound_call_gives_the_guards_slot() {
    let mut words = vec![lis_r2(1)];
    words.extend(guarded_call(-0x1008));
    words.push(BLR);
    let img = Image::new(&[("fn", words)]);
    let s = resolve(&img, "guarded_unbound_call", &GUARD);
    assert_eq!((s.real, s.toc_slot), (img.start("fn") + 24, Some(-0x1008)));
}

#[test]
fn an_unguarded_or_bound_call_is_no_candidate() {
    let unguarded = vec![lis_r2(1), ld(9, 0x10, 2), 0x7F83_E378, li(4, 0), NOP, NOP, bla(0xFF00_4000)];
    refused(&Image::new(&[("fn", unguarded)]), "guarded_unbound_call", &GUARD, &["found 0 site(s)"]);
    let mut no_nop = vec![lis_r2(1)];
    no_nop.extend(&guarded_call(0x10)[..4]);
    no_nop.extend([li(4, 0), bla(0xFF00_4000)]);
    refused(&Image::new(&[("fn", no_nop)]), "guarded_unbound_call", &GUARD, &["found 0 site(s)"]);
}

#[test]
fn two_guarded_unbound_calls_are_refused() {
    let mut words = vec![lis_r2(1)];
    words.extend(guarded_call(0x10));
    words.extend(guarded_call(0x18));
    refused(&Image::new(&[("fn", words)]), "guarded_unbound_call", &GUARD, &["found 2 site(s)"]);
}

#[test]
fn unrelated_tests_between_the_guard_and_the_call_are_within_a_wider_window() {
    // ld r28,slot(r2) ; two unrelated compares and branches ; cmpldi r28,0 ; beq ; nop ; bla
    let words = vec![
        lis_r2(1),
        ld(28, -0x5900, 2),
        lwz(4, 0x546, 3),
        lwz(5, 0x544, 3),
        0x7C04_2800,
        0x4082_0058,
        0x4086_0024,
        cmpldi0(28),
        beq(0x14),
        0x387C_0000,
        NOP,
        bla(0xFF00_4000),
    ];
    let mut one = words.clone();
    one.push(BLR);
    let img = Image::new(&[("fn", one)]);
    refused(&img, "guarded_unbound_call", &[("guard_window", 5)], &["found 0 site(s)"]);
    let s = resolve(&img, "guarded_unbound_call", &[("guard_window", 12)]);
    assert_eq!((s.real, s.toc_slot), (img.start("fn") + 44, Some(-0x5900)));
    let mut two = words.clone();
    two.extend(&words[1..]);
    two.push(BLR);
    refused(&Image::new(&[("fn", two)]), "guarded_unbound_call", &[("guard_window", 12)], &["found 2 site(s)"]);
}

// ---- mode_gate ----------------------------------------------------------------------------------

const GATE: [(&str, i64); 3] = [("mode_byte", 0x78), ("type_byte", 0x16), ("chain_window", 12)];

fn gate(ra: u32, rb: u32, slot: i32, between: &[u32]) -> Vec<u32> {
    let mut out = vec![lbz(ra, 0x78, rb), cmpdi0(ra)];
    out.extend(between);
    out.extend([beq(0x2C), ld(4, slot, 2), ld(4, 0, 4), lbz(5, 0x16, 4)]);
    out
}

#[test]
fn the_mode_gate_gives_its_registers_and_the_ipl_parameters_slot() {
    let mut words = vec![lis_r2(1), NOP];
    words.extend(gate(28, 24, 0x44E0, &[]));
    words.push(BLR);
    let img = Image::new(&[("fn", words)]);
    let s = resolve(&img, "mode_gate", &GATE);
    let lo = img.start("fn");
    assert_eq!((s.real, s.register, s.pointer_register, s.toc_slot), (lo + 12, Some(28), Some(24), Some(0x44E0)));
    assert_eq!(s.span, (lo + 8, vec![lbz(28, 0x78, 24), cmpdi0(28)]));
}

#[test]
fn the_mode_gate_allows_unrelated_instructions_in_its_chain() {
    let mut words = vec![lis_r2(1)];
    words.extend(gate(6, 26, -0x4738, &[li(7, 1), li(8, 2)]));
    let s = resolve(&Image::new(&[("fn", words)]), "mode_gate", &GATE);
    assert_eq!((s.register, s.pointer_register, s.toc_slot), (Some(6), Some(26), Some(-0x4738)));
}

#[test]
fn a_mode_test_that_does_not_read_the_ipl_type_is_no_candidate() {
    let words = vec![lis_r2(1), lbz(28, 0x78, 24), cmpdi0(28), beq(0x2C), ld(4, 0x10, 2), ld(4, 0, 4), lbz(5, 0x15, 4)];
    refused(&Image::new(&[("fn", words)]), "mode_gate", &GATE, &["found 0 site(s)"]);
    let mut clobbered = vec![lis_r2(1)];
    clobbered.extend(gate(28, 24, 0x10, &[li(28, 1)]));
    refused(&Image::new(&[("fn", clobbered)]), "mode_gate", &GATE, &["found 0 site(s)"]);
}

#[test]
fn the_mode_gate_allows_the_toc_load_ahead_of_the_compare() {
    // the IPL parameters' TOC load scheduled between the byte's load and the compare
    let words = vec![
        lis_r2(1),
        lbz(30, 0x78, 25),
        li(27, 0),
        ld(6, -0x7988, 2),
        cmpdi0(30),
        beq(0x2C),
        li(7, 1),
        ld(4, 0, 6),
        lbz(5, 0x16, 4),
    ];
    let img = Image::new(&[("fn", words)]);
    let s = resolve(&img, "mode_gate", &GATE);
    let lo = img.start("fn");
    assert_eq!((s.real, s.register, s.pointer_register, s.toc_slot), (lo + 16, Some(30), Some(25), Some(-0x7988)));
}

#[test]
fn a_toc_load_overwritten_before_the_dereference_is_no_candidate() {
    let words =
        vec![lis_r2(1), lbz(30, 0x78, 25), ld(6, -0x7988, 2), cmpdi0(30), beq(0x2C), li(6, 0), ld(4, 0, 6), lbz(5, 0x16, 4)];
    refused(&Image::new(&[("fn", words)]), "mode_gate", &GATE, &["found 0 site(s)"]);
    // the compared register loaded from the TOC before the compare is not the mode byte
    let words = vec![lis_r2(1), lbz(30, 0x78, 25), ld(30, -0x7988, 2), cmpdi0(30), beq(0x2C), ld(4, 0, 30), lbz(5, 0x16, 4)];
    refused(&Image::new(&[("fn", words)]), "mode_gate", &GATE, &["found 0 site(s)"]);
}

#[test]
fn a_branch_on_another_field_is_not_the_gates() {
    // `cmpdi cr0` then `beq cr1`: the branch does not test the compare
    let beq_cr1 = (16 << 26) | (12 << 21) | (6 << 16) | 0x2C;
    let words = vec![lis_r2(1), lbz(28, 0x78, 24), cmpdi0(28), beq_cr1, ld(4, 0x10, 2), ld(4, 0, 4), lbz(5, 0x16, 4)];
    refused(&Image::new(&[("fn", words)]), "mode_gate", &GATE, &["found 0 site(s)"]);
    // a `beq cr1` ahead of the compare's own `beq` is passed over
    let words = vec![lis_r2(1), lbz(28, 0x78, 24), cmpdi0(28), beq_cr1, beq(0x2C), ld(4, 0x10, 2), ld(4, 0, 4), lbz(5, 0x16, 4)];
    assert_eq!(resolve(&Image::new(&[("fn", words)]), "mode_gate", &GATE).toc_slot, Some(0x10));
}

#[test]
fn two_mode_gates_are_refused() {
    let mut words = vec![lis_r2(1)];
    words.extend(gate(28, 24, 0x10, &[]));
    words.extend(gate(31, 27, 0x18, &[]));
    refused(&Image::new(&[("fn", words)]), "mode_gate", &GATE, &["found 2 site(s)"]);
}

// ---- forwarded_entry ----------------------------------------------------------------------------

#[test]
fn the_forms_forward_to_one_entry() {
    let mut img = Image::new(&[
        ("log_A", vec![lis_r2(1), 0x7C08_02A6, NOP, NOP, BLR]),
        ("log_B", vec![0, 0, lis_r2(1), ld(6, 0x10, 3), BLR]),
        ("log_C", vec![lis_r2(1), NOP, NOP, BLR]),
    ]);
    let (a, bb, c) = (img.start("log_A"), img.start("log_B"), img.start("log_C"));
    let target = bb + 12;
    img.put(a + 8, &[bl(target as i64 - (a + 8) as i64)]);
    img.put(c + 4, &[b(target as i64 - (c + 4) as i64)]);
    assert_eq!(resolve_with(&img, "forwarded_entry", "log_", &[]).unwrap().real, target);
}

#[test]
fn one_form_alone_is_its_entry_past_the_toc_load() {
    let img = Image::new(&[("log_B", vec![0, 0, lis_r2(1), ld(6, 0x10, 3), BLR])]);
    assert_eq!(resolve_with(&img, "forwarded_entry", "log_", &[]).unwrap().real, img.start("log_B") + 12);
}

#[test]
fn forms_forwarding_to_two_entries_are_refused() {
    let mut img = Image::new(&[
        ("log_A", vec![lis_r2(1), NOP, NOP, BLR]),
        ("log_B", vec![lis_r2(1), NOP, NOP, BLR]),
        ("log_C", vec![lis_r2(1), NOP, BLR]),
    ]);
    let (a, bb, c) = (img.start("log_A"), img.start("log_B"), img.start("log_C"));
    img.put(a + 8, &[bl((bb + 4) as i64 - (a + 8) as i64)]);
    img.put(bb + 8, &[bl((c + 4) as i64 - (bb + 8) as i64)]);
    refused_with(&img, "forwarded_entry", "log_", &[], &["found 2 site(s)", &format!("{:#x}, {:#x}", bb + 4, c + 4)]);
}

#[test]
fn forms_that_do_not_forward_are_refused() {
    let img = Image::new(&[("log_A", vec![lis_r2(1), NOP, BLR]), ("log_B", vec![lis_r2(1), NOP, BLR])]);
    refused_with(&img, "forwarded_entry", "log_", &[], &["found 0 site(s)"]);
}

#[test]
fn a_forward_into_the_middle_of_a_form_is_refused() {
    let mut img = Image::new(&[("log_A", vec![lis_r2(1), NOP, BLR]), ("log_B", vec![lis_r2(1), NOP, NOP, BLR])]);
    let (a, bb) = (img.start("log_A"), img.start("log_B"));
    img.put(a + 4, &[bl((bb + 8) as i64 - (a + 4) as i64)]);
    refused_with(&img, "forwarded_entry", "log_", &[], &["not the entry past the TOC load"]);
}

#[test]
fn no_form_of_the_name_is_refused() {
    let img = Image::new(&[("other", vec![lis_r2(1), NOP, BLR])]);
    refused_with(&img, "forwarded_entry", "log_", &[], &["no function named log_", "candidates: none"]);
}

// ---- the resolver -------------------------------------------------------------------------------

#[test]
fn the_resolver_finds_the_function_in_any_placed_object_and_keeps_its_site() {
    let img = Image::in_objects(&[("other", vec![lis_r2(1), NOP, BLR], "80900701"), ("fn", vec![lis_r2(1), NOP, TRAP, BLR], "80900714")]);
    let p = profile("trap_return", "fn", &[]);
    let mut r = Resolver::new(&p, &img);
    let all: Vec<(String, u64)> = r.derive_all().unwrap().into_iter().map(|(name, s)| (name, s.real)).collect();
    assert_eq!(all, [("test.role".to_string(), img.start("fn") + 8)]);
    let first = r.found("test.role").unwrap() as *const Site;
    assert_eq!(first, r.found("test.role").unwrap() as *const Site, "derived once and kept");
}

#[test]
fn a_name_in_two_objects_is_refused_naming_both() {
    let img = Image::in_objects(&[("fn", vec![lis_r2(1), TRAP, BLR], "80900701"), ("fn_b", vec![lis_r2(1), TRAP, BLR], "80900712")]);
    refused(&img, "trap_return", &[], &["2 functions named fn, expected exactly 1", "in 80900701", "in 80900712"]);
}

#[test]
fn a_function_role_named_in_two_objects_is_refused_naming_both() {
    let img = Image::in_objects(&[("fn", vec![lis_r2(1), BLR], "80900701"), ("fn_b", vec![lis_r2(1), BLR], "80900713")]);
    let p = Profile::from_text("[roles.\"test.fn\"]\nkind = \"function\"\nsymbol = \"fn\"\n", "t.toml").unwrap();
    let mut r = Resolver::new(&p, &img);
    assert_eq!(r.function("test.fn").unwrap().len(), 2);
    let e = r.sole_function("test.fn").unwrap_err().0;
    assert!(e.contains("2 function(s) named fn") && e.contains("in 80900701") && e.contains("in 80900713"), "{e}");
    assert!(r.found("test.fn").unwrap_err().0.contains("is a function, not a site"));
}

#[test]
fn site_operands_read_for_the_trace() {
    let s = Site {
        role: "r".into(),
        real: 0x100,
        rule: "mode_gate",
        register: Some(28),
        pointer_register: Some(24),
        toc_slot: Some(-0x4850),
        ..Site::default()
    };
    assert_eq!(s.operands(), "register r28, pointer register r24, toc slot -0x4850");
}

#[test]
fn every_rule_names_its_parameters() {
    for (rule, params) in PARAMETERS {
        assert!(is_rule(rule), "{rule}");
        assert!(!params.is_empty());
    }
    assert_eq!(parameters("trap_return"), &[] as &[&str]);
    let img = Image::new(&[("fn", vec![lis_r2(1), TRAP, BLR])]);
    let e = apply(
        &RuleRole { name: "x", symbol: "fn", params: &BTreeMap::new() },
        "no_such_rule",
        vec![(0x1000, 0x100c)],
        &|r, n| img.read(r, n),
    )
    .unwrap_err();
    assert_eq!(e.why, "no rule no_such_rule");
    let _ = Kind::Site;
}

// ---- simulator_choice ---------------------------------------------------------------------------

const CHOICE: [(&str, i64); 5] =
    [("mode_byte", 0x78), ("source_window", 4), ("test_window", 6), ("alloc_window", 4), ("null_window", 6)];

fn cmpwi(ra: u32, v: i32) -> u32 {
    (11 << 26) | (ra << 16) | (v as u32 & 0xFFFF)
}

/// The simulator's path: `li r3,size ; andc r4,r4,r4 ; lis r2 ; bla new ; lis r2 ; cmpldi r3,0 ;
/// li r5,1 ; beq` -- a new object, tested for null.
fn builds_an_object() -> Vec<u32> {
    vec![li(3, 0x140), 0x7C84_2078, lis_r2(-0x5F8), bla(0xFF06_F0E4), lis_r2(-0xEEE), cmpldi0(3), li(5, 1), beq(0x10)]
}

/// The mode byte compared inline, the branch taken to the simulator's path (8 words on).
fn inline_choice(branch: fn(i32) -> u32, imm: i32) -> Vec<u32> {
    let mut out = vec![lbz(0, 0x78, 6), cmpwi(0, imm), branch(4 * 6), bl(0x200), li(3, 0), bl(0x100), b(4 * 9)];
    out.extend(builds_an_object());
    out
}

/// A call's answer tested for non-zero, the `beq` taken to the simulator's path.
fn call_choice() -> Vec<u32> {
    let mut out = vec![NOP, bl(0x400), lis_r2(-0xEEB), cmpdi0(3), li(28, 0x68), li(4, 0), beq(4 * 5), bl(0x300), b(4 * 9)];
    out.extend(builds_an_object());
    out
}

fn with(head: &[u32], body: &[Vec<u32>], tail: &[u32]) -> Vec<u32> {
    let mut out = head.to_vec();
    for b in body {
        out.extend(b);
    }
    out.extend(tail);
    out
}

#[test]
fn the_inline_mode_test_gives_its_register_and_the_hardware_value() {
    let img = Image::new(&[("fn", with(&[lis_r2(1), ld(6, -0x3C78, 2)], &[inline_choice(bne, 1)], &[BLR]))]);
    let s = resolve(&img, "simulator_choice", &CHOICE);
    let lo = img.start("fn");
    assert_eq!((s.real, s.register, s.value, s.pointer_register), (lo + 12, Some(0), Some(1), Some(6)));
    assert_eq!(s.span, (lo + 8, vec![lbz(0, 0x78, 6), cmpwi(0, 1), bne(4 * 6)]));
    assert_eq!(s.operands(), "register r0, pointer register r6, value 0x1");
}

#[test]
fn a_branch_taken_on_equal_presents_a_value_other_than_the_compared_one() {
    let img = Image::new(&[("fn", with(&[lis_r2(1)], &[inline_choice(beq, 1)], &[BLR]))]);
    assert_eq!(resolve(&img, "simulator_choice", &CHOICE).value, Some(2));
}

#[test]
fn a_calls_answer_tested_for_zero_is_given_a_non_zero_value_in_r3() {
    let img = Image::new(&[("fn", with(&[lis_r2(1)], &[call_choice()], &[BLR]))]);
    let s = resolve(&img, "simulator_choice", &CHOICE);
    assert_eq!((s.real, s.register, s.value, s.pointer_register), (img.start("fn") + 16, Some(3), Some(1), None));
}

#[test]
fn a_mode_test_whose_branch_builds_no_object_is_no_candidate() {
    let mut words = with(&[lis_r2(1)], &[inline_choice(bne, 1)], &[]);
    let at = words.iter().position(|w| *w == bla(0xFF06_F0E4)).unwrap();
    words[at] = bl(0x80); // a bound call: no `new`
    refused(&Image::new(&[("fn", words)]), "simulator_choice", &CHOICE, &["found 0 site(s)"]);
}

#[test]
fn a_test_of_another_byte_or_of_another_register_after_a_call_is_no_candidate() {
    let mut other_byte = with(&[lis_r2(1)], &[inline_choice(bne, 1)], &[]);
    other_byte[1] = lbz(0, 0x79, 6);
    refused(&Image::new(&[("fn", other_byte)]), "simulator_choice", &CHOICE, &["found 0 site(s)"]);
    let mut not_r3 = with(&[lis_r2(1)], &[call_choice()], &[]);
    not_r3[4] = cmpdi0(4);
    refused(&Image::new(&[("fn", not_r3)]), "simulator_choice", &CHOICE, &["found 0 site(s)"]);
}

#[test]
fn two_mode_tests_that_build_the_simulators_object_are_refused() {
    let img = Image::new(&[("fn", with(&[lis_r2(1)], &[inline_choice(bne, 1), call_choice()], &[BLR]))]);
    let lo = img.start("fn");
    refused(&img, "simulator_choice", &CHOICE, &["found 2 site(s)", &format!("candidates: {:#x}, {:#x}", lo + 8, lo + 4 * (1 + 15 + 3))]);
}

// ---- a linked site: one per function the load source keeps --------------------------------------

const EA: u64 = 0xFFFF_FFFF_C5CA_E040;

fn linked() -> Role {
    let text = role_of("linked_site", "fn", "simulator_choice", &CHOICE);
    let p = Profile::from_text(&text, "t.toml").unwrap();
    let r = p.role("test.role").unwrap().clone();
    assert_eq!(r.kind, Kind::LinkedSite);
    r
}

fn code(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_be_bytes()).collect()
}

#[test]
fn a_linked_site_is_derived_in_each_function_of_the_name() {
    let one = code(&with(&[lis_r2(1)], &[call_choice()], &[]));
    let two = code(&with(&[lis_r2(2), NOP], &[call_choice()], &[]));
    let sites = derive_linked(&linked(), &[(EA, one), (EA + 0x60_0000, two)]).unwrap();
    let got: Vec<_> = sites.iter().map(|s| (s.real, s.register, s.value)).collect();
    assert_eq!(got, [(EA + 16, Some(3), Some(1)), (EA + 0x60_0000 + 20, Some(3), Some(1))]);
}

#[test]
fn a_linked_site_no_function_keeps_is_refused() {
    assert!(derive_linked(&linked(), &[]).unwrap_err().0.contains("keeps no function named fn"));
}

#[test]
fn a_linked_function_with_no_site_or_two_is_refused() {
    let e = derive_linked(&linked(), &[(EA, code(&[lis_r2(1), NOP, BLR]))]).unwrap_err().0;
    assert!(e.contains("found 0 site(s)") && e.contains("candidates: none"), "{e}");
    let two = code(&with(&[lis_r2(1)], &[call_choice(), call_choice()], &[]));
    let e = derive_linked(&linked(), &[(EA, two)]).unwrap_err().0;
    assert!(e.contains("found 2 site(s)") && e.contains(&format!("candidates: {:#x}, {:#x}", EA + 16, EA + 4 * (1 + 3 + 17))), "{e}");
}

#[test]
fn linked_functions_that_ask_for_different_answers_are_refused() {
    let inline = code(&with(&[lis_r2(1)], &[inline_choice(bne, 1)], &[]));
    let call = code(&with(&[lis_r2(1)], &[call_choice()], &[]));
    let e = derive_linked(&linked(), &[(EA, inline), (EA + 0x1000, call)]).unwrap_err().0;
    assert!(e.contains("ask for different answers"), "{e}");
}

// ---- simulator_mode_check -----------------------------------------------------------------------

const CHECK: [(&str, i64); 4] = [("mode_byte", 0x78), ("test_window", 4), ("guard_window", 32), ("operand_window", 32)];
const TDI_ALWAYS: u32 = (2 << 26) | (31 << 21); // tdi 31,r0,0

fn bgt(off: i32) -> u32 {
    (16 << 26) | (12 << 21) | (1 << 16) | (off as u32 & 0xFFFC)
}

fn cmpld(ra: u32, rb: u32) -> u32 {
    (31 << 26) | (1 << 21) | (ra << 16) | (rb << 11) | (32 << 1)
}

fn lwa(rt: u32, d: i32, ra: u32) -> u32 {
    (58 << 26) | (rt << 21) | (ra << 16) | (d as u32 & 0xFFFC) | 2
}

fn lis(rt: u32, v: i32) -> u32 {
    (15 << 26) | (rt << 21) | (v as u32 & 0xFFFF)
}

/// `lbz rA,0x78(rB) ; lis r29,0xF0 ; ld r5,0x1708(r2) ; [between] ; cmpdi rA,0 ; bne past ;
/// lwa r0,0x24(r5) ; cmpld r0,r29 ; bgt trap ; li ; b ; trap`
fn mode_check(ra: u32, rb: u32, trap: u32, between: &[u32], limit: Option<u32>, pointer: Option<u32>) -> Vec<u32> {
    let mut out = vec![lbz(ra, 0x78, rb), limit.unwrap_or(lis(29, 0xF0)), pointer.unwrap_or(ld(5, 0x1708, 2))];
    out.extend(between);
    out.extend([cmpdi0(ra), bne(0x1C), lwa(0, 0x24, 5), cmpld(0, 29), bgt(0xC), li(5, 0x4000), b(0x8), trap, NOP]);
    out
}

fn check(head: u32, ra: u32, rb: u32) -> Vec<u32> {
    with(&[head], &[mode_check(ra, rb, TDI_ALWAYS, &[], None, None)], &[BLR])
}

#[test]
fn the_simulator_mode_check_gives_its_register_the_hardware_value_and_the_limit() {
    let img = Image::new(&[("fn", check(lis_r2(0x8040), 31, 3))]);
    let s = resolve(&img, "simulator_mode_check", &CHECK);
    let lo = img.start("fn");
    assert_eq!((s.real, s.register, s.pointer_register, s.value), (lo + 16, Some(31), Some(3), Some(1)));
    assert_eq!((s.field, s.toc_slot, s.toc, s.limit), (Some(0x24), Some(0x1708), Some(0xFFFF_FFFF_8040_0000), Some(0xF0_0000)));
    assert_eq!((s.span.0, s.span.1.len()), (lo + 4, 5));
    assert_eq!(
        s.operands(),
        "register r31, pointer register r3, field 0x24, toc slot 0x1708, value 0x1, toc 0xffffffff80400000, limit 0xf00000"
    );
}

#[test]
fn a_simulator_mode_check_whose_limit_or_value_does_not_follow_is_refused() {
    // the limit loaded from storage, not a constant
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, TDI_ALWAYS, &[], Some(ld(29, 0x10, 4)), None)], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["the limit (r29) is not a constant"]);
    // the pointer the value is read through is not a global from the table of contents
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, TDI_ALWAYS, &[], None, Some(ld(5, 0x10, 4)))], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["not a global loaded from the table"]);
    // the table of contents is not set by `lis r2`
    refused(&Image::new(&[("fn", check(oris_r2_r13(1), 31, 3))]), "simulator_mode_check", &CHECK, &["not set by `lis r2`"]);
    // the pointer is volatile and a call lies between its load and its use
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, TDI_ALWAYS, &[bl(0x400)], None, None)], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["does not survive a call"]);
    // the value is not a word loaded through a pointer
    let mut w = check(lis_r2(1), 31, 3);
    w[6] = li(0, 5);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["the value compared (r0) is not a word loaded"]);
    // a signed compare with a negative limit
    let mut w = check(lis_r2(1), 31, 3);
    w[2] = lis(29, -1);
    w[7] = (31 << 26) | (1 << 21) | (29 << 11); // cmpd r0,r29
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["a negative limit"]);
    // a branch to the trap taken on equal, not greater-than
    let mut w = check(lis_r2(1), 31, 3);
    w[8] = beq(0xC);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["not taken on greater-than or less-than"]);
    // no compare sets the field the branch tests
    let mut w = check(lis_r2(1), 31, 3);
    w[8] = (16 << 26) | (12 << 21) | (5 << 16) | 0xC; // bgt cr1
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["no compare sets the field"]);
    // an immediate compare that traps when less
    let mut w = check(lis_r2(1), 31, 3);
    w[7] = (10 << 26) | (1 << 21) | 0x10; // cmpldi r0,0x10
    w[8] = (16 << 26) | (12 << 21) | 0xC; // blt
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["an immediate that traps when less"]);
}

#[test]
fn the_limit_may_be_a_constant_in_two_halves_or_the_compares_immediate() {
    // lis r29,0xF0 ; ori r29,r29,0x1000
    let ori = (24 << 26) | (29 << 21) | (29 << 16) | 0x1000;
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, TDI_ALWAYS, &[ori], None, None)], &[BLR]);
    assert_eq!(resolve(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK).limit, Some(0xF0_1000));
    // cmpldi r0,0x7000 and the branch on greater-than
    let mut w = check(lis_r2(1), 31, 3);
    w[7] = (10 << 26) | (1 << 21) | 0x7000;
    assert_eq!(resolve(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK).limit, Some(0x7000));
}

#[test]
fn an_operand_beyond_the_window_is_not_read() {
    // the limit's `lis` 37 instructions before the compare that uses it, past operand_window
    let mut head = vec![lis_r2(1), lis(29, 0xF0)];
    head.extend(vec![NOP; 30]);
    let w = with(&head, &[mode_check(31, 3, TDI_ALWAYS, &[], Some(NOP), None)], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["the limit (r29) is not a constant"]);
    // the same 27 before: within the window
    let mut head = vec![lis_r2(1), lis(29, 0xF0)];
    head.extend(vec![NOP; 20]);
    let w = with(&head, &[mode_check(31, 3, TDI_ALWAYS, &[], Some(NOP), None)], &[BLR]);
    assert_eq!(resolve(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK).limit, Some(0xF0_0000));
    // the pointer's load beyond the window
    let mut head = vec![lis_r2(1), ld(5, 0x1708, 2)];
    head.extend(vec![NOP; 30]);
    let w = with(&head, &[mode_check(31, 3, TDI_ALWAYS, &[], None, Some(NOP))], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["not a global loaded from the table"]);
}

#[test]
fn a_mode_test_that_guards_no_assertion_is_no_candidate() {
    // the guarded range ends in a conditional trap, not a trap-always
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, (3 << 26) | (4 << 21), &[], None, None)], &[BLR]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["found 0 site(s)"]);
    // another byte tested
    let mut w = check(lis_r2(1), 31, 3);
    w[1] = lbz(31, 0x79, 3);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["found 0 site(s)"]);
    // the byte's register set again before the compare
    let w = with(&[lis_r2(1)], &[mode_check(31, 3, TDI_ALWAYS, &[li(31, 1)], None, None)], &[]);
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["found 0 site(s)"]);
}

#[test]
fn two_simulator_mode_checks_are_refused() {
    let w = with(
        &[lis_r2(1)],
        &[mode_check(31, 3, TDI_ALWAYS, &[], None, None), mode_check(30, 4, TDI_ALWAYS, &[], None, None)],
        &[BLR],
    );
    refused(&Image::new(&[("fn", w)]), "simulator_mode_check", &CHECK, &["found 2 site(s)"]);
}
