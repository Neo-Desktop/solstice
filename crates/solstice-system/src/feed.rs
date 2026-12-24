//! The front panel of a running machine: its wire, served from the start of the run to the end
//! of the process.
//!
//! [`PanelPort`] is the control port ([`crate::control`]): it fans the wire out to every client
//! that connects, whenever it connects, and takes their requests.  The port is `[listen]
//! control_port` on each `[listen]` address (the loopback address unless the declaration says
//! otherwise; port 0, one the host chooses when the run starts); the session names it in
//! `control.port` (a line per address, `ADDRESS:PORT`), and a client finds it there through
//! `DIR/sessions/current` ([`connect`]).  A viewer that joins a running machine gets a
//! SNAPSHOT before any live line: the meters' declarations (the full scales the bars are drawn
//! against), the chassis's facts (one line per fact, in the wire's own order) and the display
//! currently on the panel.  The samples need no replay: the next one is along within a tenth
//! of a second and they are cumulative.  A viewer never stalls the machine: every viewer's
//! connection is non-blocking, a write that would block is a DROPPED line (counted), and a
//! viewer whose connection errors is dropped.  The accept loop is a thread of its own; the run
//! neither waits for a viewer nor notices one leaving.
//!
//! [`Meters`] is the activity meters' source: a sampler thread that reads the counters the
//! machine's thread republishes, `hz` times a second, and feeds one cumulative `ACT| S` line
//! after the declarations.  The peak rates are kept for the report.
//!
//! [`Panel`] is the run's wrapper: the facts at the start, the port, the meters, and the
//! window when a display is reachable; at the end the stopped state, the report and the DASD
//! facts once the images are released, and the window closed.
//!
//! A viewer is `solstice panel` (`ansi`: the panel drawn in a terminal from this wire),
//! `solstice panel --window` (`window`: drawn in a window; the one the run opens is this
//! command), or `solstice panel --raw`, which prints the wire.

use solstice_host::fs::Duplicate;
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use solstice_machine_ppcas::machine::Shared;

use crate::config::Listen;
use crate::control::{self, Answer, Ask, Inbound};
use solstice_formats::json;
use crate::snapshot;
use crate::metrics::{self, Counters, Registry, Units};
use crate::panel_feed::{self, PanelFeed};
use crate::run::Step;

/// The file in the session directory that names a running machine's control port: one line per
/// listen address, `ADDRESS:PORT`.  It goes when the run ends.
pub const PORT_FILE: &str = "control.port";
/// How a viewer attaches to a running machine.
pub const ATTACH_COMMAND: &str = "solstice panel";
/// What the window a run opens says (GTK's warnings among it), in the session directory.
pub const WINDOW_LOG: &str = "window.log";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A client of the control port: its connection and what it is owed that the connection has
/// not yet taken.
struct Conn {
    id: u64,
    stream: TcpStream,
    owed: Vec<u8>,
}

/// What a slow client may be owed before the wire's lines to it are dropped (an answer never is).
const OWED_MAX: usize = 1 << 20;
/// What a client may be owed and still be answered: one that asks on without reading its answers
/// is let go.
const ANSWERS_MAX: usize = 8 << 20;
/// The longest request line taken.
pub const LINE_MAX: usize = 64 << 10;
/// The connections served at once.
pub const CONNECTIONS_MAX: usize = 64;

impl Conn {
    /// `line` owed to the client, then as much of what it is owed as the connection takes now.
    /// A wire line (`droppable`) is dropped, whole, while the client is owed more than
    /// [`OWED_MAX`].  Returns whether the line was dropped, or `Err` when the connection is gone,
    /// or is to be let go: owed more than [`ANSWERS_MAX`] already.
    fn send(&mut self, line: &str, droppable: bool) -> Result<bool, ()> {
        if !droppable && self.owed.len() > ANSWERS_MAX {
            return Err(());
        }
        let dropped = droppable && self.owed.len() > OWED_MAX;
        if !dropped {
            self.owed.extend_from_slice(line.as_bytes());
            self.owed.push(b'\n');
        }
        self.flush().map(|()| dropped)
    }

    /// As much of what the client is owed as the connection takes now; `Err` when it is gone.
    fn flush(&mut self) -> Result<(), ()> {
        while !self.owed.is_empty() {
            match self.stream.write(&self.owed) {
                Ok(0) => return Err(()),
                Ok(n) => {
                    self.owed.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(()),
            }
        }
        Ok(())
    }
}

struct FeedState {
    clients: Vec<Conn>,
    /// The connections whose threads run: the clients, and one let go whose load is still being
    /// fetched.
    serving: usize,
    next_conn: u64,
    /// The declarations: replayed to every new viewer.
    snapshot: Vec<String>,
    /// MACHINE| fact (`panel_feed::slot_of`) -> its latest line.
    machine: BTreeMap<String, String>,
    /// The display currently on the panel.
    last_panel: Option<String>,
    /// The highest each bar has read on the run (`ACT| H`), the latest line.
    highs: Option<String>,
    /// Viewers that have ever connected.
    attached: u64,
    dropped: u64,
    closed: bool,
}

struct FeedInner {
    path: Option<PathBuf>,
    /// The machine's directory: where a load's media are resolved.
    machine: PathBuf,
    /// What each connection is told first.
    hello: String,
    state: Mutex<FeedState>,
    /// The commands the clients sent, for the machine to take.
    commands: Mutex<(mpsc::Sender<Inbound>, mpsc::Receiver<Inbound>)>,
    /// One accept loop per listen address.
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// The run's debugger, when one is enabled: `status` says whether it holds the machine.
    debug: Mutex<Option<crate::debug::DebugHandle>>,
    listening: AtomicBool,
}

/// A connection being served: its thread ends, or unwinds, or could not be made, and the client
/// is off the port and its place free.
struct Served {
    port: PanelPort,
    conn: u64,
}

impl Drop for Served {
    fn drop(&mut self) {
        let mut st = lock(&self.port.0.state);
        st.serving -= 1;
        if let Some(i) = st.clients.iter().position(|c| c.id == self.conn) {
            let c = st.clients.remove(i);
            solstice_host::net::end_connection(&c.stream);
        }
    }
}

/// The control port: the panel's wire fanned out to every client, and the clients' requests
/// ([`crate::control`]).
#[derive(Clone)]
pub struct PanelPort(Arc<FeedInner>);

impl PanelPort {
    /// Serve the wire on the `[listen]` control port (0: one the host chooses) at each listen
    /// address, named in the file `port_file` (`None`: no port, a feed that keeps its snapshot
    /// only), for the machine in `machine`.  `say` takes the line about the port.
    pub fn open(at: Option<(&Listen, &Path)>, machine: &Path, say: &mut dyn FnMut(&str)) -> PanelPort {
        let session = at.and_then(|(_, file)| file.parent()).unwrap_or(machine);
        let feed = PanelPort(Arc::new(FeedInner {
            path: at.map(|(_, file)| file.to_path_buf()),
            machine: machine.to_path_buf(),
            hello: control::hello(machine, session),
            commands: Mutex::new(mpsc::channel()),
            state: Mutex::new(FeedState {
                clients: Vec::new(),
                serving: 0,
                next_conn: 1,
                snapshot: Vec::new(),
                machine: BTreeMap::new(),
                last_panel: None,
                highs: None,
                attached: 0,
                dropped: 0,
                closed: false,
            }),
            threads: Mutex::new(Vec::new()),
            listening: AtomicBool::new(false),
            debug: Mutex::new(None),
        }));
        if let Some((listen, file)) = at {
            feed.listen(listen, file, machine, say);
        }
        feed
    }

    /// The run's debugger, for `status` to report.
    pub fn set_debug(&self, handle: crate::debug::DebugHandle) {
        *lock(&self.0.debug) = Some(handle);
    }

    fn listen(&self, listen: &Listen, file: &Path, machine: &Path, say: &mut dyn FnMut(&str)) {
        let mut port = listen.control_port;
        let mut bound: Vec<(TcpListener, SocketAddr)> = Vec::new();
        for &address in &listen.addresses {
            let one = TcpListener::bind(SocketAddr::new(address, port))
                .and_then(|l| l.set_nonblocking(true).map(|_| l))
                .and_then(|l| l.local_addr().map(|a| (l, a)));
            match one {
                Ok((l, a)) => {
                    port = a.port(); // port 0: the first bind's, on every address
                    bound.push((l, a));
                }
                Err(e) => {
                    say(&format!(
                        "PANEL| no control port on {} ({}{}): no panel or client can attach to this run",
                        SocketAddr::new(address, port),
                        crate::link::strerror(&e),
                        crate::link::bind_refusal(&e)
                    ));
                    return;
                }
            }
        }
        let named: Vec<SocketAddr> = bound.iter().map(|(_, a)| *a).collect();
        if let Err(e) = write_port_file(file, &named) {
            say(&format!("PANEL| no control port: {} ({}): no panel or client can attach to this run", file.display(), crate::link::strerror(&e)));
            return;
        }
        self.0.listening.store(true, Ordering::Relaxed);
        for (listener, _) in bound {
            let me = self.clone();
            lock(&self.0.threads).push(std::thread::spawn(move || me.accept_loop(listener)));
        }
        let shown: Vec<String> = named.iter().map(SocketAddr::to_string).collect();
        say(&format!(
            "PANEL| control port open on {} -- a front panel can join this run at any time:\n         {ATTACH_COMMAND} {}",
            shown.join(", "),
            machine.display()
        ));
        if let Some(beyond) = named.iter().find(|a| !a.ip().is_loopback()) {
            say(&format!(
                "PANEL| WARNING: the control port on {beyond} is reachable beyond this host and asks for no authentication: \
                 whoever reaches it can operate the machine ([listen] addresses)"
            ));
        }
    }

    fn accept_loop(&self, listener: TcpListener) {
        loop {
            if lock(&self.0.state).closed {
                return;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_nodelay(true); // a line goes when it is written
                    let Ok(reader) = stream.duplicate() else { continue };
                    let mut st = lock(&self.0.state);
                    if st.serving >= CONNECTIONS_MAX {
                        drop(st);
                        let why = format!("too many connections ({CONNECTIONS_MAX} are served at once)");
                        let _ = (&stream).write_all(format!("{}\n", control::refusal(&json::Value::Null, &why)).as_bytes());
                        solstice_host::net::end_connection(&stream);
                        continue;
                    }
                    st.attached += 1;
                    let id = st.next_conn;
                    st.next_conn += 1;
                    let mut conn = Conn { id, stream, owed: Vec::new() };
                    // the hello, then the panel as it stands: the declarations, the highs, the
                    // facts, the display
                    let facts = panel_feed::ordered(&st.machine);
                    let mut lines = st.snapshot.clone();
                    lines.extend(st.highs.clone());
                    lines.extend(facts);
                    lines.extend(st.last_panel.clone());
                    let mut ok = conn.send(&self.0.hello, false).is_ok();
                    for line in lines {
                        ok = ok && conn.send(&control::event(&line), false).is_ok();
                    }
                    if ok {
                        st.clients.push(conn);
                        st.serving += 1;
                        drop(st);
                        let served = Served { port: self.clone(), conn: id };
                        // no thread to be had: `served` goes with the closure, and the client with it
                        let _ = std::thread::Builder::new().name("control-conn".into()).spawn(move || served.port.serve(id, reader));
                    }
                }
                // nobody waiting, or a connection that could not be taken (its peer gone already,
                // no file descriptor free): the port stays open for the next
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// A client's requests, a line each, until it goes or the port closes.
    fn serve(&self, conn: u64, mut stream: TcpStream) {
        use std::io::Read;
        let mut pending: Vec<u8> = Vec::new();
        // how much of `pending` is known to hold no end of line
        let mut looked = 0;
        let mut buf = [0u8; 4096];
        loop {
            if lock(&self.0.state).closed {
                return;
            }
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(end) = pending[looked..].iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=looked + end).collect();
                        looked = 0;
                        let line = String::from_utf8_lossy(&line);
                        let line = line.trim();
                        if !line.is_empty() {
                            self.request(conn, line);
                        }
                    }
                    looked = pending.len();
                    if looked > LINE_MAX {
                        // where the next request begins cannot be told: the end of this client
                        self.answer(conn, &control::refusal(&json::Value::Null, &format!("the line is longer than {LINE_MAX} bytes")));
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }

    /// One request line of a client's: answered here (`status`, or one that does not read),
    /// or a command queued for the machine, which answers it when it has performed it.  A
    /// load's media are resolved here -- fetched, decompressed -- before the machine is asked.
    fn request(&self, conn: u64, line: &str) {
        let v = match json::parse(line) {
            Ok(v) => v,
            Err(e) => return Answer::new(self.clone(), conn, json::Value::Null).refused(&format!("not JSON: {e}")),
        };
        let answer = Answer::new(self.clone(), conn, v.get("id").cloned().unwrap_or(json::Value::Null));
        let ask = match Ask::from_json(&v) {
            Ok(ask) => ask,
            Err(why) => return answer.refused(&why),
        };
        let command = match ask {
            Ask::Status => {
                let (facts, panel) = {
                    let st = lock(&self.0.state);
                    (panel_feed::ordered(&st.machine), st.last_panel.clone())
                };
                let mut status = control::status(&facts, panel.as_deref());
                if let Some(h) = lock(&self.0.debug).as_ref() {
                    control::debugger(&mut status, h);
                }
                return answer.done(&[], json::Object::new().with("status", status));
            }
            Ask::Panel(req) => control::Command::Panel(req),
            Ask::Load { unit, media } => {
                // taken here: what is named may take a while to fetch or decompress
                answer.taken();
                match crate::media::load(&self.0.machine, unit, &media) {
                    Ok(req) => control::Command::Media(req),
                    Err(why) => return answer.refused(&why),
                }
            }
            Ask::Eject(unit) => control::Command::Media(crate::media::MediaRequest::Eject(unit)),
            Ask::Diskette { location, media: None } => control::Command::Media(crate::media::MediaRequest::Diskettes { location, files: Vec::new() }),
            Ask::Diskette { location, media: Some(media) } => match crate::media::diskette_load(location, &media) {
                Ok(req) => control::Command::Media(req),
                Err(why) => return answer.refused(&why),
            },
            Ask::Snapshot { reason, stop } => control::Command::Save(snapshot::Request { kind: snapshot::Kind::Snapshot, reason, stop, answer: None }),
            Ask::Panic { reason } => control::Command::Save(snapshot::Request { kind: snapshot::Kind::Panic, reason, stop: true, answer: None }),
            Ask::Stop => control::Command::Stop,
            Ask::Report { what } => control::Command::Report(what),
            Ask::Link { down } => control::Command::Link { down },
        };
        let _ = lock(&self.0.commands).0.send(Inbound { command, answer });
    }

    /// The commands the clients sent since the last take, in the order sent.
    pub fn take(&self) -> Vec<Inbound> {
        let queue = lock(&self.0.commands);
        std::iter::from_fn(|| queue.1.try_recv().ok()).collect()
    }

    /// An answer, `line`, to the client on connection `conn` (gone: dropped).
    pub(crate) fn answer(&self, conn: u64, line: &str) {
        let mut st = lock(&self.0.state);
        if let Some(i) = st.clients.iter().position(|c| c.id == conn) {
            if st.clients[i].send(line, false).is_err() {
                let c = st.clients.remove(i);
                solstice_host::net::end_connection(&c.stream);
            }
        }
    }

    /// The processor's power is gone and its display with it: a viewer that joins from here
    /// is shown none.
    pub fn dark(&self) {
        lock(&self.0.state).last_panel = None;
    }

    /// One line of the wire to every viewer.
    pub fn feed(&self, line: &str) {
        let mut st = lock(&self.0.state);
        if line.starts_with("ACT| fs ") || line.starts_with("ACT| M ") {
            // a declaration, not a sample: it is the panel's state for a late viewer
            if !st.snapshot.iter().any(|l| l == line) {
                st.snapshot.push(line.to_string());
            }
        } else if line.starts_with(crate::viewer::HIGHS) {
            st.highs = Some(line.to_string());
        } else if line.starts_with("PANEL|") {
            st.last_panel = Some(line.to_string());
        } else if line.starts_with(panel_feed::PREFIX) {
            // a chassis fact: the LATEST of each is the snapshot
            if let Some(slot) = panel_feed::slot_of(line) {
                st.machine.insert(slot, line.to_string());
            }
        }
        if st.clients.is_empty() {
            return;
        }
        let data = control::event(line);
        let mut gone: Vec<usize> = Vec::new();
        let mut dropped = 0;
        for (i, conn) in st.clients.iter_mut().enumerate() {
            match conn.send(&data, true) {
                Ok(false) => {}
                Ok(true) => dropped += 1, // this client is behind; the next sample is cumulative
                Err(()) => gone.push(i),
            }
        }
        st.dropped += dropped;
        for i in gone.into_iter().rev() {
            let c = st.clients.remove(i);
            solstice_host::net::end_connection(&c.stream);
        }
    }

    /// The sampler stops when nothing is listening.
    pub fn alive(&self) -> bool {
        self.0.listening.load(Ordering::Relaxed)
    }

    pub fn attached(&self) -> u64 {
        lock(&self.0.state).attached
    }

    pub fn dropped(&self) -> u64 {
        lock(&self.0.state).dropped
    }

    /// The port closes and its file goes.
    pub fn close(&self) {
        {
            let mut st = lock(&self.0.state);
            st.closed = true;
            for mut c in st.clients.drain(..) {
                let _ = c.stream.set_nonblocking(false);
                let _ = c.stream.set_write_timeout(Some(Duration::from_secs(1)));
                let _ = c.flush(); // what it is owed, before it goes
                solstice_host::net::end_connection(&c.stream);
            }
        }
        self.0.listening.store(false, Ordering::Relaxed);
        for t in std::mem::take(&mut *lock(&self.0.threads)) {
            let _ = t.join();
        }
        if let Some(path) = &self.0.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn kb(n: f64) -> String {
    if n >= 1048576.0 { format!("{:.1} MB", n / 1048576.0) } else { format!("{:.0} KB", n / 1024.0) }
}

#[derive(Clone, Debug, Default)]
struct MeterState {
    samples: u64,
    /// cpu, opt, dasd, tape
    peak: [f64; 4],
    /// opt, dasd, tape
    bytes: [u64; 3],
    ops: [u64; 3],
}

/// The activity meters' source.
pub struct Meters {
    pub on: bool,
    pub hz: f64,
    registry: Registry,
    state: Arc<Mutex<MeterState>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    t0: Option<f64>,
}

impl Meters {
    pub const TITLE: &'static str = "-- PANEL ACTIVITY";

    pub fn new(hz: f64, on: bool) -> Meters {
        Meters {
            on,
            hz: hz.clamp(1.0, 50.0),
            registry: Registry::default(),
            state: Arc::new(Mutex::new(MeterState::default())),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            t0: None,
        }
    }

    /// The declarations the viewers are fed before any sample.
    pub fn header(&self) -> Vec<String> {
        let mut out = vec![format!(
            "ACT| fs cpu {} opt {} dasd {} tape {} hz {}",
            (1000.0 * metrics::FULL_SCALE_CPU_K) as u64,
            metrics::FULL_SCALE_OPT as u64,
            metrics::FULL_SCALE_DASD as u64,
            metrics::FULL_SCALE_TAPE as u64,
            metrics::py_g(self.hz)
        )];
        out.extend(self.registry.header_lines());
        out
    }

    /// Declare the meters into `feed` and start sampling `counters` (which the machine's
    /// thread republishes; the retired instructions and idle ticks come from `shared`).
    pub fn start(&mut self, feed: &PanelPort, wire: &PanelFeed, counters: Arc<Mutex<Counters>>, shared: Shared, units: Units) {
        if !self.on {
            return;
        }
        self.t0 = Some(crate::sys::now());
        self.registry.register_run(units);
        for line in self.header() {
            feed.feed(&line);
        }
        let (registry, state, stop, feed, wire, t0, period) =
            (self.registry.clone(), self.state.clone(), self.stop.clone(), feed.clone(), wire.clone(), self.t0.unwrap_or(0.0), 1.0 / self.hz);
        self.thread = Some(std::thread::spawn(move || {
            // the bars as a viewer reads them, for the highest each has read on the run: every
            // viewer's lamp 10, whenever it joined
            let mut bars = crate::viewer::Meters::default();
            for m in registry.header_lines().iter().filter_map(|l| crate::viewer::parse_declaration(l)) {
                bars.declare(m);
            }
            let mut highs = String::new();
            let mut last: Option<(f64, u64, u64, u64, u64)> = None;
            let mut state_at = 0.0;
            let mut idle_skip = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs_f64(period));
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let now = crate::sys::now();
                let mut c = lock(&counters).clone();
                c.steps = Step(shared.instructions_retired());
                // a machine that does not publish its wait state: the time base moved for an
                // idle request since the last sample
                let skip = shared.tb_skip();
                if c.waiting.is_none() {
                    c.waiting = Some(skip != idle_skip);
                }
                idle_skip = skip;
                let (ob, db, tb) = (c.bus.optical_bytes, c.bus.dasd_bytes, c.bus.tape_bytes);
                {
                    let mut st = lock(&state);
                    st.bytes = [ob, db, tb];
                    st.ops = [c.bus.optical_ops, c.bus.dasd_ops, c.bus.tape_ops];
                }
                // the chassis's STATE line: `running` once the processor retires instructions,
                // and a refresh (step, wall) at most once a second
                if c.steps != Step(0) && now - state_at >= 1.0 {
                    state_at = now;
                    wire.state("running", c.steps.0, None);
                }
                // the processor's peak counts what its meter counts: the instructions executed
                // where the machine counts them apart from its steps
                let inst = c.executed.unwrap_or(c.steps.0);
                if let Some((t, s, o, d, tp)) = last {
                    let dt = (now - t).max(1e-3);
                    let mut st = lock(&state);
                    for (k, v) in [
                        (0, inst.saturating_sub(s) as f64 / dt),
                        (1, (ob.saturating_sub(o)) as f64 / dt),
                        (2, (db.saturating_sub(d)) as f64 / dt),
                        (3, (tb.saturating_sub(tp)) as f64 / dt),
                    ] {
                        if v > st.peak[k] {
                            st.peak[k] = v;
                        }
                    }
                }
                last = Some((now, inst, ob, db, tb));
                let values = registry.snapshot(&c);
                let line = metrics::sample_line(now - t0, &values);
                feed.feed(&line);
                let values: Vec<(String, f64)> = values.iter().map(|(k, v)| (k.to_string(), *v)).collect();
                bars.sample(now - t0, &values, now);
                let line = bars.highs_line();
                if line != highs {
                    feed.feed(&line);
                    highs = line;
                }
                lock(&state).samples += 1;
                if !feed.alive() {
                    return;
                }
            }
        }));
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn report_lines(&self) -> Vec<String> {
        if !self.on {
            return Vec::new();
        }
        let st = lock(&self.state).clone();
        let secs = self.t0.map_or(0.0, |t0| crate::sys::now() - t0);
        vec![
            format!("{}: {} sample(s) at {} Hz over {secs:.0} s", Self::TITLE, st.samples, metrics::py_g(self.hz)),
            format!(
                "   peak: processor {:.0} k inst/s (full scale {:.0} k), optical {}/s (fs {}), DASD {}/s (fs {})",
                st.peak[0] / 1000.0,
                metrics::FULL_SCALE_CPU_K,
                kb(st.peak[1]),
                kb(metrics::FULL_SCALE_OPT),
                kb(st.peak[2]),
                kb(metrics::FULL_SCALE_DASD)
            ),
            format!(
                "   served: optical {} in {} read(s); DASD {} in {} read/write(s){}",
                kb(st.bytes[0] as f64),
                st.ops[0],
                kb(st.bytes[1] as f64),
                st.ops[1],
                if st.ops[2] != 0 || st.bytes[2] != 0 { format!("; tape {} in {} operation(s)", kb(st.bytes[2] as f64), st.ops[2]) } else { String::new() }
            ),
        ]
    }
}

/// What the panel is told at the start of a run.
pub struct PanelFacts {
    /// The machine's directory.
    pub machine: PathBuf,
    /// The session's directory: the panel's port file and the window's log are there.
    pub session: PathBuf,
    pub t0: f64,
    /// Where the panel's port is: the `[listen]` addresses and control port.
    pub listen: Listen,
    /// Each disk unit, the load source first.
    pub disks: Vec<DiskFact>,
    /// The machine has an optical drive, and the disc in it.
    pub optical_drive: bool,
    pub optical: Option<DiscFact>,
    pub tape: TapeFact,
    pub lan: bool,
    /// Each twinax printer.
    pub printers: Vec<PrinterFact>,
}

/// A disk unit, as the panel shows it: its image and its model.
pub struct DiskFact {
    pub image: String,
    pub model: String,
}

/// The disc in the optical drive, as the panel shows it: its path and its volume id.
pub struct DiscFact {
    pub path: String,
    pub volume: String,
}

/// The tape drive, as the panel shows it: none declared, empty, or holding a cartridge.
pub enum TapeFact {
    NoDrive,
    Empty,
    Loaded(CartridgeFact),
}

/// The cartridge in the tape drive, as the panel shows it: its path and its volume id, when
/// it has one.
pub struct CartridgeFact {
    pub path: String,
    pub volume: Option<String>,
}

/// A twinax printer, as the panel shows it: its address, its device, and the folder its jobs
/// go into.
pub struct PrinterFact {
    pub address: String,
    pub device: String,
    pub output: PathBuf,
}

/// Whether a run opens the front panel window: `Off` never, `On` always, `Auto` when a
/// display is reachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Off,
    On,
    Auto,
}

impl WindowMode {
    /// The mode a word names, case and surrounding space aside: "0", "", "no", "false" or
    /// "off" is `Off`; "1", "yes", "true" or "on" is `On`; any other word is `Auto`.
    pub fn named(word: &str) -> WindowMode {
        match word.trim().to_lowercase().as_str() {
            "0" | "" | "no" | "false" | "off" => WindowMode::Off,
            "1" | "yes" | "true" | "on" => WindowMode::On,
            _ => WindowMode::Auto,
        }
    }
}

/// Whether the run opens the window, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowVerdict {
    /// Not opened: the window is off.
    Off,
    /// Opened: the window was asked for.
    AskedFor,
    /// Not opened: no display is reachable, and why, as the host tells it.
    NoDisplay(String),
    /// Opened: a display is reachable.
    DisplayReachable,
}

impl WindowVerdict {
    /// The window opens.
    pub fn opens(&self) -> bool {
        matches!(self, WindowVerdict::AskedFor | WindowVerdict::DisplayReachable)
    }
}

impl std::fmt::Display for WindowVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            WindowVerdict::Off => "the panel window is off",
            WindowVerdict::AskedFor => "the panel window was asked for",
            WindowVerdict::NoDisplay(why) => why,
            WindowVerdict::DisplayReachable => "a display is reachable",
        })
    }
}

/// The front panel of a running machine: its wire, served from the start of the run to the
/// end of the process.
pub struct Panel {
    /// The machine's facts, published.
    pub feed: PanelFeed,
    /// The port the viewers attach to, once the run serves it.
    pub port: Option<PanelPort>,
    pub meters: Meters,
    /// The window the run opened: `solstice panel DIR --window`, a process of its own.
    window: Option<Child>,
}

/// Open the window on the run of the machine in `dir`: this program's `panel DIR --window`, in
/// a process group of its own (the run's Ctrl-C is the run's), its output into
/// [`WINDOW_LOG`] in the `session`.
fn open_window(dir: &Path, session: &Path, why: &str, say: &mut dyn FnMut(&str)) -> Option<Child> {
    let log = session.join(WINDOW_LOG);
    let opened = solstice_host::process::this_program().and_then(|mut window| {
        let out = std::fs::File::create(&log)?;
        window.arg("panel").arg(dir).arg("--window").stdin(Stdio::null()).stdout(out.duplicate()?).stderr(out);
        solstice_host::process::own_group(&mut window).spawn()
    });
    match opened {
        Ok(child) => {
            say(&format!(
                "PANEL| window opened ({why}), pid {}: `{ATTACH_COMMAND} {} --window`, closed when the run ends; what it says is in {}",
                child.id(),
                dir.display(),
                log.display()
            ));
            Some(child)
        }
        Err(e) => {
            say(&format!("PANEL| window FAILED to open ({why}): {}", crate::link::strerror(&e)));
            None
        }
    }
}

impl Panel {
    pub fn new(wire: PanelFeed, hz: f64) -> Panel {
        Panel { feed: wire, port: None, meters: Meters::new(hz, true), window: None }
    }

    /// Whether the run opens the window for `mode`: `Off` never, `On` always, `Auto` when a
    /// display is reachable; and why.
    pub fn window_wanted(mode: WindowMode) -> WindowVerdict {
        Self::window_wanted_from(mode, &|k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()))
    }

    /// [`Panel::window_wanted`], with the host asked of a display by the environment `get` reads.
    pub fn window_wanted_from(mode: WindowMode, get: &dyn Fn(&str) -> Option<String>) -> WindowVerdict {
        // A host that uses no toolkit opens none, asked for or not: its panel is the terminal's.
        if mode != WindowMode::Off {
            if let Err(why) = solstice_host::display::windowed() {
                return WindowVerdict::NoDisplay(why);
            }
        }
        match mode {
            WindowMode::Off => WindowVerdict::Off,
            WindowMode::On => WindowVerdict::AskedFor,
            WindowMode::Auto => match solstice_host::display::reachable_from(get) {
                Ok(()) => WindowVerdict::DisplayReachable,
                Err(why) => WindowVerdict::NoDisplay(why),
            },
        }
    }

    /// The facts, the window's verdict (`window_mode`), the port, the meters, and the window
    /// when the verdict is to open it.
    pub fn start(&mut self, facts: &PanelFacts, window_mode: WindowMode, counters: Arc<Mutex<Counters>>, shared: Shared, say: &mut dyn FnMut(&str)) {
        self.feed.echo(true); // fact changes go into the trace as well
        let dir = facts.machine.display().to_string();
        let name = facts.machine.file_name().map_or_else(|| dir.clone(), |n| n.to_string_lossy().to_string());
        self.feed.machine(&name, &dir);
        self.feed.set_t0(facts.t0);
        self.feed.state("booting", 0, None);
        for (n, disk) in facts.disks.iter().enumerate() {
            self.feed.dasd(Some(&disk.image), None, Some(&disk.model), n);
        }
        if let Some(disc) = &facts.optical {
            self.feed.optical(Some(&disc.path), Some(&disc.volume));
        }
        match &facts.tape {
            TapeFact::NoDrive => {}
            TapeFact::Empty => {
                self.feed.tape(None, None);
            }
            TapeFact::Loaded(cartridge) => {
                self.feed.tape(Some(&cartridge.path), cartridge.volume.as_deref());
            }
        }
        for printer in &facts.printers {
            self.feed.printer(&printer.address, &printer.device, false, 0, 0, &printer.output.display().to_string());
        }
        let verdict = Self::window_wanted(window_mode);
        if !verdict.opens() {
            say(&format!("PANEL| window not opened: {verdict}"));
        }
        let feed = PanelPort::open(Some((&facts.listen, &facts.session.join(PORT_FILE))), &facts.machine, say);
        let sink = feed.clone();
        self.feed.set_sink(Some(Arc::new(move |line: &str| sink.feed(line))));
        let tape = !matches!(facts.tape, TapeFact::NoDrive);
        let units = Units { disks: facts.disks.len(), optical: facts.optical_drive, tape, lan: facts.lan, printer: !facts.printers.is_empty() };
        self.meters.start(&feed, &self.feed, counters, shared, units);
        self.port = Some(feed);
        if verdict.opens() {
            self.window = open_window(&facts.machine, &facts.session, &verdict.to_string(), say);
        }
    }

    /// The run ended: the meters stop, the state says stopped, the report.
    pub fn run_ended(&mut self, steps: Step, say: &mut dyn FnMut(&str)) {
        self.meters.stop();
        self.feed.state("stopped", steps.0, None);
        let mut lines = self.meters.report_lines();
        if let Some(feed) = &self.port {
            lines.push(format!(
                "   control port: {} client(s) joined during the run{}",
                feed.attached(),
                if feed.dropped() != 0 { format!(", {} line(s) dropped to a slow viewer", feed.dropped()) } else { String::new() }
            ));
        }
        for line in lines {
            say(&line);
        }
    }

    /// The processor's power is gone: the display it drove is dark for a viewer that joins.
    pub fn display_off(&self) {
        if let Some(feed) = &self.port {
            feed.dark();
        }
    }

    /// After the bus lets the DASD images go: the DASD facts say so.
    pub fn released(&self, disks: &[DiskFact]) {
        for (n, disk) in disks.iter().enumerate() {
            self.feed.dasd(Some(&disk.image), None, Some(&disk.model), n); // locked iff the lock file is still there
        }
    }

    pub fn close(&mut self) {
        if let Some(feed) = self.port.take() {
            feed.close();
        }
        self.feed.set_sink(None);
        if let Some(mut window) = self.window.take() {
            // the window goes with the run (one the operator opened stays, showing it ended)
            let _ = window.kill();
            let _ = window.wait();
        }
    }
}

/// Write `bound` into `file`, one line each: a file of its own renamed over the name, so a
/// viewer reads every line or none.
fn write_port_file(file: &Path, bound: &[SocketAddr]) -> std::io::Result<()> {
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bound.iter().map(|a| format!("{a}\n")).collect::<String>())?;
    std::fs::rename(&tmp, file)
}

/// Why a viewer has no wire to read from the machine in a directory.
#[derive(Debug)]
pub enum Unattached {
    /// No session of the machine names a port: no machine runs there (the port's file goes when
    /// its run ends).
    NoPort,
    /// The port the last session named refuses: no machine runs there (a run that was killed
    /// leaves its port's file behind).
    Refused(SocketAddr),
    /// The last session names a port, but no run holds the machine's lock: the run that named
    /// it was killed, and the port may since be another program's, so it is not connected to.
    Unheld(SocketAddr),
    /// The port's file names no address.
    Unreadable(PathBuf),
    /// The port named would not take the connection, for another reason.
    Failed(SocketAddr, std::io::Error),
    /// The port took the connection, and did not speak this program's control protocol.
    Spoke(SocketAddr, String),
}

impl Unattached {
    /// No machine is running in the directory.
    pub fn none_running(&self) -> bool {
        matches!(self, Unattached::NoPort | Unattached::Refused(_) | Unattached::Unheld(_))
    }
}

impl std::fmt::Display for Unattached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unattached::NoPort => f.write_str("no session of it names a panel port"),
            Unattached::Refused(at) => write!(f, "the panel's port its last session named, {at}, refuses"),
            Unattached::Unheld(at) => write!(f, "its last session named the panel's port {at}, and no run holds the machine"),
            Unattached::Unreadable(file) => write!(f, "{} names no address", file.display()),
            Unattached::Failed(at, e) => write!(f, "the panel's port {at}: {}", crate::link::strerror(e)),
            Unattached::Spoke(at, why) => write!(f, "the control port {at} answered: {why}"),
        }
    }
}

/// The panel's port of the machine in `machine`, as its session (the one in progress, else the
/// last) names it: the first address it is on.
pub fn port_of(machine: &Path) -> Result<SocketAddr, Unattached> {
    let file = crate::session::current(machine).ok_or(Unattached::NoPort)?.join(PORT_FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(Unattached::NoPort),
        Err(_) => return Err(Unattached::Unreadable(file)),
    };
    text.lines().next().and_then(|l| l.trim().parse().ok()).ok_or(Unattached::Unreadable(file))
}

/// Connect to the panel's port of the machine in `machine`, only while a run holds the
/// machine's lock: a port a killed run named may since be another program's.  A port on every
/// interface (the unspecified address) is reached on the loopback address.
pub fn connect(machine: &Path) -> Result<TcpStream, Unattached> {
    let named = port_of(machine)?;
    if crate::snapshot::running_pid(machine).is_none() {
        return Err(Unattached::Unheld(named));
    }
    let at = match named.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), named.port()),
        IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), named.port()),
        _ => named,
    };
    match solstice_host::net::connect(&at, Duration::from_secs(2)) {
        Ok(conn) => Ok(conn),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => Err(Unattached::Refused(named)),
        Err(e) => Err(Unattached::Failed(named, e)),
    }
}

/// What a viewer that attaches once says when there is nothing to attach to in `machine`.
pub fn unattached_message(machine: &Path, why: &Unattached) -> String {
    if why.none_running() {
        format!(
            "panel: no machine is running in {} ({why}; a run serves its panel from power-on to its end)",
            machine.display()
        )
    } else {
        format!("panel: could not attach to {}: {why}", machine.display())
    }
}

/// `solstice panel DIR --raw`: copy the wire of the machine in `machine` to stdout until the
/// machine ends.  Returns an exit status (0, or 2 nothing to attach to).
pub fn attach_raw(machine: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let conn = match connect(machine) {
        Ok(c) => c,
        Err(why) => {
            let _ = writeln!(err, "{}", unattached_message(machine, &why));
            return 2;
        }
    };
    let mut reader = std::io::BufReader::new(conn);
    let mut line = String::new();
    loop {
        line.clear();
        match std::io::BufRead::read_line(&mut reader, &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if out.write_all(line.as_bytes()).is_err() || out.flush().is_err() {
                    break;
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    /// The port of a directory of its own, and where it listens.
    fn port(tag: &str) -> (PathBuf, PanelPort, SocketAddr) {
        let dir = std::env::temp_dir().join(format!("solstice-feed-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(PORT_FILE);
        let feed = PanelPort::open(Some((&Listen::default(), &file)), &dir, &mut |_| {});
        let at = std::fs::read_to_string(&file).unwrap().trim().parse().unwrap();
        (dir, feed, at)
    }

    /// A connection to `at` and the first line it is told.
    fn first_line(at: SocketAddr) -> (BufReader<TcpStream>, String) {
        let c = TcpStream::connect(at).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut r = BufReader::new(c);
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        (r, line)
    }

    /// A request line that does not end is refused at its limit and its client let go; one as
    /// long as the limit allows is read, and the port serves on.
    #[test]
    fn a_line_without_an_end_ends_its_client() {
        let (dir, feed, at) = port("line");
        let (mut r, _) = first_line(at);
        let (head, tail) = (r#"{"id": 7, "request": "status", "pad": ""#, "\"}\n");
        let long = format!("{head}{}{tail}", "x".repeat(LINE_MAX - head.len() - tail.len()));
        r.get_mut().write_all(long.as_bytes()).unwrap();
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("\"id\": 7") && line.contains("\"ok\": true"), "{line}");
        // one byte past the limit, so that nothing is left unread when the client is let go
        r.get_mut().write_all(&vec![b'x'; LINE_MAX + 1]).unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("the line is longer than 65536 bytes"), "{line}");
        line.clear();
        assert_eq!(r.read_line(&mut line).unwrap(), 0, "the connection ends: {line}");
        assert!(first_line(at).1.contains(control::HELLO));
        feed.close();
        crate::remove_test_dir(&dir);
    }

    /// So many connections are served at once; one more is told why it is not, and is served
    /// once another has gone.
    #[test]
    fn a_connection_past_the_most_is_refused_until_one_goes() {
        let (dir, feed, at) = port("most");
        let mut all: Vec<_> = (0..CONNECTIONS_MAX).map(|_| first_line(at)).collect();
        assert!(all.iter().all(|(_, l)| l.contains(control::HELLO)));
        let (mut r, line) = first_line(at);
        assert!(line.contains("too many connections (64 are served at once)"), "{line}");
        assert_eq!(r.read_line(&mut String::new()).unwrap(), 0);
        all.pop();
        let again = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            first_line(at).1.contains(control::HELLO)
        });
        assert!(again);
        feed.close();
        crate::remove_test_dir(&dir);
    }

    /// An answer is owed to a slow client whatever its size, until it has left more than
    /// [`ANSWERS_MAX`] of them unread: then it is let go.
    #[test]
    fn a_client_that_reads_no_answer_is_let_go() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let stream = listener.accept().unwrap().0;
        stream.set_nonblocking(true).unwrap();
        let mut conn = Conn { id: 1, stream, owed: Vec::new() };
        let answer = "x".repeat(4 << 20);
        let taken = (0..100).take_while(|_| conn.send(&answer, false).is_ok()).count();
        assert!((3..20).contains(&taken), "{taken} answers of 4 MiB kept for it");
        assert!(conn.owed.len() <= ANSWERS_MAX + answer.len() + 1);
    }

    #[test]
    fn a_viewer_gets_the_snapshot_then_the_live_lines() {
        let dir = std::env::temp_dir().join(format!("solstice-feed-{}", std::process::id()));
        let session = dir.join(crate::session::SESSIONS).join("s");
        std::fs::create_dir_all(&session).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(attach_raw(&dir, &mut out, &mut err), 2, "no session yet");
        assert_eq!(String::from_utf8(err).unwrap(), unattached_message(&dir, &Unattached::NoPort) + "\n");
        crate::session::point_current(&dir, "s").unwrap();
        // the run holds the machine's lock while it serves the panel
        let lock = std::fs::File::create(dir.join(crate::session::LOCK)).unwrap();
        assert!(crate::sys::lock_exclusive(&lock));
        let file = session.join(PORT_FILE);
        let mut said = Vec::new();
        let feed = PanelPort::open(Some((&Listen::default(), &file)), &dir, &mut |l| said.push(l.to_string()));
        let named = port_of(&dir).unwrap();
        assert!(named.ip().is_loopback() && named.port() != 0, "{named}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("127.0.0.1:{}\n", named.port()));
        assert!(!session.join(format!("{PORT_FILE}.tmp")).exists());
        assert!(said[0].starts_with(&format!("PANEL| control port open on {named} -- ")), "{said:?}");
        assert!(said[0].ends_with(&format!("{ATTACH_COMMAND} {}", dir.display())), "{said:?}");
        feed.feed("ACT| fs cpu 32000000 opt 1048576 dasd 2097152 tape 1048576 hz 10");
        feed.feed("MACHINE| state booting 0 0.0");
        feed.feed("MACHINE| state running 5 1.0");
        feed.feed("PANEL| step 7 fn11 C6004100");
        let conn = connect(&dir).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        feed.feed("ACT| S 0.100 cpu:5");
        std::thread::sleep(Duration::from_millis(100));
        feed.close();
        let lines: Vec<String> = BufReader::new(conn).lines().map(|l| l.unwrap()).collect();
        // the hello first, then each wire line as an event
        assert_eq!(lines[0], control::hello(&dir, &session));
        let wire: Vec<String> = lines[1..]
            .iter()
            .map(|l| match control::read_message(l) {
                Some(control::Message::Wire(w)) => w,
                other => panic!("{l}: {other:?}"),
            })
            .collect();
        assert_eq!(
            wire,
            vec![
                "ACT| fs cpu 32000000 opt 1048576 dasd 2097152 tape 1048576 hz 10",
                "MACHINE| state running 5 1.0",
                "PANEL| step 7 fn11 C6004100",
                "ACT| S 0.100 cpu:5"
            ]
        );
        assert_eq!(feed.attached(), 1);
        assert!(!file.exists(), "the port's file goes with the run");
        assert!(matches!(connect(&dir), Err(Unattached::NoPort)));

        // a port the run holding the lock named that refuses: no machine runs there
        std::fs::write(&file, format!("{named}\n")).unwrap();
        match connect(&dir) {
            Err(why @ Unattached::Refused(_)) => {
                assert!(why.none_running());
                assert_eq!(
                    unattached_message(&dir, &why),
                    format!(
                        "panel: no machine is running in {} (the panel's port its last session named, {named}, refuses; a run serves \
                         its panel from power-on to its end)",
                        dir.display()
                    )
                );
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(&file, "nowhere\n").unwrap();
        assert!(matches!(connect(&dir), Err(Unattached::Unreadable(f)) if f == file));

        // a run killed leaves its port's file and no lock held: the port it names is not
        // connected to, even when another program now listens on it
        crate::sys::unlock(&lock);
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let reused = other.local_addr().unwrap();
        std::fs::write(&file, format!("{reused}\n")).unwrap();
        match connect(&dir) {
            Err(why @ Unattached::Unheld(_)) => {
                assert!(why.none_running());
                assert_eq!(
                    unattached_message(&dir, &why),
                    format!(
                        "panel: no machine is running in {} (its last session named the panel's port {reused}, and no run holds \
                         the machine; a run serves its panel from power-on to its end)",
                        dir.display()
                    )
                );
            }
            other => panic!("{other:?}"),
        }
        other.set_nonblocking(true).unwrap();
        assert!(other.accept().is_err(), "the other program's port was not connected to");
        crate::remove_test_dir(&dir);
    }

    #[test]
    fn the_run_opens_its_window_as_a_process_of_its_own() {
        // the test program stands in for this one: it refuses `panel DIR ...` and ends
        let dir = std::env::temp_dir().join(format!("solstice-feed-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut said = Vec::new();
        let session = dir.join("sessions").join("s");
        std::fs::create_dir_all(&session).unwrap();
        let mut child = open_window(&dir, &session, "the panel window was asked for", &mut |l| said.push(l.to_string())).expect("a process");
        assert!(said[0].starts_with("PANEL| window opened (the panel window was asked for), pid "), "{said:?}");
        assert!(said[0].contains(&format!("`solstice panel {} --window`", dir.display())), "{said:?}");
        let status = child.wait().unwrap();
        assert!(!status.success(), "the test program takes no panel DIR");
        assert!(session.join(WINDOW_LOG).is_file() && !dir.join(WINDOW_LOG).exists(), "its output, in the session");
        crate::remove_test_dir(&dir);
        assert!(!Panel::window_wanted(WindowMode::named("0")).opens());
        // Asked for, the window opens where the host has one; a host that uses no toolkit says
        // so instead, and opens none however it is asked.
        let asked = Panel::window_wanted(WindowMode::named("1"));
        match solstice_host::display::windowed() {
            Ok(()) => {
                assert!(asked.opens());
                assert_eq!(asked.to_string(), "the panel window was asked for");
            }
            Err(why) => {
                assert!(!asked.opens(), "{asked:?}");
                assert_eq!(asked.to_string(), why);
            }
        }
        // `Auto` opens it as the host answers, in the host's words when it does not
        let auto = Panel::window_wanted_from(WindowMode::Auto, &|_| None);
        match solstice_host::display::windowed().and_then(|()| solstice_host::display::reachable_from(&|_| None)) {
            Ok(()) => assert_eq!(auto, WindowVerdict::DisplayReachable),
            Err(why) => assert_eq!(auto.to_string(), why),
        }
        for word in ["0", "", " No ", "false", "OFF"] {
            assert_eq!(WindowMode::named(word), WindowMode::Off, "{word:?}");
        }
        for word in ["1", "yes", "True", "on "] {
            assert_eq!(WindowMode::named(word), WindowMode::On, "{word:?}");
        }
        for word in ["auto", "2", "maybe"] {
            assert_eq!(WindowMode::named(word), WindowMode::Auto, "{word:?}");
        }
    }

    #[test]
    fn the_report_names_the_peaks() {
        let m = Meters::new(10.0, true);
        let lines = m.report_lines();
        assert!(lines[0].starts_with("-- PANEL ACTIVITY: 0 sample(s) at 10 Hz over "));
        assert_eq!(lines[1], "   peak: processor 0 k inst/s (full scale 32000 k), optical 0 KB/s (fs 1.0 MB), DASD 0 KB/s (fs 2.0 MB)");
        assert_eq!(lines[2], "   served: optical 0 KB in 0 read(s); DASD 0 KB in 0 read/write(s)");
        assert_eq!(kb(58818240.0), "56.1 MB");
    }
}
