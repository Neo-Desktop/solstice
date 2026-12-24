//! Why a run stopped, as a class an operator can act on, and the process exit status of each.
//!
//! ```text
//!     CAP        the run stopped where its own configuration asked: the instruction cap.
//!     OPERATOR   SIGINT / SIGTERM, or an interrupt before the machine ran.
//!     GUEST      the guest did it: `attn`, the halt request, a
//!                power-off it asked for, an interrupt with no delivery vector.
//!     EMULATOR   the machine could not or would not continue: an instruction the processor does
//!                not implement, a trap nothing serviced, a request the bus cannot identify, a
//!                site in the image that is not the one the role table describes, a failure of
//!                the system's own.
//!     HANG       no progress: a lap that retired nothing, the console idle bound.
//! ```
//!
//! A stop site either names its class or its reason text is classified here by prefix.

use std::fmt;

/// The class of a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Cap,
    Operator,
    Guest,
    Emulator,
    Hang,
    Unclassified,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Cap => "CAP",
            Class::Operator => "OPERATOR",
            Class::Guest => "GUEST",
            Class::Emulator => "EMULATOR",
            Class::Hang => "HANG",
            Class::Unclassified => "UNCLASSIFIED",
        }
    }

    /// The process exit status of a run that stopped in this class.
    pub fn exit_status(self) -> i32 {
        match self {
            Class::Cap => 0,
            Class::Operator => 3,
            Class::Guest => 4,
            Class::Emulator => 5,
            Class::Hang => 6,
            Class::Unclassified => 7,
        }
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.name())
    }
}

/// (prefix of the reason text, class) -- first match wins.
pub const PREFIXES: [(&str, Class); 23] = [
    ("STOP: the run's step cap", Class::Cap),
    ("step budget", Class::Cap),
    ("BUS: ", Class::Emulator),
    ("OPERATOR:", Class::Operator),
    ("no progress", Class::Hang),
    ("console idle spin cap", Class::Hang),
    ("GUEST TERMINATED THE MACHINE", Class::Guest),
    ("GUEST HALTED THE MACHINE", Class::Guest),
    (POWERED_OFF, Class::Guest),
    ("PROGRAM CHECK", Class::Guest),
    ("MACHINE CHECK", Class::Guest),
    ("GUEST INTERRUPT", Class::Guest),
    ("UNIMPLEMENTED INSTRUCTION", Class::Emulator),
    ("NOT MODELLED", Class::Emulator),
    ("solstice:", Class::Emulator),
    ("SERVICE", Class::Emulator),
    ("DMA CROSSES A TCE PAGE", Class::Emulator),
    ("EXTERNAL INTERRUPT STORM", Class::Emulator),
    ("DSEI requested", Class::Emulator),
    ("REAL ADDRESS BEYOND MAIN STORE", Class::Emulator),
    ("I/O SPACE READ", Class::Emulator),
    ("DIRECT-STORE ACCESS NOT SERVICED", Class::Emulator),
    ("EXCEPTION", Class::Emulator),
];

/// How the text of the guest's power-off begins, at every site that stops a run so: the system
/// ended the run on purpose, its power removed.
pub const POWERED_OFF: &str = "GUEST POWERED OFF THE MACHINE";
/// How the text of the guest's halt request begins: how a program run under the simulator
/// environment ends.  A booted system does not end so.
pub const HALTED: &str = "GUEST HALTED THE MACHINE";

/// The stop is the guest's power-off: a GUEST stop whose text begins [`POWERED_OFF`].  Every
/// other GUEST stop -- a machine check, a program check, an interrupt with no delivery vector,
/// a termination, a halt -- is not.
pub fn powered_off(class: Class, reason: &str) -> bool {
    class == Class::Guest && reason.starts_with(POWERED_OFF)
}

/// The stop of a run that reached its step cap (`--stop`), either machine's.
pub fn cap_reached(cap: impl std::fmt::Display) -> String {
    format!("STOP: the run's step cap {cap} reached")
}

/// The class of a stop reason's text; `Unclassified` when no prefix matches.
pub fn classify(reason: &str) -> Class {
    PREFIXES.iter().find(|(prefix, _)| reason.starts_with(prefix)).map_or(Class::Unclassified, |(_, class)| *class)
}

/// What a recorded stop says about a trap that would reach the guest as a Program interrupt.
/// Kept for reading and describing stop packages made before those interrupts were delivered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProgramTrap<'a> {
    /// `unimplemented`, `illegal`, `privileged`, `trap`, `fp`, or nothing.
    pub kind: Option<&'a str>,
    /// The instruction word.
    pub word: Option<u32>,
    /// The processor's own detail of an instruction it does not implement.
    pub what: Option<&'a str>,
}

/// The program interrupt's cause in SRR1, as its bit (IBM numbering: bit n is 1 << (63 - n)):
/// 43 a floating-point enabled exception, 44 an illegal instruction, 45 a privileged
/// instruction, 46 a trap.
pub fn srr1_program_bit(kind: &str) -> Option<u32> {
    match kind {
        "fp" => Some(43),
        "illegal" => Some(44),
        "privileged" => Some(45),
        "trap" => Some(46),
        _ => None,
    }
}

/// (class, cause text, SRR1 status bit) for a recorded program trap. `unimplemented` is the
/// processor's, not the guest's: an EMULATOR stop.
pub fn program_check(trap: &ProgramTrap<'_>) -> (Class, String, Option<u32>) {
    let w = trap.word.map_or(String::new(), |word| format!(", word {word:08x}"));
    let cause = match trap.kind {
        Some("unimplemented") => {
            let what = trap.what.filter(|what| !what.is_empty()).unwrap_or("no detail");
            return (Class::Emulator, format!("UNIMPLEMENTED INSTRUCTION ({what}{w})"), None);
        }
        Some("illegal") => "illegal instruction",
        Some("privileged") => "privileged instruction in problem state",
        Some("trap") => "trap instruction taken",
        _ => return (Class::Guest, format!("PROGRAM CHECK (cause not reported by the processor{w})"), None),
    };
    let bit = trap.kind.and_then(srr1_program_bit);
    (Class::Guest, format!("PROGRAM CHECK ({cause}{w}; SRR1 bit {})", bit.unwrap_or(0)), bit)
}


/// A trap the stop dump names: a program check's cause and the SRR1 bit it would carry.
pub(crate) fn trap_cause(t: &solstice_machine_ppcas::machine::TrapRecord) -> Option<(String, Option<u64>)> {
    if !matches!(t.kind.as_str(), "illegal" | "privileged" | "trap" | "unimplemented") {
        return None;
    }
    let (_, cause, bit) = program_check(&ProgramTrap { kind: Some(&t.kind), word: t.word, what: t.what.as_deref() });
    Some((cause, bit.map(|b| 1u64 << (63 - b))))
}

// -- the state file (`solstice_formats::state`)
solstice_formats::state_enum!(Class { Cap, Operator, Guest, Emulator, Hang, Unclassified });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_classified_by_its_first_matching_prefix() {
        for (reason, class) in [
            ("STOP: the run's step cap 1000 reached", Class::Cap),
            ("step budget 41871424 spent", Class::Cap),
            ("OPERATOR: SIGINT received -- stopped cleanly", Class::Operator),
            ("GUEST POWERED OFF THE MACHINE (B900 3C00)", Class::Guest),
            ("PROGRAM CHECK (illegal instruction, word 00000000; SRR1 bit 44)", Class::Guest),
            ("BUS: a request the bus cannot identify", Class::Emulator),
            ("EXCEPTION ValueError: x", Class::Emulator),
            ("no progress: a lap retired nothing", Class::Hang),
            ("something else", Class::Unclassified),
            ("", Class::Unclassified),
        ] {
            assert_eq!(classify(reason), class, "{reason}");
        }
        assert_eq!(
            [Class::Cap, Class::Operator, Class::Guest, Class::Emulator, Class::Hang, Class::Unclassified].map(Class::exit_status),
            [0, 3, 4, 5, 6, 7]
        );
        assert_eq!(format!("{:<9}|", Class::Guest), "GUEST    |");
    }

    #[test]
    fn only_the_guests_power_off_is_a_power_off() {
        assert!(powered_off(Class::Guest, "GUEST POWERED OFF THE MACHINE (the power-off call)"));
        for reason in [
            "MACHINE CHECK: HWA pin count underflow of frame 000100 (VA 0000000001000100): 0",
            "PROGRAM CHECK (illegal instruction, word 00000000; SRR1 bit 44)",
            "GUEST INTERRUPT machine_check (no delivery vector for it)",
            "GUEST TERMINATED THE MACHINE: TI (0D e4) with R1 = 0001 at 000000001000 in task 000100",
            "GUEST HALTED THE MACHINE (00000001, the halt request) at EA 0x40",
        ] {
            assert_eq!(classify(reason), Class::Guest, "{reason}");
            assert!(!powered_off(Class::Guest, reason), "{reason}");
        }
        // the class decides first, and the text begins so: a power-off named inside another
        // stop's text is not one
        assert!(!powered_off(Class::Operator, "GUEST POWERED OFF THE MACHINE"));
        assert!(!powered_off(Class::Guest, "MACHINE CHECK: after GUEST POWERED OFF THE MACHINE"));
    }

    #[test]
    fn a_program_check_names_its_cause_and_its_status_bit() {
        let trap = |kind| ProgramTrap { kind: Some(kind), word: Some(0x7c00_0008), what: None };
        assert_eq!(
            program_check(&trap("trap")),
            (Class::Guest, "PROGRAM CHECK (trap instruction taken, word 7c000008; SRR1 bit 46)".to_string(), Some(46))
        );
        assert_eq!(program_check(&trap("privileged")).2, Some(45));
        assert_eq!(program_check(&trap("illegal")).2, Some(44));
        assert_eq!(
            program_check(&ProgramTrap { kind: Some("unimplemented"), word: Some(0x1000_0000), what: Some("opcode 4") }),
            (Class::Emulator, "UNIMPLEMENTED INSTRUCTION (opcode 4, word 10000000)".to_string(), None)
        );
        assert_eq!(
            program_check(&ProgramTrap { kind: Some("unimplemented"), word: None, what: None }).1,
            "UNIMPLEMENTED INSTRUCTION (no detail)"
        );
        assert_eq!(
            program_check(&ProgramTrap::default()),
            (Class::Guest, "PROGRAM CHECK (cause not reported by the processor)".to_string(), None)
        );
        assert_eq!(program_check(&trap("fp")).1, "PROGRAM CHECK (cause not reported by the processor, word 7c000008)");
    }
}
