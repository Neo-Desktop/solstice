//! The twinax stations' traffic, routed once for both machines: a 5250 write the display took
//! goes to the station's TN5250 client, its panels and the operator log; print data goes to the
//! station's printer; a change of a station's system-available indicator is said, told the
//! client and kept.  The machine's bus answers [`StationCalls`] for its displays; the run
//! answers [`Stations`] for its log, its consoles and printers, and what it keeps of them.

use std::collections::BTreeMap;
use std::io;

use solstice_bus::ioa::{ConsoleEvent, WriteKind};
use solstice_devices::display::ReadKind;
use solstice_machine_ppcas::machine::Machine;

use super::Chassis;
use crate::bus;
use crate::console::{Console, Deferred};
use crate::link::{self, TH_RH};
use crate::panel::{ConsolePanels, PanelLog};
use crate::printer::{Printer, PrinterLog, Tally};
use crate::twinax::{Lu, StationPort};

/// The machine's calls that route a twinax station's traffic, each by its LU: the operator's
/// records, keys and negative responses to the station's display, and its screen, image and
/// system-available indicator back.  A machine answers them from its bus; a test answers them
/// itself, to see which station each went to without a bus.
pub trait StationCalls {
    fn console_input(&mut self, port: StationPort, rec: &[u8], lu: Lu) -> String;
    fn console_key(&mut self, port: StationPort, key: &str, lu: Lu) -> String;
    fn console_negative(&mut self, port: StationPort, sense: &[u8], write: Option<u64>, lu: Lu) -> String;
    fn console_screen(&self, port: StationPort, lu: Lu) -> Option<solstice_devices::Rendered>;
    fn console_image(&self, port: StationPort, lu: Lu) -> Option<Vec<u8>>;
    /// The display's system-available indicator, when the bus can read it.
    fn console_system_available(&self, port: StationPort, lu: Lu) -> Option<bool>;
}

impl StationCalls for Machine {
    fn console_input(&mut self, port: StationPort, rec: &[u8], lu: Lu) -> String {
        Machine::console_input(self, port.into(), rec, lu.into())
    }
    fn console_key(&mut self, port: StationPort, key: &str, lu: Lu) -> String {
        Machine::console_key(self, port.into(), key, lu.into())
    }
    fn console_negative(&mut self, port: StationPort, sense: &[u8], write: Option<u64>, lu: Lu) -> String {
        Machine::console_negative(self, port.into(), sense, write, lu.into())
    }
    fn console_screen(&self, port: StationPort, lu: Lu) -> Option<solstice_devices::Rendered> {
        Machine::console_screen(self, port.into(), lu.into())
    }
    fn console_image(&self, port: StationPort, lu: Lu) -> Option<Vec<u8>> {
        Machine::console_image(self, port.into(), lu.into())
    }
    fn console_system_available(&self, port: StationPort, lu: Lu) -> Option<bool> {
        Machine::console_system_available(self, port.into(), lu.into())
    }
}

/// The run's consoles and printers, borrowed together.
pub(crate) struct Parts<'a> {
    pub(crate) chassis: &'a mut Chassis,
    pub(crate) printers: &'a mut BTreeMap<Lu, Printer>,
}

/// What the routing counts for the run's reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Counted {
    /// A panel written to a station's display.
    PanelWritten,
    /// A write the system made while no LU-LU session was bound on the console.
    UnboundWrite,
    /// A read taken away from a station.
    Discard,
}

/// The run as the stations' routing writes to it: its operator log (the panels' and the
/// printers' lines and events), its consoles and printers, the stations' system-available
/// indicators as last said, its counts, and the run loop's console-read policy.
pub(crate) trait Stations: PanelLog + PrinterLog {
    fn parts(&mut self) -> Parts<'_>;
    /// A station's panels, taken out while `f` writes the log through them.
    fn with_panels(&mut self, lu: Lu, f: &mut dyn FnMut(&mut ConsolePanels, &mut dyn PanelLog));
    /// The station's system-available indicator as last said (`None`: not yet).
    fn available(&self, lu: Lu) -> Option<bool>;
    fn set_available(&mut self, lu: Lu, on: bool);
    fn count(&mut self, what: Counted);
    /// The console's read is armed (a panel awaits the operator), or gone.
    fn console_read(&mut self, armed: bool);
}

fn say<S: Stations>(s: &mut S, line: &str) {
    PanelLog::say(s, line)
}

/// An event of a station's console: through its panels, which name the station, when it has
/// its own.
fn console_event<S: Stations>(s: &mut S, lu: Lu, kind: &str, text: &str) {
    let own = s.parts().chassis.consoles.get(&lu).is_some_and(|c| c.panels.is_some());
    if own {
        s.with_panels(lu, &mut |p, h| p.event(h, kind, text));
    } else {
        PanelLog::event(s, kind, text);
    }
}

/// The links' threads' lines and operator records, and the front panel wire's fact echoes,
/// said on the run's thread.
pub(crate) fn flush_deferred<S: Stations>(s: &mut S) {
    s.parts().chassis.say_echoes();
    let lus: Vec<Lu> = s.parts().chassis.consoles.keys().copied().collect();
    for lu in lus {
        let deferred = s.parts().chassis.consoles[&lu].take_deferred();
        for d in deferred {
            match d {
                Deferred::Say(line) => say(s, &line),
                Deferred::LinkLine(line) => s.with_panels(lu, &mut |p, h| p.link_line(h, &line)),
                Deferred::Operator(rec) => s.with_panels(lu, &mut |p, h| p.operator(h, &rec)),
                Deferred::OperatorKey(name) => s.with_panels(lu, &mut |p, h| p.operator_key(h, &name)),
            }
        }
    }
}

/// One of the bus's console events, routed: the display's client, panels and indicator, or
/// the printer on its LU.
pub(crate) fn route<S: Stations>(s: &mut S, m: &mut dyn StationCalls, ev: &ConsoleEvent) {
    match ev {
        ConsoleEvent::Write { step, conn, port, lu, lsid: _, kind, definite, frame } => {
            let w = Write { step: *step, conn: *conn, port: StationPort::from(*port), lu: Lu::from(*lu), kind: *kind, definite: *definite, frame };
            write(s, m, &w);
        }
        ConsoleEvent::Discard { step, port, lu, reason, records } => discard(s, *step, *port, Lu::from(*lu), reason, *records),
        ConsoleEvent::Repaint { port, lu, .. } => repaint(s, m, StationPort::from(*port), Lu::from(*lu)),
        ConsoleEvent::Availability { step, port, lu, system_available, what } => {
            availability(s, m, *step, StationPort::from(*port), Lu::from(*lu), *system_available, what)
        }
        ConsoleEvent::Rejected { step, port, lu, sense, why } => rejected(s, m, *step, StationPort::from(*port), Lu::from(*lu), *sense, why),
    }
}

/// A 5250 write the controller took, as the routing reads it.
struct Write<'f> {
    step: u64,
    conn: u32,
    port: StationPort,
    lu: Lu,
    kind: WriteKind,
    definite: bool,
    /// The TH, the RH and the datastream.
    frame: &'f [u8],
}

impl Write<'_> {
    /// A 5250 console write (the datastream's escape 0x04 after the TH + RH) other than the
    /// query the display answers itself.
    fn is_panel(&self) -> bool {
        self.frame.get(TH_RH) == Some(&0x04) && self.kind != WriteKind::Read(ReadKind::Query)
    }

    /// The trace's line for the write: its step, connection, port (and the station's LU, but
    /// the console's), kind, response mode and first bytes.
    fn line(&self, lu: Option<Lu>) -> String {
        let lu = lu.map_or(String::new(), |lu| format!(" LU {lu}"));
        format!(
            "BUS| 0x0d10 write step {} conn {} port {}{lu} kind {} {} len {:#x}  {}{}",
            self.step,
            self.conn,
            self.port,
            self.kind.name(),
            if self.definite { "definite-response (+RSP owed)" } else { "ERI (no +RSP owed)" },
            self.frame.len(),
            link::hex(&self.frame[..self.frame.len().min(16)]),
            if self.frame.len() > 16 { " ..." } else { "" }
        )
    }
}

/// The read commands among a rendered screen's, with the panels written.
fn panel_reads<S: Stations>(s: &mut S, lu: Lu, w: &Write, got: solstice_devices::Rendered) -> Vec<String> {
    let scr = bus::screen_of(got);
    let reads: Vec<String> = scr.commands.iter().map(|(n, _)| n.clone()).filter(|n| bus::READS.contains(&n.as_str())).collect();
    s.with_panels(lu, &mut |p, h| p.panel(h, w.frame, Some(&scr), &reads));
    reads
}

/// A 5250 write the display took: the operator's copy of the panel, or print data to the
/// printer on its LU.
fn write<S: Stations>(s: &mut S, m: &mut dyn StationCalls, w: &Write) {
    if w.kind == WriteKind::Print {
        if !with_printer(s, w.lu, |p, u| p.write(w.frame, u)) {
            say(s, &format!("BUS| print data for LU {}, which has no printer", w.lu));
        }
        return;
    }
    if w.lu != Lu::CONSOLE {
        station_write(s, m, w);
        return;
    }
    say(s, &w.line(None));
    // not a 5250 console write, or the query the display answers itself: logged only
    if !w.is_panel() {
        return;
    }
    say(s, &format!("CONSOLE| frame len {:#x}: {}", w.frame.len(), link::hex(&w.frame[..w.frame.len().min(0x2000)])));
    let available_now = m.console_system_available(w.port, Lu::CONSOLE).unwrap_or(true);
    if !available_now {
        // guest output while no LU-LU session is bound: never hidden, always said
        s.count(Counted::UnboundWrite);
        say(
            s,
            &format!(
                "CONSOLE| FINDING: a {:#x}-byte write reached the display on port {} while no LU-LU session is bound \
                 (system not available); it is delivered all the same",
                w.frame.len(),
                w.port
            ),
        );
        PanelLog::event(s, "CONSOLE", "FINDING: the system wrote the display while no LU-LU session is bound; the write is shown.");
    }
    let reads = match m.console_screen(w.port, Lu::CONSOLE) {
        None => {
            say(s, &format!("CONSOLE| a {:#x}-byte write reached port {}, which has no display attached", w.frame.len(), w.port));
            Vec::new()
        }
        Some(got) => panel_reads(s, Lu::CONSOLE, w, got),
    };
    s.count(Counted::PanelWritten);
    if s.parts().chassis.consoles.get(&Lu::CONSOLE).map_or(true, |c| c.link.is_none()) {
        // no client: with nothing to answer it the panel waits, and the run loop's console
        // policy reads these
        if !reads.is_empty() && !w.definite {
            s.console_read(true);
        }
        return;
    }
    let indicator = if available_now { " (system available)" } else { " (system NOT available)" };
    if send_write(s, m, w, "CONSOLE| ", !reads.is_empty(), indicator) && !reads.is_empty() {
        s.console_read(true);
    }
}

/// A 5250 write for a twinax station other than the console: its operator's copy of the
/// panel, on that station's own listener.  The run loop's console policy is the console's,
/// and not touched.
fn station_write<S: Stations>(s: &mut S, m: &mut dyn StationCalls, w: &Write) {
    let tag = s.parts().chassis.consoles.get(&w.lu).map_or_else(|| format!("TWINAX LU {}| ", w.lu), Console::tag);
    say(s, &w.line(Some(w.lu)));
    if !w.is_panel() || !s.parts().chassis.consoles.contains_key(&w.lu) {
        return;
    }
    let reads = match m.console_screen(w.port, w.lu) {
        None => Vec::new(),
        Some(got) => panel_reads(s, w.lu, w, got),
    };
    s.count(Counted::PanelWritten);
    if s.parts().chassis.consoles[&w.lu].link.is_some() {
        send_write(s, m, w, &tag, !reads.is_empty(), "");
    }
}

/// A write the display took, to the station's client: the display's screen image first, then
/// the write's datastream (its TH + RH dropped) as a status screen or a panel, named the
/// system's by its step.  True when it went as a panel, whatever `send_panel` did with it.
fn send_write<S: Stations>(s: &mut S, m: &mut dyn StationCalls, w: &Write, tag: &str, reads: bool, note: &str) -> bool {
    let link = s.parts().chassis.consoles[&w.lu].link.clone().expect("a link");
    if let Some(image) = m.console_image(w.port, w.lu) {
        link.set_screen_image(&image);
    }
    let ds = &w.frame[TH_RH.min(w.frame.len())..];
    if w.definite {
        let how = link.send_status(ds, Some(w.step));
        flush_deferred(s); // what the link said on this thread, in its place
        say(s, &format!("{tag}status screen {:#x} bytes {how}{note}", w.frame.len()));
        return false;
    }
    let how = link.send_panel(ds, Some(w.step));
    flush_deferred(s);
    say(
        s,
        &format!(
            "{tag}panel {:#x} bytes {}{}{note}",
            w.frame.len(),
            if how == "sent" { "sent to the client".to_string() } else { format!("not sent to the client ({how})") },
            if reads { "; read armed, awaiting the operator" } else { " (no read)" }
        ),
    );
    true
}

/// The controller took a station's read away and emptied its queue: what this side still
/// holds for that read is discarded too.
fn discard<S: Stations>(s: &mut S, step: u64, port: u16, lu: Lu, text: &str, records: usize) {
    let reason = if text.is_empty() { "the read is gone".to_string() } else { text.to_string() };
    let mut n = 0;
    let found = s.parts().chassis.consoles.get(&lu).map(|con| (con.discard(), con.tag(), con.primary));
    if let Some((gone, tag, primary)) = found {
        if primary {
            s.console_read(false);
        }
        for r in &gone {
            say(
                s,
                &format!(
                    "{tag}operator record {} DISCARDED from the queue: {reason} at step {step} (it answered the {:#x}-byte panel armed \
                     near step {})",
                    link::record_head(&r.rec),
                    r.framelen,
                    r.step
                ),
            );
            s.with_panels(lu, &mut |p, h| p.operator_discarded(h, &r.rec, &reason));
        }
        n = gone.len();
    }
    if n != 0 || records != 0 {
        s.count(Counted::Discard);
        say(s, &format!("CONSOLE| read gone on port {port} ({text}): {records} record(s) discarded at the station, {n} here"));
    }
}

/// A transition that can change whether the system can write the station.  The display's
/// "system available" state -- an LU-LU session bound on the station -- is read from the
/// display where the bus can read it, else it is the transition's.  While it is off, a TN5250
/// client is shown "System not available" (the link's prompt, never the display's); at the
/// BIND that turns it on, the client is sent the display's screen as it is.
fn availability<S: Stations>(s: &mut S, m: &mut dyn StationCalls, step: u64, port: StationPort, lu: Lu, system_available: bool, what: &str) {
    // a printer's session ending (the writer releases the device with an UNBIND) is the end
    // of what it was printing
    let printed = with_printer(s, lu, |p, u| {
        let session = if system_available { "bound" } else { "not bound" };
        PrinterLog::say(u, &format!("PRINTER {}| step {step}: {what} -- session {session}", p.name));
        p.bound = system_available;
        if system_available {
            return Ok(());
        }
        p.close(&format!("the session ended: {what}"), u).map(drop)
    });
    if printed {
        return;
    }
    let available = m.console_system_available(port, lu).unwrap_or(system_available);
    let tag = s.parts().chassis.consoles.get(&lu).map_or_else(|| "CONSOLE| ".to_string(), Console::tag);
    say(
        s,
        &format!(
            "{tag}step {step} port {port}{}: {what} -- system {}available",
            if lu != Lu::CONSOLE { format!(" LU {lu}") } else { String::new() },
            if available { "" } else { "NOT " }
        ),
    );
    if Some(available) != s.available(lu) {
        s.set_available(lu, available);
        let text = format!(
            "The display station's system-available indicator is {} ({what}).",
            if available { "ON: an LU-LU session is bound" } else { "OFF: no LU-LU session is bound" }
        );
        console_event(s, lu, "CONSOLE", &text);
    }
    let Some(link) = s.parts().chassis.consoles.get(&lu).and_then(|c| c.link.clone()) else { return };
    if available {
        if let Some(image) = m.console_image(port, lu) {
            link.set_screen_image(&image);
        }
        link.station_bound();
    } else {
        link.station_unbound(bus::unavailable_reason(what));
    }
    flush_deferred(s);
}

/// The display changed with no write from the system behind it (the system request line): the
/// client is repainted with the display's screen.
fn repaint<S: Stations>(s: &mut S, m: &mut dyn StationCalls, port: StationPort, lu: Lu) {
    let Some(link) = s.parts().chassis.consoles.get(&lu).and_then(|c| c.link.clone()) else { return };
    let Some(image) = m.console_image(port, lu).filter(|i| !i.is_empty()) else { return };
    link.set_screen_image(&image);
    link.send_panel(&image, None);
    flush_deferred(s);
}

/// The display rejected the system's write (a command it does not support): the controller
/// sends the system the negative response in place of any +RSP.  The client was not sent the
/// write, so it is repainted with the display's screen.
fn rejected<S: Stations>(s: &mut S, m: &mut dyn StationCalls, step: u64, port: StationPort, lu: Lu, sense: u32, why: &str) {
    let tag = s.parts().chassis.consoles.get(&lu).map_or_else(|| format!("TWINAX LU {lu}| "), Console::tag);
    say(
        s,
        &format!(
            "{tag}the display rejected the write of step {step} with sense {sense:08X} ({why}): the controller sends the system the \
             negative response; the client is repainted"
        ),
    );
    console_event(
        s,
        lu,
        "CONSOLE",
        &format!("The display rejected the system's write (sense {sense:08X}: {why}); the controller sends the system the negative response."),
    );
    repaint(s, m, port, lu);
}

// -- the printers -------------------------------------------------------------------------------

/// The printer on `lu`, taken out while `act` writes its job (the printer writes the log
/// through the run) and put back, its fact on the panel published; a job that could not be
/// written is said.  False when `lu` has no printer.
pub(crate) fn with_printer<S: Stations>(s: &mut S, lu: Lu, act: impl FnOnce(&mut Printer, &mut S) -> io::Result<()>) -> bool {
    let Some(mut printer) = s.parts().printers.remove(&lu) else { return false };
    if let Err(e) = act(&mut printer, s) {
        say(s, &format!("PRINTER {}| the job could not be written: {}", printer.name, link::strerror(&e)));
    }
    let Parts { chassis, printers } = s.parts();
    chassis.show_printer(lu, &printer);
    printers.insert(lu, printer);
    true
}

/// Each printer's job closed, `why` on its last page.  The printers end with the IPL, their
/// sessions with it; what they printed stays on the panel's count.
pub(crate) fn close_printers<S: Stations>(s: &mut S, why: &str) {
    let lus: Vec<Lu> = s.parts().printers.keys().copied().collect();
    for lu in lus {
        with_printer(s, lu, |p, u| {
            let closed = p.close(why, u).map(drop);
            u.parts().chassis.printer_closed(lu, p);
            closed
        });
    }
    let printed = printed(s);
    if let Ok(mut c) = s.parts().chassis.counters.lock() {
        c.printer = printed;
    }
}

/// What the printers took and printed: the run's earlier IPLs' and this IPL's.
pub(crate) fn printed<S: Stations>(s: &mut S) -> Tally {
    let Parts { chassis, printers } = s.parts();
    chassis.printed_with(printers)
}
