//! End-to-end tests for the snippet runner (`cargo test -p solstice-cpu-ppcas` runs them), on synthetic code only.
//!
//! The instruction words are hand-encoded, each verified against
//! `/usr/bin/powerpc64-linux-gnu-as`:
//!   38630001  addi r3,r3,1
//!   38210001  addi r1,r1,1
//!   90640000  stw  r3,0(r4)
//!   80a40000  lwz  r5,0(r4)
//!   48000000  b    .            (branch to self)
//!   4e800020  blr
//!   00000000  an illegal word

use crate::run::Stop;
use crate::{run, spec};

fn outcome(text: &str) -> run::Outcome {
    let s = spec::parse(text).expect("parse");
    run::run(&s)
}

/// A clean return through the sentinel, with the expected register and a preserved one held.
#[test]
fn passing_run() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        r3 = "0x41"
        r1 = "0x7f00"
        lr = "return-sentinel"
        [[memory]]
        at = "0x1000"
        hex = "38630001 4e800020"
        [expect.registers]
        r3 = "0x42"
        [expect]
        preserved = ["r1"]
        "#,
    );
    assert_eq!(o.stop, Stop::Sentinel);
    assert!(o.passed(), "{:?}", o.mismatches);
    assert_eq!(o.retired, 2);
}

/// A wrong expected register value is reported, not silently accepted.
#[test]
fn failing_assertion() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        r3 = "0x41"
        lr = "return-sentinel"
        [[memory]]
        at = "0x1000"
        hex = "38630001 4e800020"
        [expect.registers]
        r3 = "0x999"
        "#,
    );
    assert_eq!(o.stop, Stop::Sentinel);
    assert!(!o.passed());
    assert!(matches!(
        o.mismatches.as_slice(),
        [run::Mismatch::Register { expected: 0x999, actual: 0x42, .. }]
    ));
}

/// A register the snippet claims to preserve but changes is reported.
#[test]
fn changed_preserved_register() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        r1 = "0x100"
        lr = "return-sentinel"
        [[memory]]
        at = "0x1000"
        hex = "38210001 4e800020"
        [expect]
        preserved = ["r1"]
        "#,
    );
    assert_eq!(o.stop, Stop::Sentinel);
    assert!(!o.passed());
    assert!(matches!(
        o.mismatches.as_slice(),
        [run::Mismatch::Preserved { initial: 0x100, actual: 0x101, .. }]
    ));
}

/// A loop that never returns is cut off at the instruction limit.
#[test]
fn instruction_limit() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [stop]
        limit = 50
        [[memory]]
        at = "0x1000"
        hex = "48000000"
        "#,
    );
    assert_eq!(o.stop, Stop::InstructionLimit);
    assert!(!o.passed());
    assert_eq!(o.retired, 50);
}

/// A load from a page nothing backs is a structured fault, not a panic.
#[test]
fn unmapped_access() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        r4 = "0x50000"
        lr = "return-sentinel"
        [[memory]]
        at = "0x1000"
        hex = "80a40000 4e800020"
        "#,
    );
    match o.stop {
        Stop::Fault { kind, address, .. } => {
            assert_eq!(kind, "unmapped");
            assert_eq!(address, Some(0x50000));
        }
        other => panic!("expected an unmapped fault, got {other:?}"),
    }
    assert!(!o.passed());
}

/// The sentinel stops the run exactly when the return reaches it; a memory assertion holds.
#[test]
fn sentinel_stop_and_memory() {
    let o = outcome(
        r#"
        pc = "handler"
        [labels]
        handler = "0x1000"
        buffer  = "0x8000"
        [registers]
        r3 = "0x11170100"
        r4 = "buffer"
        lr = "return-sentinel"
        [[memory]]
        at = "handler"
        hex = "90640000 4e800020"
        [[memory]]
        at = "buffer"
        zeros = 16
        [[expect.memory]]
        at = "buffer"
        hex = "11170100"
        "#,
    );
    assert_eq!(o.stop, Stop::Sentinel);
    assert!(o.passed(), "{:?}", o.mismatches);
}

/// An explicit stop address halts before the named instruction.
#[test]
fn explicit_stop_address() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        r3 = "0"
        [stop]
        address = "0x1008"
        [[memory]]
        at = "0x1000"
        hex = "38630001 38630001 38630001"
        "#,
    );
    assert_eq!(o.stop, Stop::Address);
    // Two of the three adds ran before 0x1008.
    assert_eq!(o.retired, 2);
    assert_eq!(o.final_pc, 0x1008);
}

/// An illegal instruction word is a structured fault.
#[test]
fn illegal_instruction() {
    let o = outcome(
        r#"
        pc = "0x1000"
        [registers]
        lr = "return-sentinel"
        [[memory]]
        at = "0x1000"
        hex = "00000000"
        "#,
    );
    match o.stop {
        Stop::Fault { kind, pc, .. } => {
            assert_eq!(pc, 0x1000);
            assert!(matches!(kind, "illegal" | "unimplemented"), "kind {kind}");
        }
        other => panic!("expected a fault, got {other:?}"),
    }
}

/// A malformed input is an error, not a panic.
#[test]
fn bad_input_is_an_error() {
    assert!(spec::parse("pc = \"nonsense-label\"\n").is_err());
    assert!(spec::parse("ram = \"0x1000\"\n").is_err()); // no pc
}
