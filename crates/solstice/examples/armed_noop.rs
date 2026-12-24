//! `armed_noop`: the `solstice` command line with one observer that arms every kind the
//! dispatch carries and does nothing with what it is told -- the check that observation cannot
//! move the machine.  A run of it must leave the machine's events, their steps and the external
//! interrupts' deliveries exactly as the plain binary's.
//!
//! It arms: execute sites at the entries of the first 1,000 functions the placed image names
//! (every execution delivered; the first 100 followed), a sampler, a stream of every instruction
//! over a window of 5,000 steps and, from the first sample past that window, a stream of the
//! stack segment r1 is in for 5,000 more, two data watches (one by effective address, one by
//! real), the external interrupts, and a deadline every million steps.  `ARMED_NOOP_KINDS`
//! (comma-separated: execute, sample, stream, watch, interrupts, deadline) arms only those;
//! `ARMED_NOOP_FROM` moves the stream window (default step 20,000,000).  `ARMED_NOOP_DELIVERIES`
//! names a file each external interrupt delivered is written to, one line each (step, pc, source,
//! why): a run arming only `interrupts` -- which adds no callout -- is the plain machine's list.
//! `ARMED_NOOP_ACCESSES` names a file each data-watch access is written to (arm, step, pc, EA,
//! real, load/store, size).
//! Memory-pattern scans can be bounded with `ARMED_NOOP_SCAN_REAL_START`,
//! `ARMED_NOOP_SCAN_REAL_LENGTH`, `ARMED_NOOP_SCAN_STEP_FROM`, and
//! `ARMED_NOOP_SCAN_STEP_TO`.  Values accept decimal or a `0x` hexadecimal prefix.
//! `ARMED_NOOP_EXEC_EA_RANGE=START+LENGTH` arms a focused effective-address range.
//! `ARMED_NOOP_EXEC_STATE` records the GPRs at every execution hit; when
//! `ARMED_NOOP_EXEC_R3_BYTES` or `ARMED_NOOP_EXEC_R4_BYTES` is set, it also
//! records that many bytes at the corresponding argument register.
//!
//!     cargo run --release --example armed_noop -- boot DIR ...

use std::process::ExitCode;

use solstice_system::boot::BootRequest;
use solstice_system::cli::{self, Extension};
use std::io::Write;

use solstice_system::solstice_observe::{
    Access, Accesses, ArmId, Budget, ContextNamer, Ctx, Deadline, Delivery, ExecuteArm, Hit, Key,
    Insn, Observer, Site, Stream, StreamArm, WatchArm,
};

struct ArmedNoop {
    kinds: Vec<String>,
    from: u64,
    sampler: Option<ArmId>,
    segment_armed: bool,
    deliveries: Option<std::fs::File>,
    accesses: Option<std::fs::File>,
    executions: Option<std::fs::File>,
    execution_state: Option<(std::fs::File, u64, u64)>,
    instructions: Option<std::fs::File>,
    execute_stream_at: Option<(u64, u64)>,
    scan: Option<(ArmId, Vec<Vec<u8>>, std::fs::File)>,
    scan_armed_reals: Vec<u64>,
    scan_real_start: u64,
    scan_real_length: Option<u64>,
    scan_step_from: u64,
    scan_step_to: u64,
}

impl ArmedNoop {
    fn wants(&self, kind: &str) -> bool {
        self.kinds.iter().any(|k| k == kind)
    }
}

impl Observer for ArmedNoop {
    fn name(&self) -> &str {
        "armed-noop"
    }

    fn arm(&mut self, cx: &mut Ctx<'_>) -> Result<(), String> {
        if self.wants("execute") {
            let mut names: Vec<String> = Vec::new();
            if std::env::var_os("ARMED_NOOP_EXEC_ENV_ONLY").is_none() {
                if let Some(symbols) = cx.probe.symbols() {
                    'tables: for t in symbols.tables() {
                        for row in &t.table.rows {
                            if !names.contains(&row.name) {
                                names.push(row.name.clone());
                            }
                            if names.len() == 1000 {
                                break 'tables;
                            }
                        }
                    }
                }
            }
            let mut followed = ExecuteArm::new("first 100 functions, followed").follow();
            let mut every = ExecuteArm::new("next 900 functions");
            for (i, n) in names.into_iter().enumerate() {
                if i < 100 {
                    followed = followed.site(Site::Symbol(n));
                } else {
                    every = every.site(Site::Symbol(n));
                }
            }
            cx.execute(followed.budget(Budget::Every));
            cx.execute(every.budget(Budget::Every));
            if let Ok(value) = std::env::var("ARMED_NOOP_EXEC_EA") {
                let ea = u64::from_str_radix(value.trim_start_matches("0x"), 16)
                    .map_err(|e| format!("ARMED_NOOP_EXEC_EA {value:?}: {e}"))?;
                cx.execute(
                    ExecuteArm::new("environment effective address")
                        .site(Site::Ea(ea))
                        .budget(Budget::Every),
                );
            }
            if let Ok(value) = std::env::var("ARMED_NOOP_EXEC_EA_RANGE") {
                let parse =
                    |text: &str| u64::from_str_radix(text.trim().trim_start_matches("0x"), 16);
                for item in value.split(',') {
                    let (start, length) = item.split_once('+').ok_or_else(|| {
                        "ARMED_NOOP_EXEC_EA_RANGE requires comma-separated START+LENGTH values"
                            .to_string()
                    })?;
                    let start =
                        parse(start).map_err(|e| format!("ARMED_NOOP_EXEC_EA_RANGE start: {e}"))?;
                    let length = parse(length)
                        .map_err(|e| format!("ARMED_NOOP_EXEC_EA_RANGE length: {e}"))?;
                    let arm = ExecuteArm::new("environment effective-address range")
                        .range(Site::Ea(start), length)
                        .budget(Budget::Every);
                    cx.execute(if std::env::var_os("ARMED_NOOP_EXEC_FOLLOW").is_some() {
                        arm.follow()
                    } else {
                        arm
                    });
                }
            }
            if let Ok(value) = std::env::var("ARMED_NOOP_EXEC_REAL") {
                let real = u64::from_str_radix(value.trim_start_matches("0x"), 16)
                    .map_err(|e| format!("ARMED_NOOP_EXEC_REAL {value:?}: {e}"))?;
                cx.execute(
                    ExecuteArm::new("environment real address")
                        .site(Site::Real(real))
                        .budget(Budget::Every),
                );
            }
            if let Ok(value) = std::env::var("ARMED_NOOP_EXEC_REAL_RANGE") {
                let (start, length) = value.split_once('+').ok_or_else(|| {
                    "ARMED_NOOP_EXEC_REAL_RANGE requires START+LENGTH".to_string()
                })?;
                let parse =
                    |text: &str| u64::from_str_radix(text.trim().trim_start_matches("0x"), 16);
                let start =
                    parse(start).map_err(|e| format!("ARMED_NOOP_EXEC_REAL_RANGE start: {e}"))?;
                let length =
                    parse(length).map_err(|e| format!("ARMED_NOOP_EXEC_REAL_RANGE length: {e}"))?;
                cx.execute(
                    ExecuteArm::new("environment real-address range")
                        .range(Site::Real(start), length)
                        .budget(Budget::Every),
                );
            }
        }
        if self.wants("sample") {
            self.sampler = Some(cx.sample("every callout"));
        }
        if self.wants("stream") {
            cx.stream(StreamArm {
                label: "every instruction".into(),
                stream: Stream::All,
                from: self.from,
                to: self.from + 5_000,
            });
        }
        if self.wants("watch") {
            // the first MB as real-mode code addresses it (bit 0 set), and by real
            let w = WatchArm {
                label: "the first MB by EA".into(),
                lo: 1 << 63,
                len: 0x10_0000,
                key: Key::Ea,
                accesses: Accesses::Both,
                from: 0,
                to: u64::MAX,
                cap: 100_000,
            };
            cx.watch(w.clone());
            cx.watch(WatchArm {
                label: "the first MB by real, stores".into(),
                lo: 0,
                key: Key::Real,
                accesses: Accesses::Stores,
                cap: 1_000,
                ..w
            });
            if let Ok(value) = std::env::var("ARMED_NOOP_WATCH_EA") {
                let ea = u64::from_str_radix(value.trim_start_matches("0x"), 16)
                    .map_err(|e| format!("ARMED_NOOP_WATCH_EA {value:?}: {e}"))?;
                cx.watch(WatchArm {
                    label: "environment effective address".into(),
                    lo: ea,
                    len: 16,
                    key: Key::Ea,
                    accesses: Accesses::Both,
                    from: 0,
                    to: u64::MAX,
                    cap: 1_000,
                });
            }
        }
        if self.wants("interrupts") {
            cx.interrupts("external");
        }
        if self.wants("deadline") {
            let period = std::env::var("ARMED_NOOP_DEADLINE_PERIOD")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1_000_000);
            let id = cx.deadline(
                "periodic",
                Deadline::Every {
                    period,
                    first: None,
                },
            );
            if let (Ok(hex), Ok(path)) = (
                std::env::var("ARMED_NOOP_SCAN_HEX"),
                std::env::var("ARMED_NOOP_SCAN_RESULTS"),
            ) {
                let needles = hex
                    .split(',')
                    .map(|part| {
                        if part.len() % 2 != 0 {
                            return Err("must contain complete bytes".to_string());
                        }
                        let bytes = (0..part.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&part[i..i + 2], 16))
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|e| e.to_string())?;
                        if bytes.is_empty() {
                            return Err("must not be empty".to_string());
                        }
                        Ok(bytes)
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("ARMED_NOOP_SCAN_HEX: {e}"))?;
                let file = std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?;
                self.scan = Some((id, needles, file));
            }
        }
        Ok(())
    }

    fn execute(&mut self, cx: &mut Ctx<'_>, hit: &Hit) {
        if let Some((at, length)) = self.execute_stream_at {
            if hit.ea == at {
                cx.stream(StreamArm {
                    label: format!("after execute {at:#x}"),
                    stream: Stream::All,
                    from: hit.step,
                    to: hit.step.saturating_add(length),
                });
            }
        }
        if let Some(file) = self.executions.as_mut() {
            let _ = writeln!(
                file,
                "{} {:#x} {:#x} {} {} {}",
                hit.step, hit.ea, hit.real, hit.reason, hit.delivery, hit.leaving
            );
        }
        if let Some((file, r3_bytes, r4_bytes)) = self.execution_state.as_mut() {
            let registers = (0..32)
                .map(|number| {
                    format!(
                        "r{number}={:#x}",
                        cx.probe
                            .reg(solstice_system::solstice_observe::Register::Gpr(number))
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let r3 = cx
                .probe
                .reg(solstice_system::solstice_observe::Register::Gpr(3));
            let memory = if *r3_bytes == 0 {
                String::new()
            } else {
                cx.probe
                    .read_ea(r3, *r3_bytes)
                    .map(|bytes| {
                        format!(
                            " r3_bytes={}",
                            bytes
                                .iter()
                                .map(|byte| format!("{byte:02x}"))
                                .collect::<String>()
                        )
                    })
                    .unwrap_or_else(|| " r3_bytes=unmapped".to_string())
            };
            let r4 = cx
                .probe
                .reg(solstice_system::solstice_observe::Register::Gpr(4));
            let memory_r4 = if *r4_bytes == 0 {
                String::new()
            } else {
                cx.probe
                    .read_ea(r4, *r4_bytes)
                    .map(|bytes| {
                        format!(
                            " r4_bytes={}",
                            bytes
                                .iter()
                                .map(|byte| format!("{byte:02x}"))
                                .collect::<String>()
                        )
                    })
                    .unwrap_or_else(|| " r4_bytes=unmapped".to_string())
            };
            let _ = writeln!(file, "{} {:#x} {}{}{}", hit.step, hit.ea, registers, memory, memory_r4);
        }
        // from the first sample past the window: the stack segment r1 is in, for 5,000 steps
        if Some(hit.arm) == self.sampler && !self.segment_armed && hit.step > self.from + 5_000 {
            self.segment_armed = true;
            let r1 = cx
                .probe
                .reg(solstice_system::solstice_observe::Register::Gpr(1));
            let from = hit.step + 1;
            cx.stream(StreamArm {
                label: "r1's stack segment".into(),
                stream: Stream::StackSegment(r1),
                from,
                to: from + 5_000,
            });
        }
    }

    fn deadline(&mut self, cx: &mut Ctx<'_>, arm: ArmId, due: u64) {
        if self.scan.as_ref().is_some_and(|(id, _, _)| *id == arm) {
            if due < self.scan_step_from || due > self.scan_step_to {
                return;
            }
            let (_, needles, file) = self.scan.as_mut().unwrap();
            let mut matches = vec![Vec::new(); needles.len()];
            let mut base = self.scan_real_start;
            let end = self
                .scan_real_length
                .map(|length| base.saturating_add(length));
            let mut carry = Vec::new();
            loop {
                let requested = end
                    .map(|limit| limit.saturating_sub(base).min(1024 * 1024))
                    .unwrap_or(1024 * 1024);
                if requested == 0 {
                    break;
                }
                let Some(block) = cx.probe.read_real(base, requested as usize) else {
                    break;
                };
                let mut data = std::mem::take(&mut carry);
                let prefix = data.len() as u64;
                data.extend_from_slice(&block);
                for (index, needle) in needles.iter().enumerate() {
                    for (at, window) in data.windows(needle.len()).enumerate() {
                        if window == needle {
                            matches[index].push(base - prefix + at as u64);
                        }
                    }
                }
                let keep = needles
                    .iter()
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(1)
                    .min(data.len());
                carry = data[data.len() - keep..].to_vec();
                base += block.len() as u64;
            }
            let _ = writeln!(
                file,
                "{} {}",
                due,
                matches
                    .iter()
                    .enumerate()
                    .map(|(index, found)| format!(
                        "{index}={}",
                        found
                            .iter()
                            .map(|v| format!("{v:#x}"))
                            .collect::<Vec<_>>()
                            .join(",")
                    ))
                    .collect::<Vec<_>>()
                    .join(";")
            );
            if std::env::var_os("ARMED_NOOP_SCAN_ARM_EXECUTE").is_some() {
                for real in matches.into_iter().flatten() {
                    if !self.scan_armed_reals.contains(&real) {
                        self.scan_armed_reals.push(real);
                        cx.execute(
                            ExecuteArm::new("scanner-discovered real address")
                                .site(Site::Real(real))
                                .budget(Budget::Every),
                        );
                    }
                }
            }
        }
    }

    fn instruction(&mut self, _cx: &mut Ctx<'_>, insn: &Insn) {
        if let Some(file) = self.instructions.as_mut() {
            let _ = writeln!(file, "{} {} {:#x} {:#x} {:08x} {:#x}",
                             insn.arm, insn.step, insn.ea, insn.real,
                             insn.word, insn.r1);
        }
    }

    fn access(&mut self, _cx: &mut Ctx<'_>, a: &Access) {
        if let Some(f) = self.accesses.as_mut() {
            let _ = writeln!(
                f,
                "{} {} {:#x} {:#x} {:#x} {} {}",
                a.arm,
                a.step,
                a.pc,
                a.ea,
                a.real,
                if a.store { "store" } else { "load" },
                a.size
            );
        }
    }

    fn interrupt(&mut self, _cx: &mut Ctx<'_>, d: &Delivery) {
        if let Some(f) = self.deliveries.as_mut() {
            let _ = writeln!(f, "{} {:#x} {:#x} {}", d.step, d.pc, d.xisr, d.why);
        }
    }
}

struct Ext;

impl Extension for Ext {
    fn program(&self) -> &str {
        "armed_noop"
    }

    fn observers(
        &mut self,
        _req: &BootRequest,
    ) -> Result<(Vec<Box<dyn Observer>>, Vec<Box<dyn ContextNamer>>), String> {
        let kinds = std::env::var("ARMED_NOOP_KINDS")
            .unwrap_or_else(|_| "execute,sample,stream,watch,interrupts,deadline".to_string());
        let from = std::env::var("ARMED_NOOP_FROM")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20_000_000);
        let deliveries = match std::env::var("ARMED_NOOP_DELIVERIES") {
            Ok(path) => Some(std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?),
            Err(_) => None,
        };
        let accesses = match std::env::var("ARMED_NOOP_ACCESSES") {
            Ok(path) => Some(std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?),
            Err(_) => None,
        };
        let executions = match std::env::var("ARMED_NOOP_EXECUTIONS") {
            Ok(path) => Some(std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?),
            Err(_) => None,
        };
        let parse_u64 = |name: &str, default: u64| -> Result<u64, String> {
            match std::env::var(name) {
                Ok(value) => {
                    let text = value.trim();
                    if let Some(hex) = text.strip_prefix("0x") {
                        u64::from_str_radix(hex, 16).map_err(|e| format!("{name} {value:?}: {e}"))
                    } else {
                        text.parse().map_err(|e| format!("{name} {value:?}: {e}"))
                    }
                }
                Err(_) => Ok(default),
            }
        };
        let execution_state = match std::env::var("ARMED_NOOP_EXEC_STATE") {
            Ok(path) => {
                let r3_bytes = parse_u64("ARMED_NOOP_EXEC_R3_BYTES", 0)?;
                let r4_bytes = parse_u64("ARMED_NOOP_EXEC_R4_BYTES", 0)?;
                Some((
                    std::fs::File::create(&path).map_err(|e| format!("{path}: {e}"))?,
                    r3_bytes,
                    r4_bytes,
                ))
            }
            Err(_) => None,
        };
        let instructions = match std::env::var("ARMED_NOOP_INSTRUCTIONS") {
            Ok(path) => Some(std::fs::File::create(&path)
                .map_err(|e| format!("{path}: {e}"))?),
            Err(_) => None,
        };
        let execute_stream_at = match std::env::var("ARMED_NOOP_EXEC_STREAM_AT") {
            Ok(value) => Some((
                u64::from_str_radix(value.trim_start_matches("0x"), 16)
                    .map_err(|e| format!("ARMED_NOOP_EXEC_STREAM_AT {value:?}: {e}"))?,
                parse_u64("ARMED_NOOP_EXEC_STREAM_LENGTH", 256)?,
            )),
            Err(_) => None,
        };
        let scan_real_start = parse_u64("ARMED_NOOP_SCAN_REAL_START", 0)?;
        let scan_real_length = std::env::var_os("ARMED_NOOP_SCAN_REAL_LENGTH")
            .map(|_| parse_u64("ARMED_NOOP_SCAN_REAL_LENGTH", 0))
            .transpose()?;
        let scan_step_from = parse_u64("ARMED_NOOP_SCAN_STEP_FROM", 0)?;
        let scan_step_to = parse_u64("ARMED_NOOP_SCAN_STEP_TO", u64::MAX)?;
        let o = ArmedNoop {
            kinds: kinds.split(',').map(|k| k.trim().to_string()).collect(),
            from,
            sampler: None,
            segment_armed: false,
            deliveries,
            accesses,
            executions,
            execution_state,
            instructions,
            execute_stream_at,
            scan: None,
            scan_armed_reals: Vec::new(),
            scan_real_start,
            scan_real_length,
            scan_step_from,
            scan_step_to,
        };
        Ok((vec![Box::new(o)], Vec::new()))
    }
}

fn main() -> ExitCode {
    let code = cli::main(std::env::args().collect(), &mut Ext);
    ExitCode::from(code.clamp(0, 255) as u8)
}
