//! The machine's wall clock: under `[clock] source = host` the IMPI processor's time of day
//! follows the host's time as the machine reports it (`ProcessorClock::host_time`), within
//! [`WALL_LEAD`] of it and never below it ([`solstice_cpu_impi::system::TodClock::follow`]);
//! the wait state naps instead of jumping.  [`IdleNotes`] is the observer that tells the
//! operator's log about a long wait under it: which timer the processor waits for, how far
//! ahead of the wall it lies, and who armed it.

use solstice_cpu_impi::address::VirtualAddress;
use solstice_cpu_impi::system::names::ebcdic;
use solstice_cpu_impi::system::observe::{Flow, Observer, Timer, View};
use solstice_cpu_impi::system::{Cpu, TOD_US};

/// How far the instructions and the wait state may carry the time of day ahead of the host's
/// time as the machine last reported it: 10 ms.
pub const WALL_LEAD: u64 = 10_000 * TOD_US;

/// A wait of over a second under the host's time, described once for the operator's log.
#[derive(Debug, Default)]
pub struct IdleNotes {
    /// The timer value last described.
    noted: u128,
    /// Who armed interval timer 2 / the clock comparator: (instruction address, task).
    it2_by: Option<(u64, String)>,
    cc_by: Option<(u64, String)>,
    notes: Vec<String>,
}

/// The running task's name as the processor's trace names it: TDE+F2, or the TDE's address when
/// the field holds no text; `(wait)` with no task.
fn task_text(cpu: &Cpu) -> String {
    let Some(t) = cpu.cur.map(u64::from) else { return "(wait)".into() };
    let raw = &cpu.mem.ram()[(t + 0xF2) as usize..(t + 0xF8) as usize];
    let n = ebcdic(raw).trim_matches(|c| c == '\0' || c == ' ').to_string();
    if n.is_empty() || n.chars().any(|c| c.is_control()) {
        format!("{t:06X}")
    } else {
        n
    }
}

impl Observer for IdleNotes {
    fn timer_armed(&mut self, view: &View<'_>, timer: Timer) {
        let by = Some((view.at.bits(), task_text(view.cpu)));
        match timer {
            Timer::IntervalTimer2 => self.it2_by = by,
            Timer::ClockComparator => self.cc_by = by,
        }
    }

    fn idle(&mut self, view: &View<'_>) -> Flow {
        let c = &view.cpu.clock;
        if c.reference.is_none() {
            return Flow::Run;
        }
        let Some(t) = [c.it2, c.clkcmp_due()].into_iter().flatten().min() else { return Flow::Run };
        if t <= c.time as u128 {
            return Flow::Run;
        }
        let ahead = (t - c.time as u128) as f64 / (TOD_US as f64 * 1e6);
        if ahead > 1.0 && t != self.noted {
            self.noted = t;
            let which = if c.it2 == Some(t) { Timer::IntervalTimer2 } else { Timer::ClockComparator };
            self.notes.push(format!(
                "CLOCK| step {}: every task waits; the next timer is {} at the machine's time {t:016X}, {ahead:.1} s ahead of the wall ({:016X}; TOD {:016X}){}",
                view.cpu.steps,
                which.name(),
                c.time,
                c.tod(),
                if c.it2_rep { "; interval timer 2 repeats" } else { "" }
            ));
            let by = match which {
                Timer::IntervalTimer2 => &self.it2_by,
                Timer::ClockComparator => &self.cc_by,
            };
            if let Some((pc, task)) = by {
                let w = VirtualAddress::new(*pc);
                self.notes.push(format!("CLOCK|   armed by {task} at {w} ({pc:012X})"));
            }
        }
        Flow::Run
    }

    fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }
}
