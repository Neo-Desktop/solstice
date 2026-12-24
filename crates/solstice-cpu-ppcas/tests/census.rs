//! Coverage: every opcode an opcode census contains decodes.
//!
//! An opcode census is a tab-separated file named by the environment variable
//! `SOLSTICE_OPCODE_CENSUS`: one row per (primary, extended) opcode found in a body of guest
//! code, with the columns `major key form mnemonics sites first objects word` -- a
//! disassembler's mnemonic(s), the number of sites, and one example word in hex.  Lines
//! starting with `#` and the header row are skipped.  Code ranges also carry data
//! (descriptors, text, pointers), so the test takes only keys the disassembler could name and
//! that occur at least `MIN_SITES` times, executes the example word once on a scratch CPU,
//! and fails on `Trap::Unimplemented` -- a real instruction this model does not have.  Any
//! other outcome (a load that faults on the zero registers, an invalid form) is fine here; the
//! instruction's semantics are the unit tests' business.
//!
//! A second test holds the disassembler (`solstice_cpu_ppcas::disasm`) to the same census: every row's
//! example word must decode to the class executing it reaches.
//!
//! With no census supplied the tests say so and pass.

use solstice_cpu_ppcas::regs::msr;
use solstice_cpu_ppcas::{Cpu, Trap};
use std::fs;

const MIN_SITES: u64 = 100;

#[test]
fn every_censused_opcode_decodes() {
    let path = match std::env::var("SOLSTICE_OPCODE_CENSUS") {
        Ok(p) if !p.is_empty() => p,
        _ => {
            println!("census test skipped: no opcode census supplied (set SOLSTICE_OPCODE_CENSUS)");
            return;
        }
    };
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            println!("census test skipped: no opcode census supplied ({path}: {e})");
            return;
        }
    };
    let mut missing = Vec::new();
    let mut checked = 0;
    for line in text.lines() {
        if line.starts_with('#') || line.starts_with("major") {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 8 {
            continue;
        }
        let mnem = f[3];
        let sites: u64 = f[4].parse().unwrap_or(0);
        let word = u32::from_str_radix(f[7], 16).unwrap();
        if sites < MIN_SITES || mnem.starts_with("UNDECODED") {
            continue;
        }
        // a disassembler names some data words (fnmadd. for 0xffffffff, VSX forms for EBCDIC):
        // major 4 / 60 / 61 / 57 and the 0xffffffff word are not PowerPC AS instructions
        let major = word >> 26;
        // (ftdiv/ftsqrt are ISA 2.06, absent from PowerPC AS; 0xff000100 is a flag word)
        if matches!(major, 4 | 57 | 60 | 61) || word == 0xFFFF_FFFF || mnem.starts_with("ftdiv") || mnem.starts_with("ftsqrt") {
            continue;
        }
        let mut cpu = Cpu::new(0x10000);
        cpu.regs.msr = msr::SF | msr::FP;
        cpu.regs.pc = 0x1000;
        cpu.mem.write_u32(0x1000, word).unwrap();
        checked += 1;
        if let Err(Trap::Unimplemented { what, .. }) = cpu.step() {
            missing.push(format!("{:08x} {:<28} x{} ({})", word, mnem, sites, what));
        }
    }
    println!("census: {checked} opcodes executed from {path}");
    assert!(checked > 100, "census too small: {}", checked);
    assert!(missing.is_empty(), "{} censused opcodes not implemented:\n{}", missing.len(), missing.join("\n"));
}

/// The disassembler against the same census: every key's example word, executed once in the
/// guest's state (tags active, floating point available, privileged, 64-bit), must decode to
/// the class `execute` reached -- executed, unimplemented, illegal or the escape.  Every row is
/// taken, data included: a data word is a word too, and the record must say what executing it
/// would do.
#[test]
fn every_censused_key_decodes_to_what_execute_does() {
    use solstice_cpu_ppcas::disasm::{decode, Class, Style};
    use solstice_cpu_ppcas::Word;
    let Some((path, text)) = census() else {
        println!("census disassembly test skipped: no opcode census supplied (set SOLSTICE_OPCODE_CENSUS)");
        return;
    };
    let mut counts = [0usize; 4];
    let mut wrong = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.starts_with("major") {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 8 {
            continue;
        }
        let word = u32::from_str_radix(f[7], 16).unwrap();
        let mut cpu = Cpu::new(0x10000);
        cpu.regs.msr = msr::SF | msr::TAG | msr::FP;
        cpu.regs.pc = 0x1000;
        cpu.mem.write_u32(0x1000, word).unwrap();
        let got = match cpu.step() {
            Err(Trap::Unimplemented { .. }) => Class::Unimplemented,
            Err(Trap::Illegal { .. }) => Class::Illegal,
            Err(Trap::Escape { .. }) => Class::Escape,
            _ => Class::Executed,
        };
        let d = decode(Word(word), 0x1000);
        counts[got as usize] += 1;
        if d.class != got {
            wrong.push(format!(
                "{word:08x} key {}/{} execute {} record {}: {}",
                f[0],
                f[1],
                got.name(),
                d.class.name(),
                d.text(Style::Simplified)
            ));
        }
    }
    println!(
        "census disassembly: {} keys from {path} -- decoded (executed) {}, unimplemented {}, illegal {}, escape {}",
        counts.iter().sum::<usize>(),
        counts[0],
        counts[1],
        counts[2],
        counts[3]
    );
    assert!(counts[0] > 100, "census too small: {counts:?}");
    assert!(wrong.is_empty(), "{} census keys decode differently from execute:\n{}", wrong.len(), wrong.join("\n"));
}

/// The census named by `SOLSTICE_OPCODE_CENSUS`, if one is supplied and readable.
fn census() -> Option<(String, String)> {
    let path = std::env::var("SOLSTICE_OPCODE_CENSUS").ok().filter(|p| !p.is_empty())?;
    let text = fs::read_to_string(&path).ok()?;
    Some((path, text))
}
