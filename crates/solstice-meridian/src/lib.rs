//! Meridian: carries Solstice machines' SDLC lines onto 802.2 LLC2 on an Ethernet, over TCP to
//! another data link switch (DLSw, RFC 1795), or as circuits of a snusnu concentrator, one
//! converter per line, each its own thread.
//!
//! A Meridian runs as the `meridian` program, its machines' lines each a serial pseudowire over
//! UDP, or inside a machine's own run ([`start`]), its lines that machine's, each a [`pair`]'s
//! end.  What a line does is described in [`converter`], how DLSw carries it in [`dlsw`], how a
//! concentrator does in [`snusnu`]; the configuration in [`config`].
//!
//! [`pair`]: solstice_host::net::pseudowire::pair

mod board;
pub mod config;
mod converter;
mod ctx;
mod dlsw;
mod multipoint;
mod sna;
mod snusnu;
mod wire;
mod xid;

pub use config::{Config, Machines};
pub use ctx::{Context, Log};
/// Whether this Meridian was built with TLS (the `tls` feature): it dials `wss://` itself.
pub use snusnu::TLS;

use config::Lan;
use solstice_host::net::pseudowire::Line;
use solstice_host::net::EthernetPort;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

/// The machine line spelled `spec` (a line's `machine`), opened: the program's
/// `udp ADDRESS:PORT [PEER:PORT]` or `udp fd:N [PEER:PORT]`.
pub fn udp_line(spec: &str) -> Result<Box<dyn Line>, String> {
    converter::machine_line(spec).map(|d| Box::new(d) as Box<dyn Line>)
}

/// What opens a machine line, from its `machine`.
pub type Open<'a> = dyn FnMut(&str) -> Result<Box<dyn Line>, String> + 'a;

/// A Meridian's threads as they are started: its lines', and its services' (the DLSw switch,
/// the summary's writer and server, the concentrator's connection).
#[derive(Default)]
struct Threads {
    lines: Vec<JoinHandle<()>>,
    services: Vec<JoinHandle<()>>,
}

impl Threads {
    /// Every thread waited for: the lines' first, then the services' (the concentrator's
    /// connection, its lines gone, says it is going away).
    fn join(self) {
        for t in self.lines.into_iter().chain(self.services) {
            let _ = t.join();
        }
    }
}

/// A Meridian running: its threads, and its stop.
pub struct Running {
    ctx: Context,
    threads: Threads,
}

impl Running {
    /// Tells every part of it to stop, and waits for all its threads to end: the summary's
    /// server and the DLSw switch let their addresses go, and the concentrator is told the
    /// connection is going away.
    pub fn stop(self) {
        self.ctx.stop.store(true, Ordering::Relaxed);
        self.threads.join();
    }

    /// Waits for its lines' threads to end (the program: for good).
    pub fn wait(self) {
        for t in self.threads.lines {
            let _ = t.join();
        }
    }
}

/// Starts the Meridian `cfg` describes: its switch, the summary, its LAN sides, a converter for
/// each line (the machine's line each opened by `open`, from the line's `machine`; once for the
/// stations of a multipoint line) and, last, its concentrator's connection.  Its threads say to
/// `ctx`'s log and end when it is stopped.  Every TAP is opened here: a failure is the error,
/// before any line starts, and whatever had started is stopped and waited for (no connection
/// goes on dialling with the token).
pub fn start(
    cfg: Config,
    open: &mut Open<'_>,
    ctx: Context,
) -> Result<Running, String> {
    let before = ctx::current();
    ctx::enter(ctx.clone());
    let mut threads = Threads::default();
    let started = begin(cfg, open, &mut threads);
    ctx::set(before);
    match started {
        Ok(()) => Ok(Running { ctx, threads }),
        Err(e) => {
            ctx.stop.store(true, Ordering::Relaxed);
            threads.join();
            Err(e)
        }
    }
}

fn begin(mut cfg: Config, open: &mut Open<'_>, threads: &mut Threads) -> Result<(), String> {
    if let Some(s) = cfg.snusnu.as_mut() {
        s.read_token()?;
    }
    let mut switch = cfg.dlsw.clone().map(dlsw::Builder::new);
    let mut concentrator = cfg.snusnu.clone().map(snusnu::Builder::new);
    let mut snusnu_ports: Vec<Option<snusnu::port::SnusnuPort>> = cfg
        .lines
        .iter()
        .map(|line| match (&line.lan, concentrator.as_mut()) {
            (Lan::Snusnu { target, cp, lu }, Some(c)) => Some(c.port(
                line.name.clone(),
                line.own,
                line.other,
                cp.clone(),
                lu.clone(),
                target.clone(),
            )),
            _ => None,
        })
        .collect();
    // each machine line opened once: a line alone has its wire, the stations of a multipoint
    // line (lines naming the same machine) a share of theirs each
    let mut wires: Vec<Option<Box<dyn Line>>> = cfg.lines.iter().map(|_| None).collect();
    for i in 0..cfg.lines.len() {
        if wires[i].is_some() {
            continue;
        }
        let spec = &cfg.lines[i].machine;
        let wire = open(spec).map_err(|e| format!("machine = {spec:?}: {e}"))?;
        let stations: Vec<usize> = (i..cfg.lines.len())
            .filter(|&j| cfg.lines[j].machine == *spec)
            .collect();
        if stations.len() == 1 {
            wires[i] = Some(wire);
        } else {
            for (j, share) in stations.iter().zip(multipoint::share(wire, stations.len())) {
                wires[*j] = Some(Box::new(share));
            }
        }
    }
    // a line's DLSw port is made here, before the switch starts
    let ports: Vec<Option<dlsw::port::DlswPort>> = cfg
        .lines
        .iter()
        .map(|line| match (&line.lan, switch.as_mut()) {
            (Lan::Dlsw, Some(s)) => Some(s.port(line.name.clone(), line.own, line.other)),
            _ => None,
        })
        .collect();
    let lan_sides: Vec<_> = cfg
        .lans
        .iter()
        .map(|l| {
            let s = switch.as_mut().expect("a [[lan]] has its [dlsw]");
            (l.clone(), s.lan_ports(&l.name, &l.stations, &l.remotes))
        })
        .collect();
    if let Some(s) = switch {
        let (_, thread) = s.started().map_err(|e| format!("dlsw: {e}"))?;
        threads.services.push(thread);
    }
    // the summary board: a place each line, when the summary goes anywhere
    let board = board::Board::new(cfg.lines.len());
    let summarised = cfg.summary != board::SummaryConfig::default();
    if summarised {
        board::start(&board, cfg.summary.clone(), &mut threads.services)?;
    }
    // a TAP's port is opened on its thread (it stays there); each thread says whether it has
    // its port, so a TAP that fails is this call's error
    let (ready, opened) = std::sync::mpsc::channel::<Result<(), String>>();
    let mut spawn = |name: String, f: Box<dyn FnOnce() + Send>| -> Result<(), String> {
        threads.lines.push(ctx::spawn(name, f).map_err(|e| e.to_string())?);
        Ok(())
    };
    for (l, ports) in lan_sides {
        let ready = ready.clone();
        spawn(
            l.name.clone(),
            Box::new(move || match wire::open(&l.tap) {
                Ok(tap) => {
                    let _ = ready.send(Ok(()));
                    dlsw::lan::run(l.name, tap, ports)
                }
                Err(e) => {
                    let _ = ready.send(Err(format!("[{}] tap {}: {e}", l.name, l.tap)));
                }
            }),
        )?;
    }
    let lines = cfg
        .lines
        .into_iter()
        .zip(ports)
        .zip(snusnu_ports.drain(..))
        .zip(wires)
        .enumerate();
    for (i, (((line, port), snusnu_port), wire)) in lines {
        let place = summarised.then(|| board.place(i));
        // a snusnu line's converter says which end of the machine's line it is
        let polls = snusnu_port.as_ref().map(|p| p.polls());
        let machine = wire.expect("a wire for each line");
        let name = line.name.clone().unwrap_or_else(|| "line".into());
        let ready = ready.clone();
        spawn(
            name,
            Box::new(move || {
                let port: Box<dyn EthernetPort> = match (port, snusnu_port, &line.lan) {
                    (Some(p), _, _) => Box::new(p),
                    (None, Some(p), _) => Box::new(p),
                    (None, None, Lan::Tap(tap)) => match wire::open(tap) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = ready.send(Err(format!("tap {tap}: {e}")));
                            return;
                        }
                    },
                    (None, None, _) => unreachable!("a DLSw or snusnu line has its port"),
                };
                let _ = ready.send(Ok(()));
                converter::run(line, port, machine, place, polls)
            }),
        )?;
    }
    drop(spawn);
    drop(ready);
    // every thread says once (a thread that ends without saying is a failure too)
    let failed: Vec<String> = (0..threads.lines.len())
        .filter_map(|_| match opened.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(r) => r.err(),
            Err(_) => Some("a line's thread did not start".to_string()),
        })
        .collect();
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    // the concentrator last: nothing after it can fail and leave it dialling
    if let Some(c) = concentrator {
        threads.services.push(c.start());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_host::net::pseudowire::{pair, PairEnd};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn cfg(text: &str) -> Config {
        let doc = solstice_formats::toml::parse(text).unwrap();
        config::from_table(&doc, &Machines::Named(vec!["mfiop".into()])).unwrap()
    }

    /// A context whose log is kept.
    fn kept() -> (Context, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let l = lines.clone();
        let mut ctx = Context::stdout();
        ctx.log = Arc::new(move |s: &str| l.lock().unwrap().push(s.to_string()));
        (ctx, lines)
    }

    const DLSW_LINE: &str = "[dlsw]\nlisten = \"127.0.0.1:0\"\n\n[[line]]\nmachine = \"mfiop\"\nstation = \"01\"\ndlsw = true\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\n";

    #[test]
    fn a_line_in_this_process_is_its_machines_and_the_meridian_stops_when_told() {
        let mut machine: Option<PairEnd> = None;
        let (ctx, log) = kept();
        let running = start(
            cfg(DLSW_LINE),
            &mut |spec| {
                assert_eq!(spec, "mfiop");
                let (a, b) = pair();
                machine = Some(b);
                Ok(Box::new(a))
            },
            ctx,
        )
        .unwrap();
        // the converter takes its end of the machine's line: its leads come to the machine
        let mut machine = machine.expect("the line opened");
        let mut got = Vec::new();
        let until = Instant::now() + Duration::from_secs(5);
        while got.is_empty() && Instant::now() < until {
            machine.read(&mut got);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!got.is_empty(), "the converter's leads reach the machine");
        let at = Instant::now();
        running.stop();
        assert!(at.elapsed() < Duration::from_secs(2), "stopped in {:?}", at.elapsed());
        // the line's log is the context's, named after its machine
        assert!(log.lock().unwrap().iter().any(|l| l.contains("[mfiop]")), "{:?}", log.lock().unwrap());
    }

    #[test]
    fn a_meridian_stopped_lets_its_summary_and_switch_addresses_go() {
        // two free addresses, the summary's page and the switch's listener
        let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (page, switch) = (free(), free());
        let text = DLSW_LINE.replace("127.0.0.1:0", &switch.to_string())
            + &format!("\n[summary]\nhttp = \"{page}\"\n");
        // a machine's next IML starts Meridian again on the same addresses
        for _ in 0..2 {
            let (ctx, _) = kept();
            let running = start(cfg(&text), &mut |_| Ok(Box::new(pair().0)), ctx)
                .unwrap_or_else(|e| panic!("started again: {e}"));
            let at = Instant::now();
            running.stop();
            assert!(at.elapsed() < Duration::from_secs(2), "stopped in {:?}", at.elapsed());
        }
    }

    #[test]
    fn a_start_that_fails_leaves_no_concentrator_dialling() {
        let concentrator = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let text = format!(
            "[snusnu]\nurl = \"ws://{}\"\ntoken = \"secret\"\n\n[dlsw]\nlisten = \"{}\"\n\n[[line]]\nmachine = \"mfiop\"\nstation = \"01\"\ndlsw = true\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\n",
            concentrator.local_addr().unwrap(),
            taken.local_addr().unwrap()
        );
        let (ctx, _) = kept();
        let e = start(cfg(&text), &mut |_| Ok(Box::new(pair().0)), ctx).err().expect("refused");
        assert!(e.starts_with("dlsw:"), "{e}");
        // nothing dials the concentrator
        concentrator.set_nonblocking(true).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(concentrator.accept().is_err(), "a connection came after the start failed");
    }

    #[test]
    fn a_tap_that_does_not_open_is_the_error_and_no_line_starts() {
        let text = "[[line]]\nmachine = \"mfiop\"\nstation = \"01\"\ntap = \"no-such-tap-of-meridians\"\nown = \"02:00:00:00:0b:10\"\nother = \"02:00:00:00:0b:20\"\n";
        let (ctx, _) = kept();
        let e = start(cfg(text), &mut |_| Ok(Box::new(pair().0)), ctx).err().expect("refused");
        assert!(e.contains("tap no-such-tap-of-meridians"), "{e}");
    }

    #[test]
    fn a_machine_line_that_does_not_open_is_the_error() {
        let (ctx, _) = kept();
        let e = start(cfg(DLSW_LINE), &mut |_| Err("not declared".into()), ctx).err().expect("refused");
        assert!(e.contains("machine = \"mfiop\": not declared"), "{e}");
    }

    #[test]
    fn a_line_names_one_of_the_machines_lines_and_is_named_after_it() {
        let doc = solstice_formats::toml::parse(DLSW_LINE).unwrap();
        let e = config::from_table(&doc, &Machines::Named(vec!["22".into()])).unwrap_err();
        assert!(e.contains("not one of this machine's lines set to \"meridian\" (22)"), "{e}");
        assert_eq!(cfg(DLSW_LINE).lines[0].name.as_deref(), Some("mfiop"));
        let udp = config::from_table(&doc, &Machines::Udp).unwrap_err();
        assert!(udp.contains("serial pseudowire over UDP"), "{udp}");
    }
}
