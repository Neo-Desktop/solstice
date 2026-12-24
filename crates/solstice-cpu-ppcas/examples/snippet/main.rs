//! `cargo run -p solstice-cpu-ppcas --example snippet -- FILE [--json]`: run a PowerPC AS snippet
//! described in TOML over [`solstice_cpu_ppcas::Cpu`] alone -- no machine, bus or operating-system
//! image -- and report the result.  The exit code is 0 on a pass, 1 on a failed assertion or a
//! non-clean stop, and 2 on a usage or input error.
//!
//! A snippet is a block of instruction words placed at a real address, with initial
//! registers, memory ranges and a stop condition.  It runs in real (identity-mapped) mode by
//! default, stops at a return sentinel, an explicit address or an instruction limit, and the
//! final registers and memory are checked against what the snippet declares it must produce
//! and leave unchanged.  Every runtime fault is a value in [`run::Stop`], never a panic.
//!
//! * [`spec`]   -- the TOML input and how it parses (docs/snippet.md)
//! * [`run`]    -- running the snippet and comparing the result
//! * [`report`] -- the outcome as text and as JSON

use std::process::ExitCode;

mod report;
mod run;
mod spec;
#[cfg(test)]
mod tests;

const USAGE: &str = "usage: cargo run -p solstice-cpu-ppcas --example snippet -- FILE [--json]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut file: Option<String> = None;
    let mut as_json = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            s if s.starts_with('-') => {
                eprintln!("snippet: unknown argument {s}");
                return ExitCode::from(2);
            }
            _ if file.is_none() => file = Some(arg.clone()),
            _ => {
                eprintln!("snippet: one FILE only");
                return ExitCode::from(2);
            }
        }
    }
    let Some(file) = file else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("snippet: {file}: {e}");
            return ExitCode::from(2);
        }
    };
    let spec = match spec::parse(&text) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("snippet: {file}: {e}");
            return ExitCode::from(2);
        }
    };

    let outcome = run::run(&spec);
    if as_json {
        println!("{}", report::json(&outcome).dump());
    } else {
        print!("{}", report::human(&outcome));
    }
    ExitCode::from(if outcome.passed() { 0 } else { 1 })
}
