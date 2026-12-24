//! The outcome as a human summary and as JSON.

use solstice_formats::json::{Object, Value};

use crate::run::{Mismatch, Outcome, Stop};

/// A one-screen human summary of the outcome.
pub fn human(o: &Outcome) -> String {
    let mut s = String::new();
    s.push_str(if o.passed() { "PASS\n" } else { "FAIL\n" });
    s.push_str(&format!("stop: {}\n", stop_line(&o.stop)));
    s.push_str(&format!("final pc: {:#018x}\n", o.final_pc));
    s.push_str(&format!("retired: {}\n", o.retired));
    if o.mismatches.is_empty() {
        s.push_str("mismatches: none\n");
    } else {
        s.push_str(&format!("mismatches: {}\n", o.mismatches.len()));
        for m in &o.mismatches {
            s.push_str(&format!("  {}\n", mismatch_line(m)));
        }
    }
    s
}

fn stop_line(stop: &Stop) -> String {
    match stop {
        Stop::Sentinel => "return-sentinel".into(),
        Stop::Address => "stop-address".into(),
        Stop::InstructionLimit => "instruction-limit".into(),
        Stop::Fault { kind, pc, address, word } => {
            let mut t = format!("fault {kind} at pc {pc:#018x}");
            if let Some(a) = address {
                t.push_str(&format!(" address {a:#018x}"));
            }
            if let Some(w) = word {
                t.push_str(&format!(" word {w:#010x}"));
            }
            t
        }
    }
}

fn mismatch_line(m: &Mismatch) -> String {
    match m {
        Mismatch::Register { reg, expected, actual } => {
            format!("register {reg}: expected {expected:#018x}, actual {actual:#018x}")
        }
        Mismatch::Preserved { reg, initial, actual } => {
            format!("preserved {reg}: was {initial:#018x}, now {actual:#018x}")
        }
        Mismatch::Memory { at, offset, expected, actual, unmapped } => {
            if *unmapped {
                format!(
                    "memory at {at:#018x}: unmapped from offset {offset}; expected {}",
                    hex(expected)
                )
            } else {
                format!(
                    "memory at {at:#018x}: differs at offset {offset}; expected {}, actual {}",
                    hex(expected),
                    hex(actual)
                )
            }
        }
    }
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for byte in b {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

/// The outcome as a JSON object: `passed`, `stop`, `final_pc`, `retired`, `mismatches`.
pub fn json(o: &Outcome) -> Value {
    let mut root = Object::new();
    root.set("passed", o.passed());
    root.set("stop", stop_json(&o.stop));
    root.set("final_pc", hex18(o.final_pc));
    root.set("retired", o.retired as i64);
    let mismatches: Vec<Value> = o.mismatches.iter().map(mismatch_json).collect();
    root.set("mismatches", mismatches);
    Value::Object(root)
}

fn stop_json(stop: &Stop) -> Value {
    let mut o = Object::new();
    match stop {
        Stop::Sentinel => {
            o.set("reason", "sentinel");
        }
        Stop::Address => {
            o.set("reason", "stop_address");
        }
        Stop::InstructionLimit => {
            o.set("reason", "instruction_limit");
        }
        Stop::Fault { kind, pc, address, word } => {
            o.set("reason", "fault");
            o.set("kind", *kind);
            o.set("pc", hex18(*pc));
            if let Some(a) = address {
                o.set("address", hex18(*a));
            }
            if let Some(w) = word {
                o.set("word", format!("{w:#010x}"));
            }
        }
    }
    Value::Object(o)
}

fn mismatch_json(m: &Mismatch) -> Value {
    let mut o = Object::new();
    match m {
        Mismatch::Register { reg, expected, actual } => {
            o.set("what", "register");
            o.set("register", reg.clone());
            o.set("expected", hex18(*expected));
            o.set("actual", hex18(*actual));
        }
        Mismatch::Preserved { reg, initial, actual } => {
            o.set("what", "preserved");
            o.set("register", reg.clone());
            o.set("initial", hex18(*initial));
            o.set("actual", hex18(*actual));
        }
        Mismatch::Memory { at, offset, expected, actual, unmapped } => {
            o.set("what", "memory");
            o.set("at", hex18(*at));
            o.set("offset", *offset as i64);
            o.set("expected", hex(expected));
            o.set("actual", hex(actual));
            o.set("unmapped", *unmapped);
        }
    }
    Value::Object(o)
}

fn hex18(v: u64) -> String {
    format!("{v:#018x}")
}
