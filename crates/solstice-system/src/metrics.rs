//! The front panel's activity meters: what each lamp shows, where its number comes from, and
//! the wire the panel feeds its viewers.
//!
//! A source reads one plain number of a [`Counters`] snapshot the machine's thread republishes
//! at each crossing; the sampler reads the snapshot on its own thread.  `counter` is a
//! cumulative, monotonically non-decreasing count the window differentiates into a rate (a
//! dropped sample costs nothing); `gauge` an instantaneous level.
//!
//! ```text
//!     ACT| M <key> <kind> <unit> <scale|-> <group> <blink_for|-> <label...>   once per metric
//!     ACT| S <t> <key>:<value> <key>:<value> ...                  one per sample, cumulative
//! ```

/// FULL SCALE PER LAMP, a calibration of the machine's own pace (not the real drives'): lamp
/// 10 of the processor bar is 32,000 k instructions per wall second; of the optical bar 1 MB/s
/// served; of the DASD bar 2 MB/s served; the tape bar's is declared equal to the optical's;
/// the LAN bars' 400 frames a second; the printer's 44 KB/s of SCS taken, the highest
/// second of a V4R4 run's 8 MB spooled file.
pub const FULL_SCALE_CPU_K: f64 = 32000.0;
pub const FULL_SCALE_OPT: f64 = 1048576.0;
pub const FULL_SCALE_DASD: f64 = 2097152.0;
pub const FULL_SCALE_TAPE: f64 = 1048576.0;
pub const FULL_SCALE_LAN: f64 = 400.0;
pub const FULL_SCALE_PRINTER: f64 = 45056.0;

use std::sync::Arc;

use solstice_machine_ppcas::machine::BusSample;

use crate::bus::LanFrames;
use crate::printer::Tally;
use crate::run::Step;
use crate::viewer::{dasd_unit_key, DASD_UNIT_GROUP, PRINTER_BAR};

/// What the machine's thread republishes for the sampler: plain numbers, cumulative.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counters {
    pub steps: Step,
    /// Whether the processor is in its wait state: no task dispatched, as a machine that knows
    /// it publishes it (the CISC processors); `None` from a machine that does not, for which
    /// the sampler reads it from the time base moving for an idle request since the last sample
    /// (the RISC ones).
    pub waiting: Option<bool>,
    /// Instructions the processor executed, where its steps also count the time its wait
    /// state passed (the CISC processors); `None` = the steps are the instructions.
    pub executed: Option<u64>,
    /// External interrupts actually vectored.
    pub external: u64,
    pub decrementer: u64,
    /// The bus sample (`Machine::panel_sample`); zeros before the first.
    pub bus: BusSample,
    /// 1 while a console read is armed and unanswered.
    pub operator_waiting: bool,
    pub lan_io: Option<LanFrames>,
    /// The printers' counts, every IPL's of the run.
    pub printer: Tally,
    /// The operations each disk unit has served this IPL, by its index (`Machine::dasd_unit_ops`).
    pub dasd_units: Vec<u64>,
}

/// The units a run's chassis declares that have meters of their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Units {
    /// The disk units: a lamp each.
    pub disks: usize,
    pub optical: bool,
    pub tape: bool,
    pub lan: bool,
    pub printer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    /// A state shown as its lamp alone: lit while its value is not 0, no number beside it.
    Lamp,
}

/// One metric: its key (a short stable token on the wire), kind, unit, source, full scale (a
/// rate per second for a counter, a level for a gauge; `None` = a number and a blink, not a
/// bar), group, and the metric this one is the OPERATION COUNT for (`blink_for`).
#[derive(Clone)]
pub struct Metric {
    pub key: String,
    pub label: String,
    pub kind: Kind,
    pub unit: &'static str,
    pub source: Source,
    pub scale: Option<f64>,
    pub group: &'static str,
    pub blink_for: Option<&'static str>,
}

/// The processor meter's count: the instructions executed where the machine counts them apart
/// from its steps, else the steps.
fn instructions(c: &Counters) -> f64 {
    c.executed.unwrap_or(c.steps.0) as f64
}

/// Where a metric's number comes from: a read of the counters, on the sampler's thread.
pub type Source = Arc<dyn Fn(&Counters) -> f64 + Send + Sync>;

/// The metrics, in registration order (the window's row order follows it); re-registering a
/// key REPLACES it in place.
#[derive(Clone, Default)]
pub struct Registry {
    pub metrics: Vec<Metric>,
}

impl Registry {
    pub fn register(&mut self, m: Metric) {
        match self.metrics.iter_mut().find(|x| x.key == m.key) {
            Some(slot) => *slot = m,
            None => self.metrics.push(m),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn counter(&mut self, key: impl Into<String>, label: impl Into<String>, unit: &'static str, source: impl Fn(&Counters) -> f64 + Send + Sync + 'static, scale: Option<f64>, group: &'static str, blink_for: Option<&'static str>) {
        self.register(Metric { key: key.into(), label: label.into(), kind: Kind::Counter, unit, source: Arc::new(source), scale, group, blink_for });
    }

    fn gauge(&mut self, key: &'static str, label: &'static str, unit: &'static str, source: impl Fn(&Counters) -> f64 + Send + Sync + 'static, scale: Option<f64>, group: &'static str) {
        self.register(Metric { key: key.into(), label: label.into(), kind: Kind::Gauge, unit, source: Arc::new(source), scale, group, blink_for: None });
    }

    /// Register what the machine already counts.
    pub fn register_machine(&mut self) {
        self.counter("cpu", "PROCESSOR", "instructions", instructions, None, "machine", None);
        // the wait state itself, as the machine's own panel shows it: a lamp, lit while the
        // processor waits
        self.register(Metric { key: "idle".into(), label: "IDLE".into(), kind: Kind::Lamp, unit: "state", source: Arc::new(|c: &Counters| if c.waiting == Some(true) { 1.0 } else { 0.0 }), scale: None, group: "machine", blink_for: None });
        self.counter("ext", "EXTERNAL", "interrupts", |c| c.external as f64, None, "machine", None);
        self.counter("dec", "DECREMENTER", "interrupts", |c| c.decrementer as f64, None, "machine", None);
        self.counter("bus", "BUS", "op-ends", |c| c.bus.posted as f64, Some(64.0), "bus", None);
        self.gauge("ipcf", "IPCF", "connections", |c| c.bus.connections as f64, None, "bus");
        self.gauge("oper", "OPERATOR", "waiting", |c| if c.operator_waiting { 1.0 } else { 0.0 }, None, "console");
    }

    /// This run's metrics: the machine's own, then the storage units', the LAN port's and the
    /// printers'.
    pub fn register_run(&mut self, units: Units) {
        self.register_machine();
        if units.optical {
            self.counter("optb", "OPTICAL", "bytes", |c| c.bus.optical_bytes as f64, Some(FULL_SCALE_OPT), "storage", None);
            self.counter("opto", "OPTICAL OPS", "ops", |c| c.bus.optical_ops as f64, None, "storage", Some("optb"));
        }
        self.counter("dasdb", "DASD", "bytes", |c| c.bus.dasd_bytes as f64, Some(FULL_SCALE_DASD), "storage", None);
        self.counter("dasdo", "DASD OPS", "ops", |c| c.bus.dasd_ops as f64, None, "storage", Some("dasdb"));
        // each disk unit's operations: its lamp on the MACHINE glass
        for n in 0..units.disks {
            self.counter(dasd_unit_key(n), format!("DASD {}", n + 1), "ops", move |c| c.dasd_units.get(n).copied().unwrap_or(0) as f64, None, DASD_UNIT_GROUP, None);
        }
        if units.tape {
            self.counter("tapeb", "TAPE", "bytes", |c| c.bus.tape_bytes as f64, Some(FULL_SCALE_TAPE), "storage", None);
            self.counter("tapeo", "TAPE OPS", "ops", |c| c.bus.tape_ops as f64, None, "storage", Some("tapeb"));
        }
        // the processor bar's full scale, on the machine's own `cpu` metric (re-registering a
        // key replaces it, in place)
        self.counter("cpu", "PROCESSOR", "instructions", instructions, Some(1000.0 * FULL_SCALE_CPU_K), "machine", None);
        if units.lan {
            self.counter("lanin", "LAN IN", "frames", |c| c.lan_io.map_or(0.0, |l| l.received as f64), Some(FULL_SCALE_LAN), "lan", None);
            self.counter("lanout", "LAN OUT", "frames", |c| c.lan_io.map_or(0.0, |l| l.sent as f64), Some(FULL_SCALE_LAN), "lan", None);
        }
        // the printers together: the SCS they take a bar, its lamp blinking per write (each
        // printer's jobs and pages are its MACHINE| fact)
        if units.printer {
            self.counter(PRINTER_BAR, "PRINTER", "bytes", |c| c.printer.bytes as f64, Some(FULL_SCALE_PRINTER), "printer", None);
            self.counter("prto", "PRINTER OPS", "writes", |c| c.printer.writes as f64, None, "printer", Some(PRINTER_BAR));
        }
    }

    /// One `ACT| M ...` line per metric, declaring what the window is about to be fed.
    pub fn header_lines(&self) -> Vec<String> {
        self.metrics
            .iter()
            .map(|m| {
                format!(
                    "ACT| M {} {} {} {} {} {} {}",
                    m.key,
                    match m.kind {
                        Kind::Counter => "counter",
                        Kind::Gauge => "gauge",
                        Kind::Lamp => "lamp",
                    },
                    m.unit,
                    m.scale.map_or("-".to_string(), py_g),
                    m.group,
                    m.blink_for.unwrap_or("-"),
                    m.label
                )
            })
            .collect()
    }

    /// Every metric's value, in registration order.
    pub fn snapshot(&self, c: &Counters) -> Vec<(&str, f64)> {
        self.metrics.iter().map(|m| (m.key.as_str(), (m.source)(c))).collect()
    }
}

/// `ACT| S <t> k:v ...`.  Integers go out as integers: a sample is read by a parser, not by a
/// person.
pub fn sample_line(t: f64, values: &[(&str, f64)]) -> String {
    let parts: Vec<String> = values
        .iter()
        .map(|(k, v)| if v.fract() == 0.0 { format!("{k}:{}", *v as i64) } else { format!("{k}:{v:.3}") })
        .collect();
    format!("ACT| S {t:.3} {}", parts.join(" "))
}

/// `%g`: six significant digits, the exponent form outside 1e-4 .. 1e6, trailing
/// zeros dropped.
pub fn py_g(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let exp = v.abs().log10().floor() as i32;
    if !(-4..6).contains(&exp) {
        let s = format!("{v:.5e}");
        let (mantissa, e) = s.split_once('e').unwrap_or((&s, "0"));
        let mantissa = if mantissa.contains('.') { mantissa.trim_end_matches('0').trim_end_matches('.') } else { mantissa };
        let e: i32 = e.parse().unwrap_or(0);
        return format!("{mantissa}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    let s = format!("{v:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_lines_spell_their_numbers_as_g() {
        assert_eq!(py_g(32000000.0), "3.2e+07");
        assert_eq!(py_g(1048576.0), "1.04858e+06");
        assert_eq!(py_g(2097152.0), "2.09715e+06");
        assert_eq!(py_g(4000.0), "4000");
        assert_eq!(py_g(64.0), "64");
        assert_eq!(py_g(400.0), "400");
        assert_eq!(py_g(10.0), "10");
        let mut r = Registry::default();
        r.register_run(Units { optical: true, tape: true, ..Units::default() });
        let h = r.header_lines();
        assert_eq!(h[0], "ACT| M cpu counter instructions 3.2e+07 machine - PROCESSOR");
        assert_eq!(h[2], "ACT| M ext counter interrupts - machine - EXTERNAL");
        assert_eq!(h[5], "ACT| M ipcf gauge connections - bus - IPCF");
        assert_eq!(h[8], "ACT| M opto counter ops - storage optb OPTICAL OPS");
        assert_eq!(h.len(), 13);
        let bus = BusSample { optical_bytes: 1, optical_ops: 2, dasd_bytes: 3, dasd_ops: 4, posted: 7, connections: 2, ..BusSample::default() };
        let c = Counters { steps: Step(12), bus, operator_waiting: true, ..Counters::default() };
        assert_eq!(sample_line(0.1, &r.snapshot(&c)), "ACT| S 0.100 cpu:12 idle:0 ext:0 dec:0 bus:7 ipcf:2 oper:1 optb:1 opto:2 dasdb:3 dasdo:4 tapeb:0 tapeo:0");
    }

    /// A CISC machine's own counts: the instructions it executed, even none (a resumed machine
    /// before its first count, whose steps are restored), and its wait state as it publishes it.
    #[test]
    fn a_machine_that_counts_its_instructions_and_its_wait_is_read_as_it_says() {
        let mut r = Registry::default();
        r.register_run(Units::default());
        let c = Counters { steps: Step(5_000), executed: Some(0), waiting: Some(true), ..Counters::default() };
        assert!(sample_line(0.1, &r.snapshot(&c)).contains("cpu:0 idle:1"), "{}", sample_line(0.1, &r.snapshot(&c)));
        let risc = Counters { steps: Step(5_000), ..Counters::default() };
        assert!(sample_line(0.1, &r.snapshot(&risc)).contains("cpu:5000 idle:0"));
    }

    #[test]
    fn a_machine_with_a_lan_port_has_lan_in_and_lan_out_meters_and_one_without_has_none() {
        let mut r = Registry::default();
        r.register_run(Units { lan: true, ..Units::default() });
        let lan: Vec<&Metric> = r.metrics.iter().filter(|m| m.group == "lan").collect();
        assert_eq!(lan.iter().map(|m| (m.key.as_str(), m.label.as_str(), m.unit)).collect::<Vec<_>>(), [("lanin", "LAN IN", "frames"), ("lanout", "LAN OUT", "frames")]);
        assert!(lan.iter().all(|m| matches!(m.kind, Kind::Counter) && m.scale == Some(FULL_SCALE_LAN)));
        assert!(r.header_lines().iter().any(|h| h.starts_with("ACT| M lanin counter frames 400 lan - LAN IN")), "{:?}", r.header_lines());
        // no sample taken yet reads 0; the port's (in, out) once one is
        let value = |c: &Counters, key: &str| r.snapshot(c).iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        assert_eq!(value(&Counters::default(), "lanin"), Some(0.0));
        let c = Counters { lan_io: Some(LanFrames { received: 17, sent: 9 }), ..Counters::default() };
        assert_eq!((value(&c, "lanin"), value(&c, "lanout")), (Some(17.0), Some(9.0)));
        let mut none = Registry::default();
        none.register_run(Units::default());
        assert!(!none.metrics.iter().any(|m| m.key == "lanin" || m.key == "lanout"));
    }

    #[test]
    fn each_disk_unit_has_a_lamp_of_its_own() {
        let mut r = Registry::default();
        r.register_run(Units { disks: 3, ..Units::default() });
        let units: Vec<&Metric> = r.metrics.iter().filter(|m| m.group == DASD_UNIT_GROUP).collect();
        assert_eq!(units.iter().map(|m| (m.key.as_str(), m.label.as_str())).collect::<Vec<_>>(), [("dasd0", "DASD 1"), ("dasd1", "DASD 2"), ("dasd2", "DASD 3")]);
        assert!(units.iter().all(|m| m.scale.is_none() && m.blink_for.is_none()));
        assert!(r.header_lines().contains(&"ACT| M dasd1 counter ops - dasd-unit - DASD 2".to_string()));
        // a unit the IPL has not reached yet reads 0
        let c = Counters { dasd_units: vec![7, 9], ..Counters::default() };
        let line = sample_line(1.0, &r.snapshot(&c));
        assert!(line.contains(" dasd0:7 dasd1:9 dasd2:0"), "{line}");
        // the viewer draws them as lamps, not cells
        let mut m = crate::viewer::Meters::default();
        for d in r.header_lines().iter().filter_map(|l| crate::viewer::parse_declaration(l)) {
            m.declare(d);
        }
        assert!(m.cells().iter().all(|c| c.group != DASD_UNIT_GROUP) && m.bars().iter().all(|b| b.group != DASD_UNIT_GROUP));
    }

    #[test]
    fn a_machine_with_a_printer_has_its_bar_and_one_without_has_none() {
        let mut r = Registry::default();
        r.register_run(Units { printer: true, ..Units::default() });
        let printer: Vec<&Metric> = r.metrics.iter().filter(|m| m.group == "printer").collect();
        assert_eq!(
            printer.iter().map(|m| (m.key.as_str(), m.label.as_str(), m.unit, m.scale, m.blink_for)).collect::<Vec<_>>(),
            [("prtb", "PRINTER", "bytes", Some(FULL_SCALE_PRINTER), None), ("prto", "PRINTER OPS", "writes", None, Some("prtb"))]
        );
        assert!(printer.iter().all(|m| matches!(m.kind, Kind::Counter)));
        let h = r.header_lines();
        assert!(h.contains(&"ACT| M prtb counter bytes 45056 printer - PRINTER".to_string()), "{h:?}");
        assert!(h.contains(&"ACT| M prto counter writes - printer prtb PRINTER OPS".to_string()), "{h:?}");
        let c = Counters { printer: Tally { bytes: 1200, writes: 9, jobs: 2, pages: 5 }, ..Counters::default() };
        let line = sample_line(1.0, &r.snapshot(&c));
        assert!(line.ends_with(" prtb:1200 prto:9"), "{line}");
        let mut none = Registry::default();
        none.register_run(Units { tape: true, lan: true, ..Units::default() });
        assert!(!none.metrics.iter().any(|m| m.group == "printer"));
        assert!(!none.metrics.iter().any(|m| m.key == "optb" || m.key == "opto"), "no optical drive, no optical meter");
    }
}
