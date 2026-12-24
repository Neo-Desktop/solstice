//! The processor's speed on a loop, through its own step (fetch, translate, decode, execute,
//! tick): the measure the translation cache is judged by.
//!
//! ```sh
//! cargo test --release -p solstice-cpu-impi --lib step_speed -- --ignored --nocapture --test-threads 1
//! ```
//!
//! The loop is LH 5,040(B2); STH 5,042(B2); LHRI 5,1; BCT 7,<loop>: four instructions, two of
//! them touching storage.  It runs once with code and data V=R and once in a pageable segment
//! whose two pages are on their hash chains, so the second differs from the first only by
//! translation.

use super::{real, NoBus, SysImpi, VR};
use crate::address::VirtualAddress;
use crate::decode::types::Reg;

/// The loop, at offset 0x1000 of its segment.
const LOOP: [u8; 16] = [0x84, 0x50, 0x20, 0x40, 0x86, 0x50, 0x20, 0x42, 0x54, 0x50, 0x00, 0x01, 0x8E, 0x70, 0x10, 0x00];
/// The page directory, its pointer at real 0x1A.
const PD: u64 = 0x10000;
/// The pageable segment the translated run uses.
const SEG: u64 = 0xB001_2E00_0000;

/// A 1 MB store with the loop at real 0x1000, a page directory at [`PD`] and a hash table at
/// 0x80000; B0 and B2 are V=R.
fn vr_machine() -> SysImpi<NoBus> {
    let mut m = vec![0u8; 1 << 20];
    m[0x1A..0x20].copy_from_slice(&PD.to_be_bytes()[2..]);
    m[0x1000..0x1000 + LOOP.len()].copy_from_slice(&LOOP);
    let mut c = SysImpi::from_image(m, super::test_hlic(0x80000, 0x100, 0x90000), NoBus);
    c.cpu.b[0] = VR;
    c.cpu.b[2] = VR | 0x2000;
    c
}

/// Page `page` held in frame `frame`: its PD entry valid and alone on its hash chain.
pub(crate) fn map(c: &mut SysImpi<NoBus>, page: u64, frame: u64) {
    let e = (PD + 32 * frame) as usize;
    c.cpu.mem.bytes[e + 8..e + 14].copy_from_slice(&page.to_be_bytes()[2..]);
    c.cpu.mem.bytes[e + 0x0D] = 0x80;
    let he = c.cpu.hlic.hash_entry(c.cpu.ht_hash(VirtualAddress::new(page))).index();
    c.cpu.mem.bytes[he + 1..he + 4].copy_from_slice(&((frame << 9) as u32).to_be_bytes()[1..]);
}

/// The same store with the loop's page (SEG+0x1000, frame 8) and its data page (SEG+0x2000,
/// frame 0x10) mapped, and B0 and B2 in the segment.
fn translated_machine() -> SysImpi<NoBus> {
    let mut c = vr_machine();
    map(&mut c, SEG + 0x1000, 0x08);
    map(&mut c, SEG + 0x2000, 0x10);
    assert_eq!(c.xlate(VirtualAddress::new(SEG + 0x1000), 1).unwrap(), real(0x1000));
    assert_eq!(c.xlate(VirtualAddress::new(SEG + 0x2000), 1).unwrap(), real(0x2000));
    c.cpu.b[0] = SEG;
    c.cpu.b[2] = SEG + 0x2000;
    c
}

/// Nanoseconds a step over `outer` runs of the loop, 60 000 times round each (the count is a
/// halfword register).
fn ns_per_step(c: &mut SysImpi<NoBus>, outer: u64) -> f64 {
    let inner = 60_000u64;
    let start = std::time::Instant::now();
    for _ in 0..outer {
        c.set_r(Reg::new(7), inner);
        c.cpu.iar = 0x1000;
        for _ in 0..inner * 4 {
            c.step().unwrap();
        }
    }
    start.elapsed().as_nanos() as f64 / (outer * inner * 4) as f64
}

/// The loop's result does not depend on where it runs: the same stores, the same count.
#[test]
fn the_loop_runs_alike_vr_and_translated() {
    for mut c in [vr_machine(), translated_machine()] {
        c.cpu.mem.bytes[0x2040..0x2042].copy_from_slice(&[0x12, 0x34]);
        assert!(ns_per_step(&mut c, 1).is_finite());
        assert_eq!(&c.cpu.mem.bytes[0x2042..0x2044], &[0x12, 0x34]);
        assert_eq!((c.r(Reg::new(7)), c.cpu.steps), (0, 240_000));
    }
}

#[test]
#[ignore]
fn step_speed() {
    let vr = ns_per_step(&mut vr_machine(), 300);
    let tr = ns_per_step(&mut translated_machine(), 300);
    println!("step_speed: {vr:.1} ns a step V=R, {tr:.1} ns translated");
}
