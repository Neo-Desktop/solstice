//! Running a snippet over [`solstice_cpu_ppcas::Cpu`] and comparing the result.

use solstice_cpu_ppcas::regs::msr;
use solstice_cpu_ppcas::trap::Trap;
use solstice_cpu_ppcas::Cpu;

use crate::spec::{MemBlock, Mode, RegRef, Spec};

/// Why the run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The program counter reached the return sentinel (a clean return).
    Sentinel,
    /// The program counter reached the declared stop address (a clean stop).
    Address,
    /// The instruction limit was reached without a stop.
    InstructionLimit,
    /// A fault ended the run: `kind` is [`Trap::kind`]; `address` is the effective
    /// address of a memory fault; `word` is the instruction of an illegal/privileged one.
    Fault {
        kind: &'static str,
        pc: u64,
        address: Option<u64>,
        word: Option<u32>,
    },
}

impl Stop {
    /// Whether the run stopped the way a snippet is meant to: a sentinel or a stop address.
    pub fn is_clean(&self) -> bool {
        matches!(self, Stop::Sentinel | Stop::Address)
    }
}

/// A single way the result differed from what the snippet declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// A final register value differed from the expected one.
    Register { reg: String, expected: u64, actual: u64 },
    /// A register the snippet said it preserves changed.
    Preserved { reg: String, initial: u64, actual: u64 },
    /// Expected memory differed.  `offset` is the first differing byte within the block
    /// (or where the readable bytes ran out).
    Memory {
        at: u64,
        offset: usize,
        expected: Vec<u8>,
        actual: Vec<u8>,
        unmapped: bool,
    },
}

/// The result of a run.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub stop: Stop,
    /// The program counter at the stop.
    pub final_pc: u64,
    /// Instructions retired (completed; a faulting or unmapped instruction is not counted).
    pub retired: u64,
    /// Everything that did not match what the snippet declared.
    pub mismatches: Vec<Mismatch>,
}

impl Outcome {
    /// A pass: a clean stop and no mismatch.
    pub fn passed(&self) -> bool {
        self.stop.is_clean() && self.mismatches.is_empty()
    }
}

/// Run `spec` and return the outcome.
pub fn run(spec: &Spec) -> Outcome {
    let mut cpu = Cpu::new(spec.ram);
    cpu.regs.msr = base_msr(&spec.mode);

    for b in &spec.memory {
        load_block(&mut cpu, b);
    }

    cpu.regs.pc = spec.pc;
    for &(reg, val) in &spec.registers {
        set_reg(&mut cpu, reg, val);
    }

    // The initial values of the registers the snippet promises to preserve.
    let initial: Vec<(RegRef, u64)> = spec
        .preserved
        .iter()
        .map(|&r| (r, get_reg(&cpu, r)))
        .collect();

    let mut retired = 0u64;
    let stop = drive(&mut cpu, spec, &mut retired);

    let mut mismatches = Vec::new();
    for &(reg, expected) in &spec.expect_registers {
        let actual = get_reg(&cpu, reg);
        if actual != expected {
            mismatches.push(Mismatch::Register { reg: reg.name(), expected, actual });
        }
    }
    for (reg, init) in initial {
        let actual = get_reg(&cpu, reg);
        if actual != init {
            mismatches.push(Mismatch::Preserved { reg: reg.name(), initial: init, actual });
        }
    }
    for b in &spec.expect_memory {
        if let Some(m) = compare_memory(&cpu, b) {
            mismatches.push(m);
        }
    }

    Outcome { stop, final_pc: cpu.regs.pc, retired, mismatches }
}

/// The step loop: stop before executing when the sentinel, the stop address or the
/// instruction limit is reached; otherwise step, turning any trap into [`Stop::Fault`].
/// `retired` counts only instructions that completed.
fn drive(cpu: &mut Cpu, spec: &Spec, retired: &mut u64) -> Stop {
    let mask = cpu.regs.ea_mask();
    let sentinel = spec.sentinel & mask;
    let stop_address = spec.stop_address.map(|a| a & mask);
    loop {
        let pc = cpu.regs.pc;
        if pc == sentinel {
            return Stop::Sentinel;
        }
        if Some(pc) == stop_address {
            return Stop::Address;
        }
        if *retired >= spec.limit {
            return Stop::InstructionLimit;
        }
        match cpu.step() {
            Ok(()) => *retired += 1,
            Err(trap) => return fault(trap),
        }
    }
}

fn fault(trap: Trap) -> Stop {
    let kind = trap.kind();
    let pc = trap.pc();
    let (address, word) = match trap {
        Trap::Unmapped { ea, .. }
        | Trap::PageFault { ea, .. }
        | Trap::SegmentFault { ea, .. }
        | Trap::Protection { ea, .. }
        | Trap::NoExecute { ea, .. }
        | Trap::Alignment { ea, .. }
        | Trap::DirectStore { ea, .. }
        | Trap::Slb { ea, .. } => (Some(ea), None),
        Trap::Illegal { word, .. }
        | Trap::Privileged { word, .. }
        | Trap::Escape { word, .. }
        | Trap::Unimplemented { word, .. } => (None, Some(word)),
        _ => (None, None),
    };
    Stop::Fault { kind, pc, address, word }
}

/// Build the MSR for the declared mode.  Supervisor state (`MSR[PR] = 0`) so the E=R
/// override gives a real (identity) address space when translation is off.
fn base_msr(mode: &Mode) -> u64 {
    let mut m = 0u64;
    if mode.bits64 {
        m |= msr::SF;
    }
    if mode.tags_active {
        m |= msr::TAG;
    }
    if mode.translation {
        m |= msr::IR | msr::DR;
    }
    m
}

fn load_block(cpu: &mut Cpu, b: &MemBlock) {
    if b.bytes.is_empty() {
        cpu.mem.map_page(b.at);
        return;
    }
    let end = b.at.wrapping_add(b.bytes.len() as u64 - 1);
    let mut page = b.at & solstice_cpu_ppcas::mem::PAGE_MASK;
    loop {
        cpu.mem.map_page(page);
        if page == (end & solstice_cpu_ppcas::mem::PAGE_MASK) {
            break;
        }
        page = page.wrapping_add(solstice_cpu_ppcas::mem::PAGE_SIZE);
    }
    // Every page is mapped above, so the write cannot fail.
    let _ = cpu.mem.write(b.at, &b.bytes);
}

fn compare_memory(cpu: &Cpu, b: &MemBlock) -> Option<Mismatch> {
    let mut actual = vec![0u8; b.bytes.len()];
    if cpu.mem.read(b.at, &mut actual).is_err() {
        // Read what is readable, byte by byte, to report where it ran out.
        let mut got = Vec::new();
        for i in 0..b.bytes.len() as u64 {
            match cpu.mem.read_u8(b.at.wrapping_add(i)) {
                Ok(v) => got.push(v),
                Err(_) => break,
            }
        }
        return Some(Mismatch::Memory {
            at: b.at,
            offset: got.len(),
            expected: b.bytes.clone(),
            actual: got,
            unmapped: true,
        });
    }
    if actual == b.bytes {
        return None;
    }
    let offset = b.bytes.iter().zip(&actual).position(|(e, a)| e != a).unwrap_or(0);
    Some(Mismatch::Memory { at: b.at, offset, expected: b.bytes.clone(), actual, unmapped: false })
}

fn set_reg(cpu: &mut Cpu, reg: RegRef, val: u64) {
    match reg {
        RegRef::Gpr(i) => cpu.regs.gpr[i as usize] = val,
        RegRef::Lr => cpu.regs.lr = val,
        RegRef::Ctr => cpu.regs.ctr = val,
        RegRef::Cr => cpu.regs.cr = val as u32,
        RegRef::Xer => cpu.regs.xer = val,
        RegRef::Msr => cpu.regs.msr = val,
        RegRef::Pc => cpu.regs.pc = val,
    }
}

fn get_reg(cpu: &Cpu, reg: RegRef) -> u64 {
    match reg {
        RegRef::Gpr(i) => cpu.regs.gpr[i as usize],
        RegRef::Lr => cpu.regs.lr,
        RegRef::Ctr => cpu.regs.ctr,
        RegRef::Cr => cpu.regs.cr as u64,
        RegRef::Xer => cpu.regs.xer,
        RegRef::Msr => cpu.regs.msr,
        RegRef::Pc => cpu.regs.pc,
    }
}
