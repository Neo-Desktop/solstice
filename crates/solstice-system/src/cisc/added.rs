//! What a CISC run adds to the machine's own observers: the debugger, when `[debug]
//! console_listen` asks for one, or `[debug] on_fatal = "debugger"` asks for a postmortem.  The
//! machine crate is generic over what a system adds ([`solstice_machine_impi::Observers`]).

use crate::debug::discovery::{self, Endpoint};
use crate::system::Refused;
use crate::vm::Chassis;
use solstice_machine_impi::{Bundle, Debugger, Modules};

/// The IMPI processor with this system's observers.
pub type Processor = solstice_machine_impi::Processor<Added>;
/// The CISC machine with this system's observers.
pub type Machine = solstice_machine_impi::Machine<Added>;

/// The debugger, when one is attached.
pub type Added = Option<Debugger>;

/// The observers of a fresh IPL: the machine's own; the debugger comes at [`attach`].
pub fn observers(_: &Bundle) -> solstice_machine_impi::Observers<Added> {
    solstice_machine_impi::observers(None)
}

/// What the debugger said since the last look.
pub fn notes(cpu: &mut Processor) -> Vec<String> {
    solstice_machine_impi::added(cpu.observer_mut()).as_mut().map(Debugger::take_notes).unwrap_or_default()
}

/// The debugger taken off an ending IPL, for the next.
pub fn detach(cpu: &mut Processor) -> Option<Box<Debugger>> {
    solstice_machine_impi::added(cpu.observer_mut()).take().map(Box::new)
}

/// `[debug] console_listen` attaches the debugger (`console_commands` = its first commands; its
/// log-mode reports go to the session's `debugger.log`).  `[debug] on_fatal = "debugger"`
/// (`--debug-on-fatal`) attaches it too, for a postmortem: with no endpoint of its own it
/// listens on [`crate::debug::options::POSTMORTEM_LISTEN`], any free port, and with no
/// breakpoint it pauses only at a fatal stop, which it holds until a client lets it go (every
/// halt but the operator's stops it: `Debugger`'s `halted`).  The address it listens on is named
/// in the session's `console.port` ([`crate::debug::discovery::Endpoint::Console`], an internal
/// debugger's), withdrawn when the run ends.  A re-IPL keeps the debugger of the IPL before it
/// (`carried`: the listener, the breakpoints, the client); only the first IPL listens and runs
/// the first commands.
///
/// Refused when a postmortem was asked for and the debugger cannot listen: the run would
/// otherwise end at its fatal stop without the hold it was declared to have.
pub fn attach(cpu: &mut Processor, chassis: &mut Chassis, bundle: &Bundle, carried: Option<Box<Debugger>>) -> Result<(), Refused> {
    // (boot refused an endpoint that does not parse)
    let debug = &chassis.config.debug;
    let (asked, postmortem) = match (crate::debug::options::console(debug), crate::debug::options::postmortem(debug)) {
        (Ok(Some(addr)), Ok(p)) => (addr, p.is_some()),
        (_, Ok(Some(addr))) => (addr, true),
        _ => return Ok(()),
    };
    let modules = Modules::from_bundle(&bundle.vlic);
    let census = std::rc::Rc::new(solstice_machine_impi::census(cpu.observer()).clone());
    let mut d = match carried {
        Some(mut d) => {
            let note = d.reset_for_ipl(modules, chassis.ipl_number);
            chassis.session.say(&format!("IMPI| the debugger carries over to IPL {} on {}", chassis.ipl_number, d.addr()));
            for l in note.lines() {
                chassis.session.say(&format!("IMPI| debugger: {l}"));
            }
            *d
        }
        None => match Debugger::listen(asked, modules, &chassis.session.dir.join("debugger.log")) {
            Ok(mut d) => {
                let addr = d.addr();
                // a trap waiting for its client gives way to the operator's stop signal
                d.abandon_when(Box::new(crate::sys::signal_pending));
                d.first(&chassis.config.debug.console_commands);
                chassis.session.say(&format!("IMPI| the debugger listens on {addr}"));
                if let Err(e) = discovery::publish(&chassis.session.dir, Endpoint::Console, addr) {
                    chassis.session.say(&format!("IMPI| {}: {e}", chassis.session.dir.join(discovery::CONSOLE_PORT_FILE).display()));
                }
                if postmortem {
                    // an event: the operator's terminal and events.jsonl say the run is armed
                    chassis.session.run_event("DEBUG", &format!(
                        "[debug] on_fatal = \"debugger\": a fatal stop (a check stop, a machine check, an instruction not implemented, a bus or IOP stop) holds the machine at the fatal instruction until a client on {addr} lets it go (`nc {} {}`, named in {}/{}, an {} debugger; `q` or `kill` ends the run)",
                        addr.ip(),
                        addr.port(),
                        chassis.session.dir.display(),
                        discovery::CONSOLE_PORT_FILE,
                        Endpoint::Console.kind().name()
                    ));
                }
                d
            }
            Err(e) => {
                let why = format!("the debugger cannot listen on {asked}: {e}{}", crate::link::bind_refusal(&e));
                if postmortem {
                    return Err(Refused(format!("[debug] on_fatal = \"debugger\": {why}")));
                }
                chassis.session.say(&format!("IMPI| {why}"));
                return Ok(());
            }
        },
    };
    d.census(census);
    *solstice_machine_impi::added(cpu.observer_mut()) = Some(d);
    Ok(())
}

/// The run ended: the session no longer names the debugger's endpoint.
pub fn withdraw(session: &std::path::Path) {
    let _ = std::fs::remove_file(session.join(discovery::CONSOLE_PORT_FILE));
}
