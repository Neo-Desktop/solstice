//! A snusnu concentrator reached directly: a line's logical link carried as one circuit of
//! snusnu's router protocol (a WebSocket, `snusnu.v2`, native DLC/PIU profile) in place of an
//! Ethernet and a separate router.
//!
//! A line that says `snusnu = "NETID.NAME"` has a [`port::SnusnuPort`] where a TAP's port would
//! be: the converter speaks LLC2 to it as to the other station on a LAN, the port ends that
//! link here (as a router's LLC2 adapter does) and the circuit carries what the link says --
//! identifications (XID) and TESTs both ways, that the link is up, and the information.
//!
//! The process has one [`Client`]: it dials the concentrator, publishes each line's machine (its
//! control point and its LU, LU 6.2) as this router's routes, learns the routes other routers
//! publish, and opens a line's circuit to the route named by its `snusnu` key when the converter
//! first identifies itself to the other station.
//!
//! Other routers reach the machines too: an open toward a line's CP or LU route in the session
//! profile (`CIRCUIT_PROFILE_SESSION_V1`, one LU-LU session a circuit) is accepted when that
//! line's link to its machine is up or coming up, and refused as busy when it is not or the
//! line's table of sessions is full; the session then shares the machine's link with the line's
//! own circuit ([`session`]).  An open in another profile is refused as unsupported.
//!
//! The protocol is snusnu's (`docs/websocket-protocol.md`, `proto/snusnu_ws_v1.proto`); this is
//! a separate client written from them.

pub mod msg;
pub mod pb;
pub mod port;
pub mod session;
mod tls;
pub mod ws;

use msg::{In, Resource, Route, RouteRef, SessionEvent, SnaName};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The `[snusnu]` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnusnuConfig {
    /// `HOST:PORT` dialled.
    pub address: String,
    /// The request path.
    pub path: String,
    /// The `Host` header: the concentrator's own name when it is dialled through a TLS tunnel.
    pub host: String,
    /// The router credential (a bearer token): given inline, or read from `token_file` when
    /// Meridian starts ([`SnusnuConfig::read_token`]).
    pub token: String,
    pub token_file: Option<String>,
    /// `wss://`: the connection is TLS, the concentrator's certificate checked against the
    /// host's trusted roots for this name.
    pub tls: Option<String>,
}

/// Whether this Meridian was built with TLS (the `tls` feature): it dials `wss://` itself.
pub const TLS: bool = cfg!(feature = "tls");

impl SnusnuConfig {
    /// From `ws://HOST[:PORT][/PATH]` or `wss://HOST[:PORT][/PATH]` (built with TLS); the path
    /// defaults to the concentrator's, the port to 80 or 443.  Built with TLS, a plain `ws://`
    /// goes only to this host (a tunnel's end): the token would cross the network in the clear.
    pub fn from_url(
        url: &str,
        host: Option<String>,
        token: String,
    ) -> Result<SnusnuConfig, String> {
        SnusnuConfig::from_url_allowing(url, host, token, false)
    }

    /// As [`SnusnuConfig::from_url`]; `insecure`, a plain `ws://` to another host too (a
    /// tunnel's end on a gateway, a concentrator on a trusted network): the token in the clear.
    pub fn from_url_allowing(
        url: &str,
        host: Option<String>,
        token: String,
        insecure: bool,
    ) -> Result<SnusnuConfig, String> {
        let (rest, tls) = match (url.strip_prefix("ws://"), url.strip_prefix("wss://")) {
            (Some(rest), _) => (rest, false),
            (None, Some(rest)) if TLS => (rest, true),
            (None, Some(_)) => {
                return Err(format!(
                    "url {url:?}: this Meridian was built without TLS (--no-default-features): ws://HOST:PORT/PATH, a wss:// concentrator through a local TLS tunnel such as socat"
                ))
            }
            (None, None) => {
                return Err(format!(
                    "url {url:?}: {}",
                    if TLS { "wss://HOST[:PORT]/PATH, or ws://localhost:PORT/PATH (a local tunnel)" } else { "ws://HOST:PORT/PATH" }
                ))
            }
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/router/v1/ws"),
        };
        if authority.is_empty() {
            return Err(format!("url {url:?}: no host"));
        }
        let name = host_name(authority);
        if TLS && !tls && !insecure && !loopback(name) {
            return Err(format!(
                "url {url:?}: ws:// goes to this host only (a local tunnel's end): to {name}, wss:// (the router token would cross the network in the clear), or insecure = true"
            ));
        }
        let address = if authority
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        {
            authority.to_string()
        } else {
            format!("{authority}:{}", if tls { 443 } else { 80 })
        };
        Ok(SnusnuConfig {
            // the certificate's name: the Host header's (the concentrator's own, when it is
            // dialled by an address), else the url's
            tls: tls.then(|| {
                host_name(host.as_deref().unwrap_or(authority))
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_string()
            }),
            host: host.unwrap_or_else(|| authority.to_string()),
            address,
            path: path.to_string(),
            token,
            token_file: None,
        })
    }

    /// The token read from `token_file`, if it names one (when Meridian starts: a file missing
    /// is that start's error, not the machine's configuration's).
    pub fn read_token(&mut self) -> Result<(), String> {
        if let Some(f) = &self.token_file {
            let token = std::fs::read_to_string(f)
                .map_err(|e| format!("[snusnu] token_file {f}: {e}"))?
                .trim()
                .to_string();
            check_token(&token).map_err(|e| format!("[snusnu] token_file {f}: {e}"))?;
            self.token = token;
        }
        Ok(())
    }
}

/// A token as a bearer header takes it: not empty, no spaces.
pub fn check_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.contains(char::is_whitespace) {
        Err("the token is empty or has spaces in it".into())
    } else {
        Ok(())
    }
}

/// An authority's host: `name`, `name:port`, `[v6]` or `[v6]:port`.
fn host_name(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority.find(']').map_or(authority, |i| &authority[..=i]);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() && !h.contains(':') => h,
        _ => authority,
    }
}

/// Whether `name` is this host: `localhost` or a loopback address.
fn loopback(name: &str) -> bool {
    name.eq_ignore_ascii_case("localhost")
        || name
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// What the client tells a line's port.
#[derive(Debug)]
pub enum ToPort {
    /// Connected to the concentrator, which takes information fields this large.
    Up {
        max_information: usize,
    },
    Down,
    /// The circuit is open: the other end lets this one send this many bytes.
    Opened {
        allowance: u64,
    },
    Refused(String),
    Event(msg::Event),
    Credit(u64),
    /// The circuit ended from the far side (closed, or reset and why).
    Ended(String),
    /// A session another router started toward the line's machine, on a circuit of its own.
    Session {
        id: u64,
        what: FromCircuit,
    },
}

/// What a session's circuit says.
#[derive(Debug)]
pub enum FromCircuit {
    /// The circuit is confirmed open: its far end (`from`) takes this many bytes.
    Opened {
        allowance: u64,
        from: String,
    },
    Event(SessionEvent),
    Credit(u64),
    Ended(String),
}

/// What a line's port and its converter tell the rest: how far the link to the machine is, for
/// the client to decide an open by, and which end of the machine's line the converter is, for
/// the sessions' identifiers.
#[derive(Debug, Default)]
pub struct LineState {
    link: AtomicU8,
    /// The converter is the primary of the machine's line (it polls the machine).
    pub polls: Arc<AtomicBool>,
}

/// [`LineState`]'s link: nothing, the machine identifying itself, the link up.
pub const LINK_IDLE: u8 = 0;
pub const LINK_COMING: u8 = 1;
pub const LINK_UP: u8 = 2;

/// What a line's port has the client do with its circuit.
#[derive(Debug)]
pub enum ToClient {
    /// Open the circuit, granting the other end this many bytes.
    Open {
        allowance: u64,
    },
    Event(msg::Event),
    Credit(u64),
    /// Close the circuit, or give up its open.
    Close,
    /// For a session's circuit.
    Session {
        id: u64,
        what: session::Out,
    },
}

struct LineEntry {
    tag: String,
    cp: SnaName,
    lu: SnaName,
    target: SnaName,
    tx: Sender<ToPort>,
    state: Arc<LineState>,
}

/// The client being put together: a port for each line, then [`Builder::start`].
pub struct Builder {
    cfg: SnusnuConfig,
    lines: Vec<LineEntry>,
    tx: Sender<(usize, ToClient)>,
    rx: Receiver<(usize, ToClient)>,
}

impl Builder {
    pub fn new(cfg: SnusnuConfig) -> Builder {
        let (tx, rx) = mpsc::channel();
        Builder {
            cfg,
            lines: Vec::new(),
            tx,
            rx,
        }
    }

    /// A line's port: its machine's control point and LU, and the route it reaches.
    pub fn port(
        &mut self,
        name: Option<String>,
        own: [u8; 6],
        other: [u8; 6],
        cp: SnaName,
        lu: SnaName,
        target: SnaName,
    ) -> port::SnusnuPort {
        let (tx, rx) = mpsc::channel();
        let line = self.lines.len();
        let tag = name.as_ref().map(|n| format!("[{n}] ")).unwrap_or_default();
        let state = Arc::new(LineState::default());
        self.lines.push(LineEntry {
            tag,
            cp,
            lu,
            target: target.clone(),
            tx,
            state: state.clone(),
        });
        port::SnusnuPort::new(name, line, own, other, target, rx, self.tx.clone(), state)
    }

    /// The connection's thread started: it dials, and dials again, until its Meridian stops.
    pub fn start(self) -> std::thread::JoinHandle<()> {
        let Builder { cfg, lines, rx, .. } = self;
        crate::ctx::spawn("snusnu".into(), move || run(cfg, lines, rx)).expect("a thread")
    }
}

fn say(what: String) {
    crate::ctx::say(&format!("snusnu: {what}"));
}

/// How long the connection may be silent before it is taken for lost, and how often it is
/// pinged (as snusnu's own router does).
const SILENCE: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(5);
/// RFC 6455's close codes: a closing answered with no code of its own, and this end going away
/// (Meridian stopped).
const NORMAL_CLOSURE: u16 = 1000;
const GOING_AWAY: u16 = 1001;
/// How long the concentrator's welcome is waited for, once the connection is upgraded.
const WELCOME_WAIT: Duration = Duration::from_secs(10);
/// What each open grants the other end at first, and the window kept open after.
pub const RECEIVE_WINDOW: u64 = 16384;

fn run(cfg: SnusnuConfig, lines: Vec<LineEntry>, rx: Receiver<(usize, ToClient)>) {
    let mut backoff = Duration::from_secs(1);
    while !crate::ctx::stopped() {
        let started = Instant::now();
        let end = Session::run(&cfg, &lines, &rx);
        say(format!("connection ended: {}", end.why));
        for l in &lines {
            let _ = l.tx.send(ToPort::Down);
        }
        // what the lines asked while there was no connection is void
        while rx.try_recv().is_ok() {}
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        let wait = if end.administrative {
            Duration::from_secs(300)
        } else {
            backoff
        };
        if crate::ctx::stopped() {
            return;
        }
        say(format!("dialling again in {} s", wait.as_secs()));
        crate::ctx::sleep(wait);
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

struct End {
    why: String,
    /// The concentrator refused this router (a close code 4000-4999 or 1008): a long wait.
    administrative: bool,
}

impl From<String> for End {
    fn from(why: String) -> End {
        End {
            why,
            administrative: false,
        }
    }
}

/// Each managed CP with its candidate routes.
type Bindings = Vec<(SnaName, Vec<RouteRef>)>;

/// How long a route the concentrator called gone is not opened again, unless its router
/// publishes again first: the back-off when the target is not published any more.
const GONE_FOR: Duration = Duration::from_secs(60);
/// How long an open request a line gave up is remembered, for its late answer.
const ABANDONED_FOR: Duration = Duration::from_secs(300);

/// The route that reaches `target`: an LU route of that name (a service's), else a CP route,
/// else the address book's candidate for that CP -- passing over a route the concentrator
/// called gone (`gone`, when) less than [`GONE_FOR`] before `now`.
fn route_to(
    origins: &HashMap<Vec<u8>, (Vec<u8>, Vec<Route>)>,
    bindings: &Bindings,
    gone: &[(RouteRef, Instant)],
    target: &SnaName,
    now: Instant,
) -> Option<RouteRef> {
    let usable = |r: &RouteRef| {
        !gone
            .iter()
            .any(|(g, at)| g == r && now.saturating_duration_since(*at) < GONE_FOR)
    };
    let find = |want_lu: bool| {
        origins.iter().find_map(|(router, (epoch, routes))| {
            routes.iter().find_map(|r| {
                let hit = match &r.resource {
                    Resource::LogicalUnit { lu, .. } => want_lu && lu == target,
                    Resource::ControlPoint(cp) => !want_lu && cp == target,
                };
                let at = RouteRef {
                    router_id: router.clone(),
                    epoch: epoch.clone(),
                    route_id: r.id,
                    generation: r.generation,
                };
                (hit && usable(&at)).then_some(at)
            })
        })
    };
    find(true).or_else(|| find(false)).or_else(|| {
        bindings
            .iter()
            .filter(|(cp, _)| cp == target)
            .find_map(|(_, c)| c.iter().find(|r| usable(r)).cloned())
    })
}

struct Session<'a> {
    lines: &'a [LineEntry],
    socket: ws::Socket,
    router_id: Vec<u8>,
    epoch: Vec<u8>,
    /// Every other router's routes, by its ID: its epoch and the routes.
    origins: HashMap<Vec<u8>, (Vec<u8>, Vec<Route>)>,
    /// The managed CP address book, and a revision being put together.
    bindings: Bindings,
    pending_bindings: Option<(u64, u64, Bindings)>,
    /// Each line's circuit, its open request (the line and the route asked for), and the
    /// lines by circuit.
    circuit: Vec<Option<Vec<u8>>>,
    requests: HashMap<u64, (usize, RouteRef)>,
    /// The open requests their lines gave up, and when: a circuit opened late for one is
    /// closed.
    abandoned: HashMap<u64, Instant>,
    by_circuit: HashMap<Vec<u8>, usize>,
    next_request: u64,
    /// Whether each line's target was reachable when last looked.
    reachable: Vec<bool>,
    /// The LU route each line opens from.
    sources: Vec<u64>,
    /// The routes the concentrator answered ROUTE_GONE for, and when.
    gone: Vec<(RouteRef, Instant)>,
    /// The routes this router publishes.
    routes: Vec<Route>,
    /// The circuits other routers opened toward the lines' machines.
    inbound: HashMap<Vec<u8>, Inbound>,
}

/// A circuit accepted from another router: one session toward a line's machine.
struct Inbound {
    line: usize,
    /// The session, as the line's port knows it.
    id: u64,
    /// The concentrator has confirmed the open.
    ready: bool,
    /// What the far end takes at first, and who it is.
    allowance: u64,
    from: String,
}

/// A number for each session, the same one never given twice (a port may still speak of a
/// session of a connection that is gone).
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// A line as an open toward it is decided: its machine's names, the route it reaches, how far
/// its link is and the sessions it carries.
struct Candidate<'a> {
    cp: &'a SnaName,
    lu: &'a SnaName,
    target: &'a SnaName,
    link: u8,
    sessions: usize,
}

/// The line that takes an open toward `resource` from `source` (the opening LU, and the CP
/// that hosts it), or the `OpenFailure` it is refused with: gone if no line has that machine,
/// busy if none has a link up or coming up and room in its table.  Of several (the stations of
/// a multipoint line) the one whose own circuit reaches the source is taken first, then one
/// whose link is up.
fn line_for(lines: &[Candidate], resource: &Resource, source: &[SnaName]) -> Result<usize, u64> {
    let named = |l: &Candidate| match resource {
        Resource::ControlPoint(cp) => l.cp == cp,
        Resource::LogicalUnit { lu, .. } => l.lu == lu,
    };
    if !lines.iter().any(named) {
        return Err(msg::OPEN_FAILURE_ROUTE_GONE);
    }
    lines
        .iter()
        .enumerate()
        .filter(|(_, l)| named(l) && l.link != LINK_IDLE && l.sessions < session::MAX_SESSIONS)
        .max_by_key(|(i, l)| {
            (
                source.contains(l.target),
                l.link == LINK_UP,
                std::cmp::Reverse(*i),
            )
        })
        .map(|(i, _)| i)
        .ok_or(msg::OPEN_FAILURE_BUSY)
}

/// The answer to the concentrator's probe of a route (`resource`, if it is one of this
/// router's): for a machine's CP, the link state of its line (any station of a multipoint
/// line) -- the only reach a machine on a serial line has. A link up is `LINK_ACTIVE`. A link
/// coming up (the machine has identified itself) is not known yet either way, so it is
/// `UNSPECIFIED`, which the concentrator does not store. `NO_ANSWER` means no link: the machine
/// may be silent, or still calling while its link is refused. Anything else is not a route this
/// router can probe.
fn reachability(lines: &[(&SnaName, u8)], resource: Option<&Resource>) -> u64 {
    let Some(Resource::ControlPoint(cp)) = resource else {
        return msg::REACH_UNSPECIFIED;
    };
    let links: Vec<u8> = lines
        .iter()
        .filter(|(c, _)| *c == cp)
        .map(|(_, l)| *l)
        .collect();
    if links.is_empty() {
        msg::REACH_UNSPECIFIED
    } else if links.contains(&LINK_UP) {
        msg::REACH_LINK_ACTIVE
    } else if links.contains(&LINK_COMING) {
        msg::REACH_UNSPECIFIED
    } else {
        msg::REACH_NO_ANSWER
    }
}

/// The routes this router publishes for its lines' machines -- each CP once, each LU once (the
/// stations of a multipoint line are one machine) -- and the LU route each line opens from.
fn exports(names: &[(SnaName, SnaName)]) -> (Vec<Route>, Vec<u64>) {
    let mut routes: Vec<Route> = Vec::new();
    let mut find_or_add = |resource: Resource| {
        if let Some(r) = routes.iter().find(|r| r.resource == resource) {
            return r.id;
        }
        let id = routes.len() as u64 + 1;
        routes.push(Route {
            id,
            generation: 1,
            resource,
        });
        id
    };
    let mut sources = Vec::new();
    for (cp, lu) in names {
        find_or_add(Resource::ControlPoint(cp.clone()));
        sources.push(find_or_add(Resource::LogicalUnit {
            lu: lu.clone(),
            hosting_cp: cp.clone(),
        }));
    }
    (routes, sources)
}

impl<'a> Session<'a> {
    fn run(cfg: &SnusnuConfig, lines: &'a [LineEntry], rx: &Receiver<(usize, ToClient)>) -> End {
        say(format!(
            "dialling {}{} (Host {}, path {})",
            cfg.address,
            cfg.tls.as_ref().map_or(String::new(), |n| format!(" over TLS as {n}")),
            cfg.host,
            cfg.path
        ));
        let headers = [
            format!("Authorization: Bearer {}", cfg.token),
            "X-Snusnu-Software-Name: solstice-meridian".to_string(),
            format!("X-Snusnu-Software-Version: {}", env!("CARGO_PKG_VERSION")),
        ];
        let dial = ws::Dial {
            address: &cfg.address,
            path: &cfg.path,
            host: &cfg.host,
            protocol: "snusnu.v2",
            headers: &headers,
            tls: cfg.tls.as_deref(),
        };
        let socket = match ws::Socket::connect(&dial) {
            Ok(s) => s,
            Err(e) => return e.into(),
        };
        if socket.protocol != "snusnu.v2" {
            return format!(
                "the concentrator chose subprotocol {:?}, not snusnu.v2",
                socket.protocol
            )
            .into();
        }
        let mut s = Session {
            lines,
            socket,
            router_id: Vec::new(),
            epoch: Vec::new(),
            origins: HashMap::new(),
            bindings: Vec::new(),
            pending_bindings: None,
            circuit: vec![None; lines.len()],
            requests: HashMap::new(),
            abandoned: HashMap::new(),
            by_circuit: HashMap::new(),
            next_request: 1,
            reachable: vec![false; lines.len()],
            sources: Vec::new(),
            gone: Vec::new(),
            routes: Vec::new(),
            inbound: HashMap::new(),
        };
        match s.serve(rx) {
            Ok(()) => "the client stopped".to_string().into(),
            Err(e) => e,
        }
    }

    fn send(&mut self, m: Vec<u8>) -> Result<(), End> {
        self.socket.send(ws::BINARY, &m).map_err(End::from)
    }

    fn serve(&mut self, rx: &Receiver<(usize, ToClient)>) -> Result<(), End> {
        // the welcome comes first, within WELCOME_WAIT, a stop looked for as it is waited for
        let deadline = Instant::now() + WELCOME_WAIT;
        let welcome = loop {
            match self.socket.recv().map_err(End::from)? {
                Some((ws::BINARY, m)) => break m,
                Some((ws::CLOSE, m)) => return Err(closed(&m)),
                Some(_) => {}
                None if crate::ctx::stopped() => {
                    self.socket.close(GOING_AWAY);
                    return Err(End::from("stopped".to_string()));
                }
                None if Instant::now() > deadline => {
                    return Err("no welcome".to_string().into())
                }
                None => {}
            }
        };
        let Some(In::Welcome {
            router_id,
            epoch,
            display_name,
            allowed_netid,
            max_information,
            ..
        }) = msg::read(&welcome)
        else {
            return Err("the first message is not a welcome".to_string().into());
        };
        say(format!(
            "connected as router {display_name:?}, NETID {allowed_netid}"
        ));
        (self.router_id, self.epoch) = (router_id, epoch);
        for l in self.lines {
            for n in [&l.cp, &l.lu] {
                if n.netid != allowed_netid {
                    say(format!(
                        "{}{n} is not in this router's NETID {allowed_netid}: the concentrator will not take it",
                        l.tag
                    ));
                }
            }
            say(format!(
                "{}publishes CP {} and LU {} (LU 6.2)",
                l.tag, l.cp, l.lu
            ));
        }
        let names: Vec<_> = self
            .lines
            .iter()
            .map(|l| (l.cp.clone(), l.lu.clone()))
            .collect();
        let (routes, sources) = exports(&names);
        self.sources = sources;
        let m = msg::publish(&self.epoch, 1, &routes);
        self.routes = routes;
        self.send(m)?;
        let largest = match max_information {
            0 => 16384,
            n => n.min(16384) as usize,
        };
        for l in self.lines {
            let _ = l.tx.send(ToPort::Up {
                max_information: largest,
            });
        }
        self.socket.set_wait(Duration::from_millis(5));
        let (mut heard, mut pinged) = (Instant::now(), Instant::now());
        loop {
            if crate::ctx::stopped() {
                // going away: the concentrator is told, not left to find the socket gone
                self.socket.close(GOING_AWAY);
                return Err(End::from("stopped".to_string()));
            }
            while let Some((op, m)) = self.socket.recv().map_err(End::from)? {
                heard = Instant::now();
                match op {
                    ws::BINARY => self.message(&m)?,
                    ws::CLOSE => {
                        // the close answered with its own code, as RFC 6455 asks
                        let code = m.get(..2).map_or(NORMAL_CLOSURE, |c| u16::from_be_bytes([c[0], c[1]]));
                        self.socket.close(code);
                        return Err(closed(&m));
                    }
                    _ => {}
                }
            }
            loop {
                match rx.try_recv() {
                    Ok((line, ask)) => self.line(line, ask)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // every line gone (their threads ended): going away, too
                        self.socket.close(GOING_AWAY);
                        return Ok(());
                    }
                }
            }
            if heard.elapsed() > SILENCE {
                return Err("the concentrator has been silent too long"
                    .to_string()
                    .into());
            }
            if pinged.elapsed() > PING_EVERY {
                pinged = Instant::now();
                self.socket.send(ws::PING, b"meridian").map_err(End::from)?;
            }
        }
    }

    /// The route that reaches `target` now ([`route_to`]).
    fn resolve(&self, target: &SnaName) -> Option<RouteRef> {
        route_to(
            &self.origins,
            &self.bindings,
            &self.gone,
            target,
            Instant::now(),
        )
    }

    fn line(&mut self, line: usize, ask: ToClient) -> Result<(), End> {
        let lines = self.lines;
        let l = &lines[line];
        match ask {
            ToClient::Open { allowance } => {
                if self.circuit[line].is_some() || self.requests.values().any(|(x, _)| *x == line) {
                    return Ok(());
                }
                let Some(target) = self.resolve(&l.target) else {
                    let _ = l.tx.send(ToPort::Refused(format!(
                        "no route to {} is published",
                        l.target
                    )));
                    return Ok(());
                };
                let source = RouteRef {
                    router_id: self.router_id.clone(),
                    epoch: self.epoch.clone(),
                    route_id: self.sources[line],
                    generation: 1,
                };
                let request = self.next_request;
                self.next_request += 1;
                say(format!(
                    "{}open {request}: {} to {} (route {})",
                    l.tag, l.lu, l.target, target.route_id
                ));
                let m = msg::open_request(request, &target, allowance, &source);
                self.requests.insert(request, (line, target));
                self.send(m)
            }
            ToClient::Event(e) => match self.circuit[line].clone() {
                Some(c) => self.send(msg::event(&c, &e)),
                None => Ok(()),
            },
            ToClient::Credit(a) => match self.circuit[line].clone() {
                Some(c) => self.send(msg::credit(&c, a)),
                None => Ok(()),
            },
            ToClient::Close => match self.circuit[line].take() {
                Some(c) => {
                    self.by_circuit.remove(&c);
                    self.send(msg::close(&c))
                }
                None => {
                    // an open the line gave up: its answer, should one come, is not the line's
                    let now = Instant::now();
                    self.abandoned
                        .retain(|_, at| now.duration_since(*at) < ABANDONED_FOR);
                    for (request, _) in self.requests.iter().filter(|(_, (x, _))| *x == line) {
                        self.abandoned.insert(*request, now);
                    }
                    self.requests.retain(|_, (x, _)| *x != line);
                    Ok(())
                }
            },
            ToClient::Session { id, what } => {
                let Some(c) = self
                    .inbound
                    .iter()
                    .find(|(_, s)| s.id == id && s.line == line && s.ready)
                    .map(|(c, _)| c.clone())
                else {
                    return Ok(());
                };
                match what {
                    session::Out::Event(e) => self.send(msg::event(&c, &msg::Event::Session(e))),
                    session::Out::Credit(a) => self.send(msg::credit(&c, a)),
                    session::Out::Close => {
                        self.inbound.remove(&c);
                        self.send(msg::close(&c))
                    }
                    session::Out::Reset(reason) => {
                        self.inbound.remove(&c);
                        self.send(msg::reset(&c, reason))
                    }
                }
            }
        }
    }

    /// The name a route of another router's stands for, and the CP that hosts it.
    fn names(&self, at: &RouteRef) -> Vec<SnaName> {
        let route = self
            .origins
            .get(&at.router_id)
            .filter(|(epoch, _)| *epoch == at.epoch)
            .and_then(|(_, routes)| routes.iter().find(|r| r.id == at.route_id));
        match route.map(|r| &r.resource) {
            Some(Resource::ControlPoint(cp)) => vec![cp.clone()],
            Some(Resource::LogicalUnit { lu, hosting_cp }) => vec![lu.clone(), hosting_cp.clone()],
            None => Vec::new(),
        }
    }

    /// Another router's open toward one of this router's routes: accepted for the line whose
    /// machine it names, or refused.
    fn incoming(
        &mut self,
        circuit: Vec<u8>,
        target: Option<RouteRef>,
        allowance: u64,
        source: Option<RouteRef>,
        profile: u64,
    ) -> Result<(), End> {
        // a circuit the concentrator opens again ends the session it was
        if let Some(old) = self.inbound.remove(&circuit) {
            if old.ready {
                let _ = self.lines[old.line].tx.send(ToPort::Session {
                    id: old.id,
                    what: FromCircuit::Ended("its circuit was opened again".into()),
                });
            }
        }
        let source = source.map(|s| self.names(&s)).unwrap_or_default();
        let from = source
            .first()
            .map_or("a route not published".to_string(), SnaName::to_string);
        if profile != msg::PROFILE_SESSION_V1 {
            say(format!(
                "an open from {from} in the native profile is refused: a machine's link is one circuit, its own"
            ));
            return self.send(msg::refuse(&circuit, msg::OPEN_FAILURE_UNSUPPORTED));
        }
        let resource = target
            .filter(|t| t.router_id == self.router_id && t.epoch == self.epoch)
            .and_then(|t| self.routes.iter().find(|r| r.id == t.route_id))
            .map(|r| r.resource.clone());
        let lines = self.lines;
        let candidates: Vec<Candidate> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| Candidate {
                cp: &l.cp,
                lu: &l.lu,
                target: &l.target,
                link: l.state.link.load(Ordering::Relaxed),
                sessions: self.inbound.values().filter(|s| s.line == i).count(),
            })
            .collect();
        let chosen = match &resource {
            Some(r) => line_for(&candidates, r, &source),
            None => Err(msg::OPEN_FAILURE_ROUTE_GONE),
        };
        let line = match chosen {
            Ok(line) => line,
            Err(reason) => {
                say(format!(
                    "a session from {from} is refused: {}",
                    match reason {
                        msg::OPEN_FAILURE_BUSY =>
                            "the machine's link is not up, or its line carries all the sessions it can (busy)",
                        _ => "its target is not a route published now (route gone)",
                    }
                ));
                return self.send(msg::refuse(&circuit, reason));
            }
        };
        let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        say(format!(
            "{}a session from {from} is accepted (session {id})",
            lines[line].tag
        ));
        self.inbound.insert(
            circuit.clone(),
            Inbound {
                line,
                id,
                ready: false,
                allowance,
                from,
            },
        );
        self.send(msg::accept(&circuit, session::WINDOW))
    }

    /// What a session's circuit says goes to its line's port; `false` if `circuit` is not one.
    fn session_says(&mut self, circuit: &[u8], what: FromCircuit) -> bool {
        let Some(s) = self.inbound.get(circuit) else {
            return false;
        };
        let ended = matches!(what, FromCircuit::Ended(_));
        if s.ready {
            let _ = self.lines[s.line]
                .tx
                .send(ToPort::Session { id: s.id, what });
        }
        if ended {
            self.inbound.remove(circuit);
        }
        true
    }

    fn to_line(&self, circuit: &[u8], m: ToPort) {
        if let Some(&line) = self.by_circuit.get(circuit) {
            let _ = self.lines[line].tx.send(m);
        }
    }

    fn message(&mut self, m: &[u8]) -> Result<(), End> {
        let Some(m) = msg::read(m) else {
            return Err("a malformed message from the concentrator"
                .to_string()
                .into());
        };
        match m {
            In::OriginRoutes {
                router_id,
                epoch,
                routes,
            } => {
                // a router that publishes something new may have its gone routes back; the
                // same snapshot again (a resync) brings back none
                let new = (epoch, routes);
                if self.origins.get(&router_id) != Some(&new) {
                    self.gone.retain(|(g, _)| g.router_id != router_id);
                }
                self.origins.insert(router_id, new);
            }
            In::OriginWithdraw { router_id } => {
                self.gone.retain(|(g, _)| g.router_id != router_id);
                self.origins.remove(&router_id);
            }
            In::Bindings {
                revision,
                part,
                complete,
                bindings,
            } => {
                let mut acc = match self.pending_bindings.take() {
                    Some((r, p, acc)) if r == revision && p + 1 == part => acc,
                    _ if part == 0 => Vec::new(),
                    _ => return Ok(()),
                };
                acc.extend(bindings);
                if complete {
                    self.bindings = acc;
                } else {
                    self.pending_bindings = Some((revision, part, acc));
                }
            }
            In::IncomingOpen {
                circuit,
                target,
                allowance,
                source,
                profile,
            } => self.incoming(circuit, target, allowance, source, profile)?,
            In::OpenReady { circuit } => {
                if let Some(s) = self.inbound.get_mut(&circuit) {
                    s.ready = true;
                    let what = FromCircuit::Opened {
                        allowance: s.allowance,
                        from: s.from.clone(),
                    };
                    let _ = self.lines[s.line]
                        .tx
                        .send(ToPort::Session { id: s.id, what });
                }
            }
            In::OpenResult {
                request,
                circuit,
                accepted,
                allowance,
                reason,
            } => {
                let Some((line, route)) = self.requests.remove(&request) else {
                    if self.abandoned.remove(&request).is_some() && accepted {
                        return self.send(msg::close(&circuit));
                    }
                    return Ok(());
                };
                let lines = self.lines;
                let tx = &lines[line].tx;
                if accepted {
                    self.by_circuit.insert(circuit.clone(), line);
                    self.circuit[line] = Some(circuit);
                    let _ = tx.send(ToPort::Opened { allowance });
                } else {
                    if reason == msg::OPEN_FAILURE_ROUTE_GONE {
                        // the route is stale (its router reconnected, or left): look the
                        // target up again in what is published now, passing over this one
                        say(format!(
                            "{}route {} to {} is gone: not asked again for {} s unless its router publishes",
                            lines[line].tag,
                            route.route_id,
                            lines[line].target,
                            GONE_FOR.as_secs()
                        ));
                        self.gone
                            .retain(|(g, at)| *g != route && at.elapsed() < GONE_FOR);
                        self.gone.push((route, Instant::now()));
                    }
                    let _ = tx.send(ToPort::Refused(format!(
                        "refused: {}",
                        msg::open_failure(reason)
                    )));
                }
            }
            In::Event {
                circuit,
                event: msg::Event::Session(e),
            } => {
                self.session_says(&circuit, FromCircuit::Event(e));
            }
            In::Event { circuit, event } => self.to_line(&circuit, ToPort::Event(event)),
            In::Credit { circuit, allowance } => {
                if !self.session_says(&circuit, FromCircuit::Credit(allowance)) {
                    self.to_line(&circuit, ToPort::Credit(allowance));
                }
            }
            In::Close { circuit } => {
                let why = "closed by the far end".to_string();
                if !self.session_says(&circuit, FromCircuit::Ended(why.clone())) {
                    self.to_line(&circuit, ToPort::Ended(why));
                    self.forget(&circuit);
                }
            }
            In::Reset { circuit, reason } => {
                let why = format!("reset: {}", msg::reset_reason(reason));
                if !self.session_says(&circuit, FromCircuit::Ended(why.clone())) {
                    self.to_line(&circuit, ToPort::Ended(why));
                    self.forget(&circuit);
                }
            }
            In::NodeProbe { probe_id, target } => {
                let resource = target
                    .filter(|t| t.router_id == self.router_id && t.epoch == self.epoch)
                    .and_then(|t| self.routes.iter().find(|r| r.id == t.route_id))
                    .map(|r| r.resource.clone());
                let all = self.lines;
                let lines: Vec<(&SnaName, u8)> = all
                    .iter()
                    .map(|l| (&l.cp, l.state.link.load(Ordering::Relaxed)))
                    .collect();
                let reach = reachability(&lines, resource.as_ref());
                self.send(msg::node_probe_result(probe_id, reach))?;
            }
            In::Welcome { .. } | In::Other => {}
        }
        self.look_for_targets();
        Ok(())
    }

    /// Says when a line's target becomes reachable, or stops being.
    fn look_for_targets(&mut self) {
        for (i, l) in self.lines.iter().enumerate() {
            let now = self.resolve(&l.target);
            if now.is_some() != self.reachable[i] {
                self.reachable[i] = now.is_some();
                say(match now {
                    Some(r) => format!("{}{} is reachable (route {})", l.tag, l.target, r.route_id),
                    None => format!("{}{} is no longer reachable", l.tag, l.target),
                });
            }
        }
    }

    fn forget(&mut self, circuit: &[u8]) {
        if let Some(line) = self.by_circuit.remove(circuit) {
            self.circuit[line] = None;
        }
    }
}

/// A close frame's code and reason.
fn closed(payload: &[u8]) -> End {
    let code = (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]]));
    let reason = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).into_owned();
    End {
        why: format!(
            "the concentrator closed the connection ({}{})",
            code.map_or("no code".into(), |c| c.to_string()),
            if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            }
        ),
        administrative: code.is_some_and(|c| c == 1008 || (4000..5000).contains(&c)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_names_where_to_dial() {
        let c = SnusnuConfig::from_url(
            "ws://127.0.0.1:8765",
            Some("concentrator.example.net".into()),
            "t".into(),
        )
        .unwrap();
        assert_eq!(
            (c.address.as_str(), c.path.as_str(), c.host.as_str()),
            (
                "127.0.0.1:8765",
                "/router/v1/ws",
                "concentrator.example.net"
            )
        );
        let c = SnusnuConfig::from_url("ws://localhost/x/y", None, "t".into()).unwrap();
        assert_eq!(
            (c.address.as_str(), c.path.as_str(), c.host.as_str()),
            ("localhost:80", "/x/y", "localhost")
        );
        let wss = SnusnuConfig::from_url(
            "wss://concentrator.example.net/router/v1/ws",
            None,
            "t".into(),
        );
        if TLS {
            let c = wss.unwrap();
            assert_eq!(
                (c.address.as_str(), c.tls.as_deref()),
                ("concentrator.example.net:443", Some("concentrator.example.net"))
            );
            let e = SnusnuConfig::from_url("ws://192.0.2.7:8765", None, "t".into()).unwrap_err();
            assert!(e.contains("ws:// goes to this host only"), "{e}");
            assert!(SnusnuConfig::from_url("ws://[::1]:8765", None, "t".into()).is_ok());
        } else {
            assert!(wss.unwrap_err().contains("built without TLS"));
            assert!(SnusnuConfig::from_url("ws://192.0.2.7:8765", None, "t".into()).is_ok());
        }
    }

    #[test]
    fn a_route_called_gone_is_passed_over_until_its_router_publishes_or_a_while_passes() {
        let n = |s: &str| SnaName::parse(s).unwrap();
        let target = n("POCNET.NIBBLER");
        let routes = |id| {
            vec![Route {
                id,
                generation: 1,
                resource: Resource::ControlPoint(target.clone()),
            }]
        };
        let mut origins = HashMap::new();
        origins.insert(vec![7; 16], (vec![1; 16], routes(9)));
        let bindings: Bindings = Vec::new();
        let now = Instant::now();
        let stale = route_to(&origins, &bindings, &[], &target, now).unwrap();
        assert_eq!((stale.epoch.clone(), stale.route_id), (vec![1; 16], 9));

        // the concentrator answered ROUTE_GONE: the same route is not asked for again
        let gone = vec![(stale.clone(), now)];
        assert_eq!(route_to(&origins, &bindings, &gone, &target, now), None);
        // ... until a while has passed (the back-off), and only then once more
        assert_eq!(
            route_to(&origins, &bindings, &gone, &target, now + GONE_FOR),
            Some(stale.clone())
        );
        // the far router publishes again (a new epoch and route): that one is taken at once
        origins.insert(vec![7; 16], (vec![2; 16], routes(11)));
        let fresh = route_to(&origins, &bindings, &gone, &target, now).unwrap();
        assert_eq!((fresh.epoch, fresh.route_id), (vec![2; 16], 11));
        // an address book candidate that is gone is passed over for the next one
        origins.clear();
        let other = RouteRef {
            route_id: 12,
            ..stale.clone()
        };
        let book: Bindings = vec![(target.clone(), vec![stale, other.clone()])];
        assert_eq!(route_to(&origins, &book, &gone, &target, now), Some(other));
    }

    #[test]
    fn the_stations_of_one_machine_publish_its_names_once() {
        let n = |s: &str| SnaName::parse(s).unwrap();
        let (routes, sources) = exports(&[
            (n("NETA.B10"), n("NETA.B10")),
            (n("NETA.B10"), n("NETA.B10")),
            (n("NETA.OTHER"), n("NETA.OTHERLU")),
        ]);
        assert_eq!(routes.len(), 4);
        assert_eq!(sources, [2, 2, 4]);
        assert_eq!(
            routes[3].resource,
            Resource::LogicalUnit {
                lu: n("NETA.OTHERLU"),
                hosting_cp: n("NETA.OTHER")
            }
        );
    }

    #[test]
    fn a_probe_is_answered_from_the_machines_link() {
        let n = |s: &str| SnaName::parse(s).unwrap();
        let (b10, lu, other) = (n("NETA.B10"), n("NETA.B10LU"), n("NETA.OTHER"));
        let cp = Resource::ControlPoint(b10.clone());
        let probe = |links: &[u8], r: &Resource| {
            let lines: Vec<(&SnaName, u8)> = links.iter().map(|l| (&b10, *l)).collect();
            reachability(&lines, Some(r))
        };
        assert_eq!(probe(&[LINK_UP], &cp), msg::REACH_LINK_ACTIVE);
        assert_eq!(probe(&[LINK_IDLE], &cp), msg::REACH_NO_ANSWER);
        // a link coming up is not yet known either way
        assert_eq!(probe(&[LINK_COMING], &cp), msg::REACH_UNSPECIFIED);
        assert_eq!(probe(&[LINK_IDLE, LINK_COMING], &cp), msg::REACH_UNSPECIFIED);
        assert_eq!(probe(&[LINK_COMING, LINK_UP], &cp), msg::REACH_LINK_ACTIVE);
        // the stations of a multipoint line are one machine: one link up is enough
        assert_eq!(probe(&[LINK_IDLE, LINK_UP], &cp), msg::REACH_LINK_ACTIVE);
        // not a CP of this router's, an LU route, or no route of this router's at all
        let elsewhere = Resource::ControlPoint(other.clone());
        let to_lu = Resource::LogicalUnit {
            lu,
            hosting_cp: b10.clone(),
        };
        assert_eq!(probe(&[LINK_UP], &elsewhere), msg::REACH_UNSPECIFIED);
        assert_eq!(probe(&[LINK_UP], &to_lu), msg::REACH_UNSPECIFIED);
        assert_eq!(
            reachability(&[(&b10, LINK_UP)], None),
            msg::REACH_UNSPECIFIED
        );
    }

    #[test]
    fn a_close_code_says_whether_to_wait_long() {
        let mut p = 4001u16.to_be_bytes().to_vec();
        p.extend_from_slice(b"paused");
        let e = closed(&p);
        assert!(e.administrative);
        assert!(e.why.contains("4001: paused"));
        assert!(!closed(&1012u16.to_be_bytes()).administrative);
        assert!(!closed(&[]).administrative);
    }

    #[test]
    fn an_open_goes_to_the_line_whose_machine_it_names_or_is_refused() {
        let n = |s: &str| SnaName::parse(s).unwrap();
        let (b10, lu, other) = (n("NETA.B10"), n("NETA.B10LU"), n("NETA.OTHER"));
        let (far, svc) = (n("NETB.FAR"), n("SNUSNU.SVC"));
        let line = |target, link, sessions| Candidate {
            cp: &b10,
            lu: &lu,
            target,
            link,
            sessions,
        };
        let to_lu = Resource::LogicalUnit {
            lu: lu.clone(),
            hosting_cp: b10.clone(),
        };
        let to_cp = Resource::ControlPoint(b10.clone());
        // one line, its link up: by its LU or its CP
        let one = [line(&svc, LINK_UP, 0)];
        assert_eq!(line_for(&one, &to_lu, &[]), Ok(0));
        assert_eq!(line_for(&one, &to_cp, std::slice::from_ref(&far)), Ok(0));
        // coming up is taken too (the session waits); no link at all is busy, and so is a
        // full table
        assert_eq!(line_for(&[line(&svc, LINK_COMING, 0)], &to_lu, &[]), Ok(0));
        assert_eq!(
            line_for(&[line(&svc, LINK_IDLE, 0)], &to_lu, &[]),
            Err(msg::OPEN_FAILURE_BUSY)
        );
        assert_eq!(
            line_for(&[line(&svc, LINK_UP, session::MAX_SESSIONS)], &to_lu, &[]),
            Err(msg::OPEN_FAILURE_BUSY)
        );
        // a name no line has is gone
        assert_eq!(
            line_for(&one, &Resource::ControlPoint(other.clone()), &[]),
            Err(msg::OPEN_FAILURE_ROUTE_GONE)
        );
        // the stations of a multipoint line: the one whose own circuit reaches the source
        // (by its LU or the CP hosting it), even while its link still comes up; else the
        // first whose link is up
        let stations = [
            line(&svc, LINK_UP, 0),
            line(&far, LINK_COMING, 0),
            line(&other, LINK_UP, 0),
        ];
        assert_eq!(
            line_for(&stations, &to_lu, std::slice::from_ref(&far)),
            Ok(1)
        );
        assert_eq!(
            line_for(&stations, &to_lu, &[n("NETB.FARLU"), far.clone()]),
            Ok(1)
        );
        assert_eq!(line_for(&stations, &to_lu, &[n("NETC.ELSE")]), Ok(0));
        let stations = [line(&svc, LINK_COMING, 0), line(&other, LINK_UP, 0)];
        assert_eq!(line_for(&stations, &to_lu, &[]), Ok(1));
    }

    /// A concentrator for a test: one router's connection, served by hand.
    struct Concentrator {
        stream: std::net::TcpStream,
        buf: Vec<u8>,
    }

    impl Concentrator {
        fn accept(listener: &std::net::TcpListener) -> Concentrator {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let head = String::from_utf8(head).unwrap();
            assert!(head.contains("Authorization: Bearer secret"));
            let key = head
                .lines()
                .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap();
            let accept = ws::base64(&ws::sha1(
                format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
            ));
            write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: snusnu.v2\r\n\r\n"
            )
            .unwrap();
            Concentrator {
                stream,
                buf: Vec::new(),
            }
        }

        fn send(&mut self, envelope: pb::Writer) {
            use std::io::Write;
            let f = ws::frame(ws::BINARY, &envelope.done(), [0; 4]);
            self.stream.write_all(&f).unwrap();
        }

        /// The router's next message of kind `want` (an envelope's field), others passed over.
        fn next(&mut self, want: u32) -> Vec<u8> {
            use std::io::Read;
            loop {
                if let Some((_, op, payload, used)) = ws::parse(&self.buf).unwrap() {
                    self.buf.drain(..used);
                    if op != ws::BINARY {
                        continue;
                    }
                    let f = pb::fields(&payload).unwrap();
                    let (kind, body) = f[0];
                    if kind == want {
                        return body.bytes().to_vec();
                    }
                    continue;
                }
                let mut chunk = [0u8; 4096];
                let n = self.stream.read(&mut chunk).expect("the router says more");
                assert!(n > 0, "the router closed");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn incoming(&mut self, circuit: &[u8], target: u64, profile: u64) {
            let route = |router: u8, epoch: u8, id| {
                pb::Writer::new()
                    .bytes(1, &[router; 16])
                    .bytes(2, &[epoch; 16])
                    .uint(3, id)
                    .uint(4, 1)
            };
            self.send(
                pb::Writer::new().message(
                    6,
                    pb::Writer::new()
                        .bytes(1, circuit)
                        .bytes(2, &[7; 16])
                        .message(3, route(1, 2, target))
                        .uint(4, 65536)
                        .message(5, route(7, 8, 2))
                        .uint(6, profile),
                ),
            );
        }

        /// Nothing the router sends for a while carries `circuit`.
        fn quiet(&mut self, circuit: &[u8]) {
            use std::io::Read;
            self.stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            loop {
                while let Some((_, op, payload, used)) = ws::parse(&self.buf).unwrap() {
                    self.buf.drain(..used);
                    if op != ws::BINARY {
                        continue;
                    }
                    let f = pb::fields(&payload).unwrap();
                    let inner = pb::fields(f[0].1.bytes()).unwrap_or_default();
                    assert!(
                        pb::get(&inner, 1).map_or(true, |c| c.bytes() != circuit),
                        "message {} on the circuit",
                        f[0].0
                    );
                }
                let mut chunk = [0u8; 4096];
                match self.stream.read(&mut chunk) {
                    Ok(n) if n > 0 => self.buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            self.stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
        }

        /// The router's answer to its open `request`: accepted on `circuit`, or refused.
        fn open_result(&mut self, request: u64, circuit: &[u8], reason: Option<u64>) {
            let w = pb::Writer::new().uint(1, request).bytes(2, circuit);
            let w = match reason {
                None => w.bool(3, true).uint(4, 65536),
                Some(r) => w.uint(5, r),
            };
            self.send(pb::Writer::new().message(8, w));
        }

        /// Another router's routes: its ID, epoch and routes.
        fn origin(&mut self, router: u8, epoch: u8, routes: &[Route]) {
            let snapshot = pb::fields(&msg::publish(&[epoch; 16], 1, routes)).unwrap()[0]
                .1
                .bytes()
                .to_vec();
            self.send(
                pb::Writer::new().message(
                    3,
                    pb::Writer::new()
                        .bytes(1, &[router; 16])
                        .bytes(2, &snapshot),
                ),
            );
        }

        /// The router's next open: its request and the ID of the router its target is on.
        fn open(&mut self) -> (u64, Vec<u8>) {
            let open = self.next(5);
            let f = pb::fields(&open).unwrap();
            let target = pb::fields(pb::get(&f, 2).unwrap().bytes()).unwrap();
            (
                pb::get(&f, 1).unwrap().int(),
                pb::get(&target, 1).unwrap().bytes().to_vec(),
            )
        }

        /// The router's decision on `circuit`: accepted with an allowance, or the reason.
        fn decision(&mut self, circuit: &[u8]) -> Result<u64, u64> {
            let d = self.next(7);
            let f = pb::fields(&d).unwrap();
            assert_eq!(pb::get(&f, 1).unwrap().bytes(), circuit);
            match pb::get(&f, 2).map_or(0, pb::Value::int) {
                0 => Err(pb::get(&f, 4).map_or(0, pb::Value::int)),
                _ => Ok(pb::get(&f, 3).map_or(0, pb::Value::int)),
            }
        }
    }

    #[test]
    fn the_concentrators_probe_of_a_route_is_answered() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let n = |s: &str| SnaName::parse(s).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        crate::ctx::enter(crate::ctx::Context {
            log: Arc::new(|_: &str| {}),
            stop: stop.clone(),
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut builder =
            Builder::new(SnusnuConfig::from_url(&url, None, "secret".into()).unwrap());
        let _port = builder.port(
            None,
            [2, 0, 0, 0, 0x0b, 0x10],
            [2, 0x53, 0x4e, 0, 0, 1],
            n("NETA.B10"),
            n("NETA.B10LU"),
            n("NETB.FAR"),
        );
        builder.start();
        crate::ctx::set(None);
        let mut far = Concentrator::accept(&listener);
        far.send(
            pb::Writer::new().message(
                1,
                pb::Writer::new()
                    .bytes(1, &[1; 16])
                    .bytes(2, &[2; 16])
                    .text(5, "router")
                    .text(6, "NETA")
                    .uint(8, 16384)
                    .uint(9, 1 << 20),
            ),
        );
        far.next(2);
        let mut probe = |id: u64, route: u64| {
            let at = pb::Writer::new()
                .bytes(1, &[1; 16])
                .bytes(2, &[2; 16])
                .uint(3, route)
                .uint(4, 1);
            far.send(pb::Writer::new().message(16, pb::Writer::new().uint(1, id).message(2, at)));
            let body = far.next(17);
            let r = pb::fields(&body).unwrap();
            let int = |f| pb::get(&r, f).map_or(0, pb::Value::int);
            (int(1), int(2))
        };
        // the machine's CP (route 1), its link not up; its LU (route 2); a route not published
        assert_eq!(probe(5, 1), (5, msg::REACH_NO_ANSWER));
        assert_eq!(probe(6, 2), (6, msg::REACH_UNSPECIFIED));
        assert_eq!(probe(7, 9), (7, msg::REACH_UNSPECIFIED));
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn a_meridian_stopped_tells_the_concentrator_it_is_going_away() {
        use std::io::Read;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let n = |s: &str| SnaName::parse(s).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        crate::ctx::enter(crate::ctx::Context {
            log: Arc::new(|_: &str| {}),
            stop: stop.clone(),
        });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut builder =
            Builder::new(SnusnuConfig::from_url(&url, None, "secret".into()).unwrap());
        let _port = builder.port(
            None,
            [2, 0, 0, 0, 0x0b, 0x10],
            [2, 0x53, 0x4e, 0, 0, 1],
            n("NETA.B10"),
            n("NETA.B10"),
            n("NETB.FAR"),
        );
        builder.start();
        crate::ctx::set(None);
        let mut far = Concentrator::accept(&listener);
        far.send(
            pb::Writer::new().message(
                1,
                pb::Writer::new()
                    .bytes(1, &[1; 16])
                    .bytes(2, &[2; 16])
                    .text(5, "router")
                    .text(6, "NETA")
                    .uint(8, 16384)
                    .uint(9, 1 << 20),
            ),
        );
        far.next(2);
        stop.store(true, Ordering::Relaxed);
        // the router's frames until its close: the close says 1001, going away
        let mut chunk = [0u8; 512];
        let close = loop {
            if let Some((_, op, payload, used)) = ws::parse(&far.buf).unwrap() {
                far.buf.drain(..used);
                if op == ws::CLOSE {
                    break payload;
                }
                continue;
            }
            let got = far.stream.read(&mut chunk).unwrap();
            assert!(got > 0, "the connection ended without a close frame");
            far.buf.extend_from_slice(&chunk[..got]);
        };
        assert_eq!(close, GOING_AWAY.to_be_bytes());
    }

    #[test]
    fn a_session_from_another_router_reaches_the_machine_through_a_concentrator() {
        use solstice_host::net::EthernetPort;
        use solstice_lan_iop::llc2::{ethernet, from_ethernet};
        const OWN: [u8; 6] = [2, 0, 0, 0, 0x0b, 0x10];
        const OTHER: [u8; 6] = [2, 0x53, 0x4e, 0, 0, 1];
        let n = |s: &str| SnaName::parse(s).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut builder =
            Builder::new(SnusnuConfig::from_url(&url, None, "secret".into()).unwrap());
        let mut port = builder.port(
            Some("b10".into()),
            OWN,
            OTHER,
            n("NETA.B10"),
            n("NETA.B10"),
            n("NETB.FAR"),
        );
        builder.start();
        let mut far = Concentrator::accept(&listener);
        far.send(
            pb::Writer::new().message(
                1,
                pb::Writer::new()
                    .bytes(1, &[1; 16])
                    .bytes(2, &[2; 16])
                    .text(5, "router")
                    .text(6, "NETA")
                    .uint(8, 16384)
                    .uint(9, 1 << 20),
            ),
        );
        // the router publishes its machine: CP route 1, LU route 2
        let published = far.next(2);
        assert_eq!(pb::all(&pb::fields(&published).unwrap(), 3).count(), 2);
        // the other router's routes: CP NETB.FAR (1) and its LU (2)
        let theirs = [
            Route {
                id: 1,
                generation: 1,
                resource: Resource::ControlPoint(n("NETB.FAR")),
            },
            Route {
                id: 2,
                generation: 1,
                resource: Resource::LogicalUnit {
                    lu: n("NETB.FAR"),
                    hosting_cp: n("NETB.FAR"),
                },
            },
        ];
        let snapshot = pb::fields(&msg::publish(&[8; 16], 1, &theirs)).unwrap()[0]
            .1
            .bytes()
            .to_vec();
        far.send(
            pb::Writer::new().message(3, pb::Writer::new().bytes(1, &[7; 16]).bytes(2, &snapshot)),
        );

        // the machine's link is not up: busy; a native open: unsupported; a route this router
        // does not publish: gone
        far.incoming(&[4; 16], 2, msg::PROFILE_SESSION_V1);
        assert_eq!(far.decision(&[4; 16]), Err(msg::OPEN_FAILURE_BUSY));
        far.incoming(&[5; 16], 2, msg::PROFILE_NATIVE);
        assert_eq!(far.decision(&[5; 16]), Err(msg::OPEN_FAILURE_UNSUPPORTED));
        far.incoming(&[6; 16], 9, msg::PROFILE_SESSION_V1);
        assert_eq!(far.decision(&[6; 16]), Err(msg::OPEN_FAILURE_ROUTE_GONE));

        // what the port gives the converter, once the client has had time
        let settle = |port: &mut port::SnusnuPort| {
            std::thread::sleep(Duration::from_millis(150));
            let mut out = Vec::new();
            while let Some(f) = port.recv() {
                out.push(from_ethernet(&f).unwrap().2.to_vec());
            }
            out
        };
        let converter =
            |port: &mut port::SnusnuPort, pdu: &[u8]| port.send(&ethernet(OTHER, OWN, pdu));
        // the machine identifies itself: the native circuit opens, and the link's mode is set
        settle(&mut port);
        converter(&mut port, &[4, 4, 0xBF, 0x32, 0x02]).unwrap();
        let open = far.next(5);
        let request = pb::get(&pb::fields(&open).unwrap(), 1).unwrap().int();
        far.send(
            pb::Writer::new().message(
                8,
                pb::Writer::new()
                    .uint(1, request)
                    .bytes(2, &[9; 16])
                    .bool(3, true)
                    .uint(4, 65536),
            ),
        );
        settle(&mut port);
        converter(&mut port, &[4, 4, 0x7F]).unwrap();
        settle(&mut port);

        // now the session is accepted; nothing is sent on it before the confirmation
        far.incoming(&[4; 16], 2, msg::PROFILE_SESSION_V1);
        assert_eq!(far.decision(&[4; 16]), Ok(session::WINDOW));
        settle(&mut port);
        far.quiet(&[4; 16]);
        far.send(pb::Writer::new().message(9, pb::Writer::new().bytes(1, &[4; 16])));
        let bind = vec![
            0, 0, 0x6B, 0x80, 0, 0x31, 0, 0x13, 7, 0xB0, 0xB0, 0x51, 0x33, 7, 0x87, 0x86, 0x86,
            0x87, 7, 6, 2, 0, 0, 0, 0, 0, 0, 0,
        ];
        far.send(pb::Writer(msg::event(
            &[4; 16],
            &msg::Event::Session(SessionEvent::BindRequest(bind.clone())),
        )));
        // the BIND reaches the machine's link as a FID2 unit, ODAI 1 (the converter here is
        // not the primary)
        let out = settle(&mut port);
        let unit = out
            .iter()
            .find(|p| p.len() > 4 && p[2] & 1 == 0)
            .unwrap_or_else(|| panic!("an I-frame: {out:?}"));
        assert_eq!(unit[4..8], [0x2F, 0, 0xFE, 0xFE]);
        assert_eq!(unit[8..], bind[..]);
        // the machine's response goes back on the session's circuit as the BIND's result
        let response = [0, 0, 0xEB, 0x80, 0, 0x31];
        converter(
            &mut port,
            &[&[4, 4, 0x00, 1 << 1, 0x2F, 0, 0xFE, 0xFE][..], &response].concat(),
        )
        .unwrap();
        let event = loop {
            let e = far.next(10);
            let f = pb::fields(&e).unwrap();
            if pb::get(&f, 1).unwrap().bytes() == [4; 16] {
                break e;
            }
        };
        let whole = pb::Writer::new().bytes_always(10, &event).done();
        assert_eq!(
            msg::read(&whole),
            Some(In::Event {
                circuit: vec![4; 16],
                event: msg::Event::Session(SessionEvent::BindResult {
                    accepted: true,
                    unit: response.to_vec()
                })
            })
        );
        // the far router's circuit is reset with the session up: the machine is sent a
        // cleanup UNBIND
        far.send(pb::Writer(msg::reset(&[4; 16], 2)));
        let out = settle(&mut port);
        assert!(
            out.iter().any(|p| p.len() > 4
                && p[2] & 1 == 0
                && p[4..] == [0x2F, 0, 0xFE, 0xFE, 0, 0, 0x6B, 0x80, 0, 0x32, 0x0F]),
            "{out:?}"
        );
    }

    const OWN: [u8; 6] = [2, 0, 0, 0, 0x0b, 0x10];
    const OTHER: [u8; 6] = [2, 0x53, 0x4e, 0, 0, 1];

    /// A line toward NETB.FAR whose router is connected to a test concentrator, its machine's
    /// names published.
    fn dialled() -> (port::SnusnuPort, Concentrator) {
        let n = |s: &str| SnaName::parse(s).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut builder =
            Builder::new(SnusnuConfig::from_url(&url, None, "secret".into()).unwrap());
        let port = builder.port(
            None,
            OWN,
            OTHER,
            n("NETA.B10"),
            n("NETA.B10"),
            n("NETB.FAR"),
        );
        builder.start();
        let mut far = Concentrator::accept(&listener);
        far.send(
            pb::Writer::new().message(
                1,
                pb::Writer::new()
                    .bytes(1, &[1; 16])
                    .bytes(2, &[2; 16])
                    .text(6, "NETA")
                    .uint(8, 16384),
            ),
        );
        far.next(2);
        (port, far)
    }

    /// What the port gives the converter, once the client has had time.
    fn settle(port: &mut port::SnusnuPort) -> Vec<Vec<u8>> {
        use solstice_host::net::EthernetPort;
        std::thread::sleep(Duration::from_millis(150));
        let mut out = Vec::new();
        while let Some(f) = port.recv() {
            out.push(
                solstice_lan_iop::llc2::from_ethernet(&f)
                    .unwrap()
                    .2
                    .to_vec(),
            );
        }
        out
    }

    fn converter(port: &mut port::SnusnuPort, pdu: &[u8]) {
        use solstice_host::net::EthernetPort;
        port.send(&solstice_lan_iop::llc2::ethernet(OTHER, OWN, pdu))
            .unwrap();
    }

    fn far_cp() -> Vec<Route> {
        vec![Route {
            id: 1,
            generation: 1,
            resource: Resource::ControlPoint(SnaName::parse("NETB.FAR").unwrap()),
        }]
    }

    #[test]
    fn a_route_called_gone_is_passed_over_for_another_even_when_its_router_resyncs() {
        let (mut port, mut far) = dialled();
        far.origin(7, 8, &far_cp());
        far.origin(5, 6, &far_cp());
        settle(&mut port);
        converter(&mut port, &[4, 4, 0xBF, 0x32, 0x02]);
        let (request, first) = far.open();
        far.open_result(request, &[], Some(msg::OPEN_FAILURE_ROUTE_GONE));
        // the gone route's router sends the same snapshot again: it stays gone
        let again = if first == [7; 16] { (7, 8) } else { (5, 6) };
        far.origin(again.0, again.1, &far_cp());
        settle(&mut port);
        std::thread::sleep(Duration::from_millis(5100));
        settle(&mut port);
        converter(&mut port, &[4, 4, 0xBF, 0x32, 0x02]);
        let (_, second) = far.open();
        assert_ne!(first, second);
    }

    #[test]
    fn an_open_its_line_gave_up_is_asked_again_and_its_late_circuit_closed() {
        let (mut port, mut far) = dialled();
        far.origin(7, 8, &far_cp());
        settle(&mut port);
        converter(&mut port, &[4, 4, 0xBF, 0x32, 0x02]);
        let (first, _) = far.open();
        // the converter ends its link before the answer: the next identification asks again
        converter(&mut port, &[4, 4, 0x53]);
        settle(&mut port);
        converter(&mut port, &[4, 4, 0xBF, 0x32, 0x02]);
        let (second, _) = far.open();
        assert_ne!(first, second);
        // the first open's answer comes late: its circuit is closed
        far.open_result(first, &[3; 16], None);
        let close = far.next(12);
        assert_eq!(
            pb::get(&pb::fields(&close).unwrap(), 1).unwrap().bytes(),
            [3; 16]
        );
    }
}
