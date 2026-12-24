//! The assembled machine, built and run by a Rust program: storage, registers, a lap of the
//! processor, the system's callout re-entering the machine, a stop the system asks for.

use solstice_machine::error::MachineResult;
use solstice_machine_ppcas::machine::{Callouts, Machine, PowerPcAs, PowerPcMachine, Register};
use solstice_machine_ppcas::Cpu;

const LI_R3_5: u32 = 0x3860_0005;
const ADDI_R3_R3_7: u32 = 0x3863_0007;
const NOP: u32 = 0x6000_0000;
const BASE: u64 = 0x1000;

/// What a callout saw: (ea, real, reason, retired, r3).
type Seen = (u64, u64, String, u64, u64);

/// A system that logs each callout, writes a register and stops the machine; nothing is
/// handed it as periodic work (nothing is scheduled).
#[derive(Default)]
struct Logger {
    seen: Vec<Seen>,
    calls: u32,
}

impl Callouts<Cpu, PowerPcAs> for Logger {
    fn callout(&mut self, m: &mut Machine, ea: u64, real: u64, reason: &str, retired: u64) -> MachineResult<()> {
        self.calls += 1;
        // the machine is on the stack in `run`: reading it and writing it must still work
        let r3 = m.read(Register::Gpr(3));
        assert_eq!(retired, m.instructions_retired(), "the count the callout is handed is the machine's own");
        self.seen.push((ea, real, reason.to_string(), retired, r3));
        m.write(Register::Gpr(4), 0x55);
        m.request_stop();
        Ok(())
    }

    fn work(&mut self, _m: &mut Machine, mask: u32, _ea: u64, _real: u64, _redirected: bool) -> MachineResult<()> {
        panic!("no work is due in a run with nothing scheduled (mask {mask:#x})");
    }
}

/// A system with nothing to do at a callout: none is expected.
struct Nobody;

impl Callouts<Cpu, PowerPcAs> for Nobody {
    fn callout(&mut self, _m: &mut Machine, ea: u64, _real: u64, reason: &str, _retired: u64) -> MachineResult<()> {
        panic!("no callout is expected (reason {reason} at {ea:#x})");
    }

    fn work(&mut self, _m: &mut Machine, mask: u32, _ea: u64, _real: u64, _redirected: bool) -> MachineResult<()> {
        panic!("no work is expected (mask {mask:#x})");
    }
}

#[derive(Default)]
struct ProgramLogger {
    delivered: Vec<(String, u64, u32, u64)>,
}

impl Callouts<Cpu, PowerPcAs> for ProgramLogger {
    fn callout(&mut self, _m: &mut Machine, ea: u64, _real: u64, reason: &str, _retired: u64) -> MachineResult<()> {
        panic!("no callout is expected (reason {reason} at {ea:#x})");
    }

    fn work(&mut self, _m: &mut Machine, mask: u32, _ea: u64, _real: u64, _redirected: bool) -> MachineResult<()> {
        panic!("no work is expected (mask {mask:#x})");
    }

    fn delivered_interrupt(&mut self, record: &solstice_machine_ppcas::TrapRecord, retired: u64) {
        self.delivered.push((record.kind.clone(), record.pc, record.word.unwrap(), retired));
    }
}

/// A machine with a megabyte of main store and `words` at real `BASE`, real mode, the
/// program counter at its first word.
fn machine(words: &[u32]) -> Machine {
    let mut m = Machine::new(1 << 20);
    let program: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_real(BASE, &program, None).unwrap();
    m.write(Register::Pc, BASE);
    m
}

#[test]
fn a_lap_runs_until_its_budget_is_spent() {
    let mut m = machine(&[LI_R3_5, ADDI_R3_R3_7, NOP, NOP]);
    let exit = m.run(BASE, 2, &mut Nobody).unwrap();
    assert_eq!((exit.reason, exit.retired), ("done", 2));
    assert!(exit.trap.is_none());
    assert_eq!(m.read(Register::Gpr(3)), 12);
    assert_eq!(m.read(Register::Pc), BASE + 8);
    assert_eq!(m.instructions_retired(), 2);
    assert_eq!(m.read_real(BASE, 4).unwrap(), LI_R3_5.to_be_bytes());
}

#[test]
fn the_systems_callout_reenters_the_machine_and_may_stop_it() {
    let mut m = machine(&[LI_R3_5, ADDI_R3_R3_7, NOP, NOP, NOP, NOP]);
    m.add_callout_address(BASE + 4);
    let mut sys = Logger::default();
    let exit = m.run(BASE, 100, &mut sys).unwrap();
    assert_eq!(exit.reason, "stopped");
    assert_eq!(sys.calls, 1);
    let seen = &sys.seen;
    // before the armed instruction: the first has executed, the second has not
    assert_eq!((seen[0].0, seen[0].1, seen[0].2.as_str(), seen[0].4), (BASE + 4, BASE + 4, "hot_real", 5), "{seen:?}");
    assert_eq!(m.read(Register::Pc), BASE + 4);
    assert_eq!(m.read(Register::Gpr(4)), 0x55);
}

#[test]
fn a_trap_nothing_services_is_handed_back() {
    let mut m = machine(&[NOP]);
    // an instruction fetched from a page no storage answers
    let exit = m.run(0x80_0000, 1, &mut Nobody).unwrap();
    let trap = exit.trap.expect("the fetch traps");
    assert_eq!((exit.reason, exit.retired), ("trap", 0));
    assert_eq!(trap.pc, 0x80_0000);
    assert!(!trap.kind.is_empty());
    assert!(m.read_real(0x80_0000, 4).is_err());
    assert!("no_such_register".parse::<Register>().is_err());
}

/// The machine stopped at a callout, saved, loaded into one built fresh, and saved again: the
/// same bytes; and the two then run on alike, the pending instruction executing once.
#[test]
fn a_saved_machine_loads_and_runs_on_alike() {
    let program = [LI_R3_5, ADDI_R3_R3_7, ADDI_R3_R3_7, NOP, NOP, NOP];
    let mut m = machine(&program);
    m.add_callout_address(BASE + 4);
    let mut sys = Logger::default();
    m.run(BASE, 100, &mut sys).unwrap();
    let save = |m: &Machine| {
        let mut f = solstice_formats::state::File::new();
        m.save_state(&mut f).unwrap();
        f.to_bytes()
    };
    let a = save(&m);
    let mut fresh = machine(&[]);
    fresh.load_state(&solstice_formats::state::Parsed::parse(&a).unwrap()).unwrap();
    assert_eq!(save(&fresh), a);
    let pc = m.read(Register::Pc);
    for x in [&mut m, &mut fresh] {
        let exit = x.run(pc, 3, &mut Nobody).unwrap();
        assert_eq!(exit.reason, "done");
    }
    assert_eq!(fresh.read(Register::Gpr(3)), 5 + 7 + 7);
    assert_eq!(save(&fresh), save(&m));
}

fn program_handler_run(word: u32, problem_state: bool, expected_status: u64, cause: &'static str) {
    use solstice_cpu_ppcas::regs::{msr, spr, srr1, vector};

    let mut m = machine(&[word, LI_R3_5, 0x0013_0200]);
    let handler = [
        0x7c9a_02a6u32, // mfsrr0 r4
        0x3884_0004,    // addi r4,r4,4
        0x7c9a_03a6,    // mtsrr0 r4
        0x4c00_0024,    // rfid
    ];
    let bytes: Vec<u8> = handler.iter().flat_map(|w| w.to_be_bytes()).collect();
    m.write_real(vector::PROGRAM, &bytes, None).unwrap();
    if problem_state {
        m.write(Register::Msr, m.read(Register::Msr) | msr::PR);
    }
    m.configure_stops(true);
    let mut log = ProgramLogger::default();
    let exit = m.run(BASE, 6, &mut log).unwrap();
    assert_eq!(exit.reason, "done");
    assert!(exit.trap.is_none());
    assert_eq!(m.read(Register::Gpr(3)), 5);
    assert_eq!(m.read(Register::Pc), BASE + 8);
    assert_eq!(m.read(Register::Spr(spr::SRR1 as u16)) & srr1::STATUS, expected_status);
    assert_eq!(log.delivered, [(cause.to_string(), BASE, word, 1)]);

    // Delivery adds no pending state to a snapshot. Restoring it still reaches the later
    // diagnostic stop, without replaying the earlier delivery record.
    let save = |m: &Machine| {
        let mut file = solstice_formats::state::File::new();
        m.save_state(&mut file).unwrap();
        file.to_bytes()
    };
    let state = save(&m);
    let mut restored = machine(&[]);
    restored.load_state(&solstice_formats::state::Parsed::parse(&state).unwrap()).unwrap();
    assert_eq!(save(&restored), state);
    let later = restored.run(BASE + 8, 1, &mut log).unwrap();
    let diagnostic = later.trap.unwrap();
    assert_eq!((diagnostic.kind.as_str(), diagnostic.pc, diagnostic.word),
        ("unimplemented", BASE + 8, Some(0x0013_0200)));
    assert_eq!(diagnostic.what.as_deref(), Some("primary opcode 0 instruction"));
    assert_eq!(log.delivered, [(cause.to_string(), BASE, word, 1)]);
}

#[test]
fn illegal_and_privileged_instructions_run_the_guest_program_handler() {
    use solstice_cpu_ppcas::regs::srr1;

    program_handler_run(0x0400_0000, false, srr1::PROGRAM_ILLEGAL, "illegal"); // reserved primary opcode 1
    program_handler_run(0, false, srr1::PROGRAM_ILLEGAL, "illegal"); // architected all-zero illegal instruction
    program_handler_run(0x7c00_00a6, true, srr1::PROGRAM_PRIV, "privileged"); // mfmsr in problem state
}

#[test]
fn an_unknown_opcode_zero_instruction_remains_a_diagnostic_stop() {
    let mut m = machine(&[0x0013_0200]);
    m.configure_stops(true);
    let exit = m.run(BASE, 1, &mut Nobody).unwrap();
    let trap = exit.trap.expect("the unimplemented instruction reaches the host");
    assert_eq!((exit.reason, exit.retired), ("trap", 1));
    assert_eq!((trap.kind.as_str(), trap.pc, trap.word), ("unimplemented", BASE, Some(0x0013_0200)));
    assert_eq!(trap.what.as_deref(), Some("primary opcode 0 instruction"));
}
