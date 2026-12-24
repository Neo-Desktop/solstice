//! The IMPI stop dump: what the trace keeps of the processor when a run stops -- the
//! observers' reports, the processor's own (the task, the instruction address and the condition
//! code, the sixteen base registers, the last instructions retired), a disassembly window at
//! the instruction address, the storage the base registers address, the wait census and the bus
//! events pending.  Minimal: enough to read a stop.

use solstice_cpu_impi::system::observe::Observer;
use solstice_cpu_impi::system::{Bus, SysImpi};
use solstice_processor::{Processor, RealStore, Style};

/// The dump's lines.  `window` instructions are disassembled from the instruction address;
/// `census` is the wait census's report ([`crate::Census::report`]).
pub fn stop_dump<B: Bus, O: Observer>(cpu: &mut SysImpi<B, O>, window: usize, census: Vec<String>) -> Vec<String> {
    let mut out = vec!["-- IMPI STOP DUMP (the system processor)".to_string()];
    let observed = cpu.observer().report(&cpu.view());
    out.extend(observed.into_iter().map(|l| format!("   {l}")));
    out.extend(cpu.report().lines().map(|l| format!("   {l}")));
    disassembly(cpu, window, &mut out);
    base_storage(cpu, &mut out);
    out.extend(census);
    let p = cpu.pending();
    out.push(format!("   bus events pending: {}{}", p.len(), p.first().map_or(String::new(), |e| format!(" (first due at step {})", e.due))));
    out
}

/// `window` instructions from the instruction address, in the architected style, until one
/// does not translate or decode.
fn disassembly<B: Bus, O: Observer>(cpu: &SysImpi<B, O>, window: usize, out: &mut Vec<String>) {
    let pc = Processor::pc(cpu);
    out.push(format!("   disassembly at {pc:012X}:"));
    let mut at = pc;
    for _ in 0..window {
        let Some(r) = cpu.probe_real(at) else {
            out.push(format!("   {at:012X}  (does not translate)"));
            break;
        };
        let mut code = [0u8; 6];
        if RealStore::read(cpu.store(), r, &mut code).is_err() {
            break;
        }
        match <SysImpi<B, O> as Processor>::disassemble(&code, at & 0xFFFF, Style::Architected) {
            Some((text, n)) => {
                let raw: String = code[..n].iter().map(|b| format!("{b:02x}")).collect();
                out.push(format!("   {at:012X}  {raw:<12} {text}"));
                at += n as u64;
            }
            None => break,
        }
    }
}

/// The storage the base registers address: 0x60 bytes from 0x20 before each distinct non-zero
/// one (the operation blocks and queue headers a stop names are read here); `..` for a byte
/// that does not translate.
fn base_storage<B: Bus, O: Observer>(cpu: &SysImpi<B, O>, out: &mut Vec<String>) {
    out.push("   storage at the base registers (-0x20..+0x40):".to_string());
    let mut seen = std::collections::BTreeSet::new();
    for k in 0..16 {
        let b = cpu.cpu.b[k] & 0xFFFF_FFFF_FFFF;
        if b == 0 || !seen.insert(b) {
            continue;
        }
        for row in 0..6u64 {
            let va = b.wrapping_sub(0x20).wrapping_add(0x10 * row);
            let mut line = format!("   B{k:X} {va:012X} ");
            for i in 0..16 {
                match cpu.probe_real(va.wrapping_add(i)) {
                    Some(r) => {
                        let mut x = [0u8; 1];
                        let _ = RealStore::read(cpu.store(), r, &mut x);
                        line.push_str(&format!("{:02x}", x[0]));
                    }
                    None => line.push_str(".."),
                }
                if i % 4 == 3 {
                    line.push(' ');
                }
            }
            out.push(line);
        }
    }
}
