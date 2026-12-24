//! The TN5250 console link: the machine's twinax display served to a TN5250 client.
//!
//! A threaded server on a host TCP port.  Outbound, each 5250 write the display takes is sent
//! to every attached client: the caller hands the link the write's datastream, the TH + RH it
//! arrived behind already dropped ([`TH_RH`]), and the link wraps it in the RFC 1205 GDS header
//! and IAC EOR.  Inbound, a client record arrives as a 10-byte GDS header (record length,
//! 0x12A0, reserved, the variable header 04 00 00 03) + the raw 5250 inbound record (cursor
//! row, column, AID, then per modified field 0x11 row col and the EBCDIC data) + IAC EOR, with
//! 0xFF IAC-escaped; [`parse_client_record`] returns the record the display's controller
//! takes.  A header-only record whose flags name Sys Req (0x0400) or Attn (0x4000) is that
//! key.  A record whose flags carry ERR (0x8000) is the client's negative response to the last
//! write it was sent: its data is the four-byte sense code, handed to `on_error` with the step
//! of the write it answers, and it is never a keystroke -- but only when the last record that
//! client was sent is one of the system's writes relayed as the system wrote it.  The caller
//! names a system write by passing its step (`send_panel(frame, Some(step))`); a frame with no
//! step is the link's own.  A rejection of the link's own frames (the screen image a client is
//! sent when it attaches or a repaint needs one, the prompt, a Restore Screen's stand-in) is
//! the link's finding and never reaches the system; the finding names the last system write
//! that client was sent, which the rejection may have answered if it crossed the link's frame
//! on the wire.
//!
//! With `query_client`, a client that attaches is also sent a Write Structured Field Query of
//! the link's own, and its Query Reply -- what the client says it is and can do -- is logged in
//! full: evidence for the display's own Query Reply (which the system reads to decide what the
//! station supports).  A Query Reply from a client is never forwarded, asked for or not: the
//! display answers the system's Query itself.
//!
//! Save Screen and Restore Screen are the display's business.  The display's controller answers
//! a Save Screen with the display's own image, which the system keeps and sends back in the
//! Restore Screen: a client is not sent the Save Screen (it would answer it with an image of its
//! own, in its own format, that no one asked for), and is sent the display's screen in place of
//! the Restore Screen (whose data is the display's image, which the client never produced).
//!
//! The display station's variant forces the client's.  A client is asked for its terminal types
//! (RFC 1091: TERMINAL-TYPE SEND, repeated to walk its list until it names the station's or
//! repeats a name) and is served only if it announces the station's own, `IBM-<type>-<model>`
//! (RFC 1205), case aside: a client of any other type, one that declines the option and one
//! that announces nothing are shown a keyboard-locked 24 x 80 panel saying which terminal type
//! to reconnect with, for as long as they stay connected: the link never closes them.  A
//! refused connection is never a client: it is not counted and is sent no panel of the system's.
//!
//! While no controller serves the station -- from start-up to the first BIND, and while the
//! system is powered off -- a client is shown a
//! keyboard-locked "System not available" prompt on the screen's bottom row from the left edge,
//! after a turning spinner, with its cursor in the upper-right corner as a 5250 station no
//! controller has contacted shows it.  It is the client's picture only: the display and the
//! system never see it.  A session that ends while the system runs (an UNBIND, a DACTLU, a
//! station down) brings no prompt: the client's screen is cleared and its keyboard locked, as
//! IBM's controller code clears its station; the system's next write lands on the blank screen.  The machine tells the link when the session state changes
//! (`station_unbound`, `station_bound`); at the BIND the client is sent the display's screen as
//! it is.  A write while nothing is bound is ordinary output all the same: it is shown over the
//! prompt, and logged and counted as a finding.  A client that attaches later is sent the
//! display's current screen image (a full repaint the display builds), not the last write,
//! which may be a fragment.  A status screen (a write that owes a definite response and hands the
//! station no send direction) is sent as it comes, every one, as IBM's own controller code shows
//! each on its station; its read is not sent, since the station cannot answer it, and a client
//! that were sent it would unlock its keyboard while the system is still working.
//!
//! A link may also serve a second terminal type, a native protocol of the machine's own
//! ([`ConsoleLink::serve_native`]; the System/38 console's, `S38-CONSOLE`).  A client that
//! announces it is not a TN5250 client: it is sent no 5250 frame, prompt or refusal, only the
//! machine's records, each framed as a telnet record (binary, IAC doubled, IAC EOR), first the
//! image the machine last gave ([`ConsoleLink::send_native`]) and then each record as the
//! machine sends it; each record it sends goes to the native handler as it arrived.  It counts
//! as a client of the link.
//!
//! The link's threads call the handlers it was given; a handler runs on the link's thread, so
//! the machine's side queues what it is handed and reads the queue on its own thread.

use solstice_host::fs::Duplicate;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use solstice_formats::ebcdic;

use crate::topology::py_repr;

pub const IAC: u8 = 255;
pub const DONT: u8 = 254;
pub const DO: u8 = 253;
pub const WONT: u8 = 252;
pub const WILL: u8 = 251;
pub const SB: u8 = 250;
pub const SE: u8 = 240;
pub const EOR: u8 = 239;
pub const BINARY: u8 = 0;
pub const EOR_OPT: u8 = 25;
pub const TTYPE: u8 = 24;
/// TERMINAL-TYPE subnegotiation codes (RFC 1091).
pub const TTYPE_IS: u8 = 0;
pub const TTYPE_SEND: u8 = 1;
/// The bytes a 5250 write arrives behind, the 2-byte FID3 TH and the 3-byte RH: the caller
/// drops them, and everything the link is handed is a bare datastream.
pub const TH_RH: usize = 5;
/// The Read Screen command (SA21-9247-06): a write whose datastream ends in it asks the
/// display for its screen.  The display's controller answers it from the display itself.
pub const READ_SCREEN: [u8; 2] = [0x04, 0x62];
/// Save Screen and Restore Screen (SA21-9247-06): a write whose datastream ends in the one, or
/// opens with the other.
pub const SAVE_SCREEN: [u8; 2] = [0x04, 0x02];
pub const RESTORE_SCREEN: [u8; 2] = [0x04, 0x12];
/// Read Immediate (SA21-9247-06 2-5): an immediate command the display answers itself, with
/// no operator key, so a client is not asked it.
pub const READ_IMMEDIATE: [u8; 2] = [0x04, 0x72];
/// The Write Structured Field Query (SA21-9247-06): the link's own, sent to a client when it
/// attaches.
pub const WSF_QUERY: [u8; 7] = [0x04, 0xf3, 0x00, 0x05, 0xd9, 0x70, 0x00];
/// The inbound record's AID for a structured-field reply, and the Query Reply's class and type.
pub const AID_WSF_REPLY: u8 = 0x88;
pub const QUERY_REPLY_ID: [u8; 2] = [0xd9, 0x70];
/// The inbound GDS header's flags that name a key carrying no aid record.
pub const GDS_FLAG_KEYS: [(u16, &str); 2] = [(0x0400, "sysreq"), (0x4000, "attn")];
/// The inbound GDS header's ERR flag (RFC 1205): the client could not apply the last write,
/// and the record's data is its negative response -- the four-byte sense code -- not an aid
/// record.
pub const GDS_FLAG_ERR: u16 = 0x8000;

/// How long a client has to answer the first TERMINAL-TYPE question, and each later one.
pub const TTYPE_WAIT: f64 = 3.0;
pub const TTYPE_NEXT_WAIT: f64 = 1.0;
/// The most names of a client's terminal-type list the link asks for.
pub const TTYPE_ROUNDS: usize = 8;

/// `bytes.hex(" ")`.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

/// True for an outbound write whose datastream ends in Read Screen.  The client still receives
/// the command, and a client answers it with the raw screen bytes -- which carry no cursor/AID
/// header and are not a keystroke.
pub fn is_read_screen(frame: &[u8]) -> bool {
    frame.ends_with(&READ_SCREEN)
}

/// What a client is sent for the system's write, whose datastream is `ds`: (the datastream to
/// send or `None`, relayed, note).  `relayed` is true when what is sent is the system's own
/// bytes; `image` is the display's screen, already updated with the write.
///
/// A Restore Screen's data is the display's image, which the client never produced: the client
/// is sent the display's screen instead (the image's own datastream when there is none yet).  A
/// Save Screen is answered by the display's controller, and a Read Immediate by the display
/// itself: the client is sent the write without it, or nothing when that was all the write held.
pub fn client_form(ds: &[u8], image: Option<&[u8]>) -> (Option<Vec<u8>>, bool, Option<&'static str>) {
    if ds.starts_with(&RESTORE_SCREEN) {
        let sent = match image {
            Some(img) if !img.is_empty() => img.to_vec(),
            _ => ds[RESTORE_SCREEN.len()..].to_vec(),
        };
        return (Some(sent), false, Some("Restore Screen: the client is sent the display's screen, not the display's saved image"));
    }
    if ds.ends_with(&SAVE_SCREEN) {
        let rest = &ds[..ds.len() - SAVE_SCREEN.len()];
        return (
            (!rest.is_empty()).then(|| rest.to_vec()),
            true,
            Some("Save Screen not relayed: the display's controller answers it with the display's own image"),
        );
    }
    if ds.ends_with(&READ_IMMEDIATE) {
        // A client asked a Read Immediate answers it as an operator record, which would reach
        // the system as a keystroke on its next read.
        let rest = &ds[..ds.len() - READ_IMMEDIATE.len()];
        return (
            (!rest.is_empty()).then(|| rest.to_vec()),
            true,
            Some("Read Immediate not relayed: the display answers it itself, with aid 00"),
        );
    }
    (Some(ds.to_vec()), true, None)
}

/// True for an inbound Query Reply record: row, column, AID 0x88, then `LL d9 70`.
pub fn is_query_reply(rec: &[u8]) -> bool {
    rec.len() >= 8 && rec[2] == AID_WSF_REPLY && rec[5..7] == QUERY_REPLY_ID
}

/// The fields of a Query Reply the display's own reply declares (display5250's `query_reply`,
/// the same offsets), for the log.
pub fn describe_query_reply(rec: &[u8]) -> String {
    let at = |a: usize, b: usize| if rec.len() >= b { hex(&rec[a..b]) } else { "(short)".to_string() };
    let text = |a: usize, b: usize| if rec.len() >= b { py_repr(&ebcdic::cp037_decode(&rec[a..b])) } else { "(short)".to_string() };
    format!(
        "{} bytes; controller hardware class {}, code level {}, device class {}, device type {}, model {}, keyboard id {}, \
         serial {}, max input fields {}, capability bytes at 49-50 {}, bytes 51-60 {}",
        rec.len(),
        at(8, 10),
        at(10, 13),
        at(29, 30),
        text(30, 34),
        text(34, 37),
        at(37, 38),
        at(40, 44),
        at(44, 46),
        at(49, 51),
        at(51, 61)
    )
}

/// The key a header-only record names -- "sysreq", "attn" -- or `None`.  Only an EMPTY payload
/// is a key: a record with an aid in it is a keystroke whatever its flags say.
pub fn no_aid_key(flags: u16, payload: &[u8]) -> Option<&'static str> {
    if !payload.is_empty() {
        return None;
    }
    GDS_FLAG_KEYS.iter().find(|(bit, _)| flags & bit != 0).map(|(_, name)| *name)
}

fn esc(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + 8);
    for x in b {
        out.push(*x);
        if *x == 0xff {
            out.push(0xff);
        }
    }
    out
}

/// A native protocol's record -> a telnet record: IAC doubled, IAC EOR after.
pub fn wrap_record(rec: &[u8]) -> Vec<u8> {
    let mut out = esc(rec);
    out.extend_from_slice(&[IAC, EOR]);
    out
}

/// A 5250 datastream -> a telnet 5250 record.
pub fn wrap_panel(ds: &[u8]) -> Vec<u8> {
    let len = (ds.len() + 10) as u16;
    let mut body = Vec::with_capacity(ds.len() + 10);
    body.extend_from_slice(&len.to_be_bytes());
    body.extend_from_slice(&[0x12, 0xA0, 0x00, 0x00, 0x04, 0x00, 0x00, 0x03]);
    body.extend_from_slice(ds);
    let mut out = esc(&body);
    out.extend_from_slice(&[IAC, EOR]);
    out
}

fn unescape(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        out.push(b[i]);
        i += if b[i] == 0xff && i + 1 < b.len() && b[i + 1] == 0xff { 2 } else { 1 };
    }
    out
}

/// Inbound telnet 5250 record bytes -> the raw inbound record.  Strips a trailing IAC EOR,
/// IAC-unescapes, drops the 10-byte GDS header.  Empty when it is not a 5250 record.
pub fn parse_client_record(raw: &[u8]) -> Vec<u8> {
    let mut b = raw;
    while b.len() >= 2 && b[b.len() - 2] == IAC && (b[b.len() - 1] == EOR || b[b.len() - 1] == 241) {
        b = &b[..b.len() - 2];
    }
    let b = unescape(b);
    if b.len() < 10 || b[2..4] != [0x12, 0xa0] {
        return Vec::new();
    }
    let hdrlen = 6 + b[6] as usize; // the variable header's length byte counts itself
    b.get(hdrlen..).map_or(Vec::new(), <[u8]>::to_vec)
}

/// The longest record a client may send: more than its header's two-byte length can say.
pub const RECORD_MAX: usize = 64 << 10;
/// How much of a telnet subnegotiation is kept: a terminal type's name is 40 characters at most
/// (RFC 1091), and what runs on past this is no option the link knows.
pub const SUBNEGOTIATION_MAX: usize = 1 << 10;
/// The connections served at once: clients, refused and negotiating ones alike.
pub const CONNECTIONS_MAX: usize = 64;

/// An event the option half of a telnet stream completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TelnetEvent {
    Will(u8),
    Wont(u8),
    Do(u8),
    Dont(u8),
    Sb(u8, Vec<u8>),
    Eor,
}

/// The option half of a telnet stream, fed as it arrives: `feed(bytes)` answers the events it
/// completes and drops the data bytes between them (a client sends none while the options are
/// negotiated).
#[derive(Default)]
pub struct TelnetOptions {
    /// 0 data, 1 after IAC, 2 after a verb, 3 in SB, 4 IAC in SB
    st: u8,
    verb: u8,
    sb: Vec<u8>,
}

impl TelnetOptions {
    pub fn new() -> TelnetOptions {
        TelnetOptions::default()
    }

    fn keep(&mut self, c: u8) {
        if self.sb.len() < SUBNEGOTIATION_MAX {
            self.sb.push(c);
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Vec<TelnetEvent> {
        let mut out = Vec::new();
        for &c in data {
            match self.st {
                0 => {
                    if c == IAC {
                        self.st = 1;
                    }
                }
                1 => {
                    if matches!(c, WILL | WONT | DO | DONT) {
                        self.verb = c;
                        self.st = 2;
                    } else if c == SB {
                        self.sb.clear();
                        self.st = 3;
                    } else {
                        if c == EOR {
                            out.push(TelnetEvent::Eor);
                        }
                        self.st = 0;
                    }
                }
                2 => {
                    out.push(match self.verb {
                        WILL => TelnetEvent::Will(c),
                        WONT => TelnetEvent::Wont(c),
                        DO => TelnetEvent::Do(c),
                        _ => TelnetEvent::Dont(c),
                    });
                    self.st = 0;
                }
                3 => {
                    if c == IAC {
                        self.st = 4;
                    } else {
                        self.keep(c);
                    }
                }
                _ => {
                    if c == SE {
                        if !self.sb.is_empty() {
                            out.push(TelnetEvent::Sb(self.sb[0], self.sb[1..].to_vec()));
                        }
                        self.st = 0;
                    } else {
                        self.keep(c); // IAC IAC inside a subnegotiation is one 0xFF
                        self.st = 3;
                    }
                }
            }
        }
        out
    }
}

/// The line a plain terminal (a client announcing a terminal type that is not a 5250 one, `xterm`
/// and the like) is sent in place of the refusal panel it could not show; `None` for a 5250
/// client, which is shown the panel.
pub fn plain_terminal_refusal(announced: &str, station: &str) -> Option<String> {
    (!announced.trim().to_uppercase().starts_with("IBM-")).then(|| {
        format!("this station is a TN5250 station: connect with a TN5250 client announcing {station} (this client announced {announced})\r\n")
    })
}

/// Is `announced` (a client's terminal type) the station's own?  Names compare without regard
/// to case (RFC 1091); nothing else counts, not even a type that could show the same screen.
pub fn terminal_type_accepted(announced: &str, station: &str) -> bool {
    announced.trim().to_uppercase() == station.trim().to_uppercase()
}

/// An operator record as a trace line shows it: the cursor and the aid, then how many field
/// bytes followed -- never what was typed (a password field is one of them).
pub fn record_head(rec: &[u8]) -> String {
    format!("{} +{} field byte(s)", hex(&rec[..rec.len().min(3)]), rec.len().saturating_sub(3))
}

/// `address:port` as a client names it (`127.0.0.1:2323`, `[::1]:2323`).
fn endpoint(address: IpAddr, port: u16) -> String {
    SocketAddr::new(address, port).to_string()
}

/// A peer's address as the log shows it: `('host', port)`, with the flow and scope ids of an
/// IPv6 one; `None` for no address.
fn addr_text(addr: Option<SocketAddr>) -> String {
    match addr {
        Some(SocketAddr::V4(a)) => format!("('{}', {})", a.ip(), a.port()),
        Some(SocketAddr::V6(a)) => format!("('{}', {}, {}, {})", a.ip(), a.port(), a.flowinfo(), a.scope_id()),
        None => "None".to_string(),
    }
}

/// How long a send to a console client, TN5250 or native, may block its sender before the client
/// is let go: one that stops reading fills its socket's buffer, and the panels and records are
/// sent from the run's thread, under the lock every other sender waits for.  Chosen here.
#[cfg(not(test))]
pub const SEND_WAIT: Duration = Duration::from_secs(2);
/// The tests' wait, so that the one with a client that stops reading is quick.
#[cfg(test)]
pub const SEND_WAIT: Duration = Duration::from_millis(500);

/// `%.1f` of a duration in seconds.
fn secs1(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64())
}

/// The link's handlers.  `on_input(record, last_panel_len)` takes an operator record,
/// `on_key(name)` a key with no aid record, `on_error(sense, step)` a client's negative
/// response to the system's write of `step`, `on_clients(count)` hears each attach and detach,
/// `log(line)` the link's own lines.  Each runs on a thread of the link's.
#[derive(Clone)]
pub struct Handlers {
    pub on_input: Option<InputHandler>,
    pub on_key: Option<KeyHandler>,
    pub on_error: Option<ErrorHandler>,
    pub on_clients: Option<ClientsHandler>,
    pub log: LogHandler,
}

pub type InputHandler = Arc<dyn Fn(&[u8], usize) + Send + Sync>;
pub type KeyHandler = Arc<dyn Fn(&str) + Send + Sync>;
pub type ErrorHandler = Arc<dyn Fn(&[u8], u64) + Send + Sync>;
/// `on_clients(count, port)`: the attached clients and the port the link listens on.
pub type ClientsHandler = Arc<dyn Fn(usize, u16) + Send + Sync>;
pub type LogHandler = Arc<dyn Fn(&str) + Send + Sync>;
/// `on_record(record)`: a native client's record ([`ConsoleLink::serve_native`]), its telnet
/// framing removed.
pub type NativeHandler = Arc<dyn Fn(&[u8]) + Send + Sync>;

impl Default for Handlers {
    fn default() -> Self {
        Handlers { on_input: None, on_key: None, on_error: None, on_clients: None, log: Arc::new(|line| println!("{line}")) }
    }
}

/// One attached connection.
struct Conn {
    id: u64,
    stream: Arc<TcpStream>,
}

/// The last record a client was sent: the system write's step (`None`: the link's own frame),
/// what, and its length on the wire.
type Sent = (Option<u64>, String, usize);

struct State {
    port: u16,
    /// The newest client.
    conn: Option<u64>,
    /// Every attached client.
    conns: Vec<Conn>,
    /// Every attached native client ([`ConsoleLink::serve_native`]).
    natives: Vec<Conn>,
    /// What a native client is sent when it attaches.
    native_image: Option<Vec<u8>>,
    last_sent: BTreeMap<u64, Sent>,
    /// Per client, the last system write it was sent: (step, what, length).
    last_relayed: BTreeMap<u64, (u64, String, usize)>,
    /// The clients whose answer to the link's own Query is still to come.
    query_owed: BTreeSet<u64>,
    last_len: usize,
    /// The fallback for a client attaching mid-session.
    last_panel: Option<Vec<u8>>,
    /// What that client is sent: see `set_screen_image`.
    screen_image: Option<Vec<u8>>,
    /// An operator record arrived since the last panel sent.
    input_since: bool,
    /// A Read Screen was relayed; its reply is the client's.
    read_screen_pending: bool,
    /// One listener per listen address, all on one port: what `close` lets go.
    listeners: Vec<TcpListener>,
    closed: bool,
    /// Every connection the listener accepted and a thread still serves (clients, refused and
    /// negotiating ones alike): what `close` lets go.
    accepted: Vec<Arc<TcpStream>>,
    /// The link's threads (the listener, one per connection, the spinner): what `close` waits on.
    threads: Vec<JoinHandle<()>>,
    placeholder_active: bool,
    /// The prompt's datastream while it is shown.
    placeholder: Option<Vec<u8>>,
    placeholder_reason: String,
    /// The last code the front panel was given, which the prompt shows after its reason.
    src: Option<u32>,
    /// One spinner per showing.
    placeholder_gen: u64,
    /// Is an LU-LU session bound on the station?  `None` until the machine first says (an
    /// embedder that never does keeps the start-up rule: the first panel retires it).
    bound: Option<bool>,
    /// Writes the system made while no LU-LU session was bound: findings.
    unbound_writes: u64,
}

struct Inner {
    addresses: Vec<IpAddr>,
    terminal_type: Option<String>,
    /// The native protocol's terminal type and the handler of its clients' records.
    native: Mutex<Option<(String, NativeHandler)>>,
    /// What the link serves, as a refused client is told ("console", "twinax station 1.0").
    what: String,
    query_client: bool,
    debug: bool,
    handlers: Handlers,
    /// How long a client has to answer the first TERMINAL-TYPE question, and each later one.
    ttype_wait: (f64, f64),
    /// The spinner's tick, in seconds.
    ph_tick: f64,
    state: Mutex<State>,
    /// The order of what clients are sent: taken by every send path.
    wire: Mutex<()>,
    next_id: AtomicU64,
}

/// The server.
#[derive(Clone)]
pub struct ConsoleLink(Arc<Inner>);

/// A thread of the link's, waited on by `close` -- whatever the thread's outcome.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ConsoleLink {
    /// A link on `port` (0: any free one) at each of `addresses`, serving `what` to clients of
    /// `terminal_type` (`None`: every client's type is accepted).
    pub fn new(port: u16, addresses: &[IpAddr], terminal_type: Option<&str>, what: &str, handlers: Handlers, query_client: bool) -> ConsoleLink {
        ConsoleLink(Arc::new(Inner {
            addresses: addresses.to_vec(),
            terminal_type: terminal_type.map(str::to_string),
            native: Mutex::new(None),
            what: what.to_string(),
            query_client,
            debug: false,
            handlers,
            ttype_wait: (TTYPE_WAIT, TTYPE_NEXT_WAIT),
            ph_tick: 0.25,
            state: Mutex::new(State {
                port,
                conn: None,
                conns: Vec::new(),
                natives: Vec::new(),
                native_image: None,
                last_sent: BTreeMap::new(),
                last_relayed: BTreeMap::new(),
                query_owed: BTreeSet::new(),
                last_len: 0,
                last_panel: None,
                screen_image: None,
                input_since: true,
                read_screen_pending: false,
                listeners: Vec::new(),
                closed: false,
                accepted: Vec::new(),
                threads: Vec::new(),
                placeholder_active: false,
                placeholder: None,
                placeholder_reason: "starting".to_string(),
                src: None,
                placeholder_gen: 0,
                bound: None,
                unbound_writes: 0,
            }),
            wire: Mutex::new(()),
            next_id: AtomicU64::new(1),
        }))
    }

    /// The same link with the terminal-type waits and the spinner's tick shortened (tests).
    pub fn with_timing(self, ttype_wait: f64, ttype_next_wait: f64, ph_tick: f64) -> ConsoleLink {
        let mut inner = Arc::try_unwrap(self.0).unwrap_or_else(|_| panic!("the link is not yet shared"));
        inner.ttype_wait = (ttype_wait, ttype_next_wait);
        inner.ph_tick = ph_tick;
        ConsoleLink(Arc::new(inner))
    }

    pub fn port(&self) -> u16 {
        lock(&self.0.state).port
    }

    pub fn addresses(&self) -> &[IpAddr] {
        &self.0.addresses
    }

    pub fn terminal_type(&self) -> Option<&str> {
        self.0.terminal_type.as_deref()
    }

    /// Attached clients.
    pub fn clients(&self) -> usize {
        let st = lock(&self.0.state);
        st.conns.len() + st.natives.len()
    }

    /// Writes the system made while no LU-LU session was bound.
    pub fn unbound_writes(&self) -> u64 {
        lock(&self.0.state).unbound_writes
    }

    fn log(&self, line: &str) {
        (self.0.handlers.log)(line);
    }

    /// Listen, on each address on one port (port 0: the port the first bind is given, on every
    /// address).  An address or port this host cannot bind is refused naming both, and nothing
    /// listens.
    pub fn start(&self) -> Result<(), String> {
        let mut port = lock(&self.0.state).port;
        let mut bound = Vec::new();
        for &address in &self.0.addresses {
            let listener = TcpListener::bind(SocketAddr::new(address, port))
                .map_err(|e| format!("the TN5250 console cannot listen on {}: {}{}", endpoint(address, port), strerror(&e), bind_refusal(&e)))?;
            port = listener.local_addr().map(|a| a.port()).unwrap_or(port); // port 0 = any free one
            let _ = listener.set_nonblocking(true);
            bound.push((address, listener));
        }
        {
            let mut st = lock(&self.0.state);
            st.port = port;
            for (_, listener) in &bound {
                st.listeners.push(listener.duplicate().map_err(|e| e.to_string())?);
            }
        }
        for (address, listener) in bound {
            let me = self.clone();
            self.spawn(move || me.accept_loop(listener));
            self.log(&format!("ConsoleLink: listening on {}", endpoint(address, port)));
        }
        match &self.0.terminal_type {
            Some(t) => self.log(&format!("ConsoleLink: the station is {t}: a client must announce that terminal type")),
            None => self.log("ConsoleLink: no station declared to the link: every client's terminal type is accepted"),
        }
        self.clients_changed();
        Ok(())
    }

    /// A thread of the link's, kept for `close` to wait on.
    fn spawn<F: FnOnce() + Send + 'static>(&self, f: F) {
        assert!(self.try_spawn(f), "the host makes no thread for the console link");
    }

    /// [`ConsoleLink::spawn`], or false when the host makes no thread.
    fn try_spawn<F: FnOnce() + Send + 'static>(&self, f: F) -> bool {
        let Ok(handle) = std::thread::Builder::new().spawn(f) else { return false };
        let mut st = lock(&self.0.state);
        st.threads.retain(|t| !t.is_finished());
        st.threads.push(handle);
        true
    }

    /// Stop: the listener closes, every connection it accepted is shut (its client sees the
    /// end of the stream), the spinner is retired, and the link's
    /// threads are waited for.  Re-runnable; the link does not listen again.
    pub fn close(&self) {
        let (conns, threads) = {
            let mut st = lock(&self.0.state);
            st.closed = true;
            st.listeners.clear();
            st.placeholder_active = false;
            st.placeholder = None;
            st.placeholder_gen += 1;
            (std::mem::take(&mut st.accepted), std::mem::take(&mut st.threads))
        };
        for c in conns {
            solstice_host::net::end_connection(&c); // wakes the connection's read
        }
        let me = std::thread::current().id();
        for t in threads {
            if t.thread().id() != me {
                let _ = t.join();
            }
        }
    }

    fn clients_changed(&self) {
        if let Some(h) = &self.0.handlers.on_clients {
            let (n, port) = {
                let st = lock(&self.0.state);
                (st.conns.len() + st.natives.len(), st.port)
            };
            h(n, port);
        }
    }

    fn accept_loop(&self, listener: TcpListener) {
        // one thread per client: every client receives every panel; input is taken from any
        loop {
            if lock(&self.0.state).closed {
                return;
            }
            match listener.accept() {
                Ok((stream, addr)) => {
                    let _ = stream.set_nonblocking(false);
                    let stream = Arc::new(stream);
                    let (closed, full) = {
                        let mut st = lock(&self.0.state);
                        let full = st.accepted.len() >= CONNECTIONS_MAX;
                        if !st.closed && !full {
                            st.accepted.push(Arc::clone(&stream));
                        }
                        (st.closed, full)
                    };
                    if closed {
                        return;
                    }
                    if full {
                        solstice_host::net::end_connection(&stream);
                        self.log(&format!("ConsoleLink: {} turned away: {CONNECTIONS_MAX} connections are served at once", addr_text(Some(addr))));
                        continue;
                    }
                    let me = self.clone();
                    let served = Arc::clone(&stream);
                    if !self.try_spawn(move || me.serve_accepted(served, addr)) {
                        solstice_host::net::end_connection(&stream);
                        lock(&self.0.state).accepted.retain(|c| !Arc::ptr_eq(c, &stream));
                    }
                }
                // nobody waiting, or a connection that could not be taken (its peer gone already,
                // no file descriptor free): the link listens on until it is closed
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn serve_accepted(&self, stream: Arc<TcpStream>, addr: SocketAddr) {
        self.serve(stream.clone(), Some(addr));
        let mut st = lock(&self.0.state);
        st.accepted.retain(|c| !Arc::ptr_eq(c, &stream));
    }

    fn serve(&self, stream: Arc<TcpStream>, addr: Option<SocketAddr>) {
        let shown = addr_text(addr);
        let (names, how) = match self.negotiate(&stream) {
            Ok(got) => got,
            Err(e) => {
                self.log(&format!("ConsoleLink: negotiation with {shown} failed: {e}"));
                solstice_host::net::end_connection(&stream);
                return;
            }
        };
        if let Some((native, on_record)) = self.native() {
            if names.last().is_some_and(|n| terminal_type_accepted(n, &native)) {
                self.serve_native_client(stream, &shown, &native, on_record);
                return;
            }
        }
        if let Some(station) = &self.0.terminal_type {
            if !names.last().is_some_and(|n| terminal_type_accepted(n, station)) {
                self.refuse(stream, &shown, &names, how);
                return;
            }
        }
        self.log(&format!("ConsoleLink: client {shown} ({})", names.last().map_or("no terminal type", |n| n)));
        if let Err(e) = stream.set_write_timeout(Some(SEND_WAIT)) {
            self.log(&format!("ConsoleLink: client {shown}: no send time-out: {}", io_repr(&e)));
        }
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut st = lock(&self.0.state);
            st.conn = Some(id);
            st.conns.push(Conn { id, stream: Arc::clone(&stream) });
        }
        self.clients_changed();
        {
            let _wire = lock(&self.0.wire);
            let (panel, what) = self.attach_frame();
            if let Some(panel) = panel {
                match (&*stream).write_all(&wrap_panel(&panel)) {
                    Ok(()) => {
                        lock(&self.0.state).last_sent.insert(id, (None, what.to_string(), panel.len()));
                        self.log(&format!("sent the current {:#x}-byte {what} to the new client", panel.len()));
                    }
                    Err(e) => self.log(&format!("re-send failed: {}", io_repr(&e))),
                }
            }
            if self.0.query_client {
                match (&*stream).write_all(&wrap_panel(&WSF_QUERY)) {
                    Ok(()) => {
                        let mut st = lock(&self.0.state);
                        st.last_sent.insert(id, (None, "Query".to_string(), WSF_QUERY.len()));
                        st.query_owed.insert(id);
                        drop(st);
                        self.log("sent the new client the link's own Query, to learn what it says it is");
                    }
                    Err(e) => self.log(&format!("the link's Query was not sent: {}", io_repr(&e))),
                }
            }
        }
        if let Err(e) = self.recv_loop(id, &stream) {
            self.log(&format!("ConsoleLink: conn err {}", io_repr(&e)));
        }
        let n = {
            let mut st = lock(&self.0.state);
            st.conns.retain(|c| c.id != id);
            st.last_sent.remove(&id);
            st.last_relayed.remove(&id);
            st.query_owed.remove(&id);
            if st.conn == Some(id) {
                st.conn = st.conns.last().map(|c| c.id);
            }
            st.conns.len()
        };
        solstice_host::net::end_connection(&stream);
        self.log(&format!("ConsoleLink: client gone, {n} attached"));
        self.clients_changed();
    }

    /// Send one wrapped record to every attached client, and let go the ones whose send fails:
    /// a client that stops reading holds the sender no longer than [`SEND_WAIT`], once, and is
    /// sent nothing after it (a send that timed out may have left part of a record on its
    /// connection).  `step`: the record is the system's own write of that step, which a client's
    /// rejection answers (`None`: the link's own frame).  Returns the clients sent to.
    fn broadcast(&self, wire: &[u8], what: &str, step: Option<u64>) -> usize {
        let conns: Vec<(u64, Arc<TcpStream>)> = lock(&self.0.state).conns.iter().map(|c| (c.id, Arc::clone(&c.stream))).collect();
        let mut ok = 0;
        for (id, stream) in conns {
            match (&*stream).write_all(wire) {
                Ok(()) => {
                    let mut st = lock(&self.0.state);
                    st.last_sent.insert(id, (step, what.to_string(), wire.len()));
                    if let Some(step) = step {
                        st.last_relayed.insert(id, (step, what.to_string(), wire.len()));
                    }
                    ok += 1;
                }
                Err(e) => {
                    // its thread sees the connection end, takes what is left of it off the
                    // link and says it has gone
                    self.log(&format!("ConsoleLink: {what} send err {}, client let go", io_repr(&e)));
                    lock(&self.0.state).conns.retain(|c| c.id != id);
                    solstice_host::net::end_connection(&stream);
                }
            }
        }
        ok
    }

    /// The telnet options (binary and end-of-record both ways), then the client's
    /// terminal-type list (RFC 1091).  Each TERMINAL-TYPE SEND asks for the next name; the
    /// walk ends at the station's name (the client's current type is then the station's), at a
    /// name the client has already given (the end of its list), after [`TTYPE_ROUNDS`] names,
    /// when the client declines the option or goes quiet.  Returns (the names in the order
    /// given, how the walk ended: "station", "end of list", "rounds", "declined", "no answer",
    /// "closed").
    fn negotiate(&self, stream: &Arc<TcpStream>) -> std::io::Result<(Vec<String>, &'static str)> {
        let mut s: &TcpStream = stream;
        s.write_all(&[IAC, DO, BINARY, IAC, WILL, BINARY, IAC, DO, EOR_OPT, IAC, WILL, EOR_OPT, IAC, DO, TTYPE])?;
        let send = [IAC, SB, TTYPE, TTYPE_SEND, IAC, SE];
        let mut opts = TelnetOptions::new();
        let mut names: Vec<String> = Vec::new();
        let native = self.native().map(|(t, _)| t);
        s.set_read_timeout(Some(Duration::from_secs_f64(self.0.ttype_wait.0)))?;
        let mut how: Option<&'static str> = None;
        let mut buf = [0u8; 256];
        let outcome = (|| -> std::io::Result<()> {
            while how.is_none() {
                let n = match s.read(&mut buf) {
                    Ok(n) => n,
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        how = Some("no answer");
                        break;
                    }
                    Err(e) => return Err(e),
                };
                if n == 0 {
                    how = Some("closed");
                    break;
                }
                for ev in opts.feed(&buf[..n]) {
                    match ev {
                        TelnetEvent::Will(TTYPE) => s.write_all(&send)?,
                        TelnetEvent::Wont(TTYPE) => how = Some("declined"),
                        TelnetEvent::Sb(TTYPE, payload) if payload.first() == Some(&TTYPE_IS) => {
                            let name = String::from_utf8_lossy(&payload[1..]).to_string();
                            if names.iter().any(|n| terminal_type_accepted(&name, n)) {
                                how = Some("end of list");
                            } else {
                                names.push(name.clone());
                                if self.0.terminal_type.as_deref().map_or(true, |t| terminal_type_accepted(&name, t))
                                    || native.as_deref().is_some_and(|t| terminal_type_accepted(&name, t))
                                {
                                    how = Some("station");
                                } else if names.len() >= TTYPE_ROUNDS {
                                    how = Some("rounds");
                                } else {
                                    s.write_all(&send)?;
                                    s.set_read_timeout(Some(Duration::from_secs_f64(self.0.ttype_wait.1)))?;
                                }
                            }
                        }
                        _ => {}
                    }
                    if how.is_some() {
                        break;
                    }
                }
            }
            Ok(())
        })();
        let _ = s.set_read_timeout(None);
        outcome?;
        Ok((names, how.unwrap_or("no answer")))
    }

    /// A client that is not the station's variant: the refusal panel, for as long as the
    /// client stays connected -- the link never closes it.  Never counted as a client, never
    /// sent a panel of the system's.  What it sends is discarded, and each record it sends is
    /// answered with the panel again, so a client that clears its screen shows it again.
    fn refuse(&self, stream: Arc<TcpStream>, shown: &str, names: &[String], _how: &str) {
        let announced = if names.is_empty() { "nothing".to_string() } else { names.join(", ") };
        let station = self.0.terminal_type.clone().unwrap_or_default();
        self.log(&format!("ConsoleLink: refused {shown}: announced {announced}, the station is {station}"));
        if let Some(line) = names.last().and_then(|n| plain_terminal_refusal(n, &station)) {
            // a plain terminal cannot show a 5250 panel: one line of text, and the end
            let mut s: &TcpStream = &stream;
            let _ = s.write_all(line.as_bytes());
            solstice_host::net::end_connection(&stream);
            return;
        }
        let native = self.native().map(|(t, _)| t);
        let panel = wrap_panel(&build_refusal_or(&station, &announced, &self.0.what, native.as_deref()));
        let since = Instant::now();
        let mut s: &TcpStream = &stream;
        let _ = (|| -> std::io::Result<()> {
            s.write_all(&panel)?;
            let mut opts = TelnetOptions::new();
            let mut buf = [0u8; 512];
            loop {
                let n = s.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                if opts.feed(&buf[..n]).contains(&TelnetEvent::Eor) {
                    s.write_all(&panel)?;
                }
            }
            Ok(())
        })();
        solstice_host::net::end_connection(&stream);
        self.log(&format!("ConsoleLink: refused client {shown} gone after {} s", secs1(since.elapsed())));
    }

    // ---- the native protocol ----------------------------------------------------------------

    /// Serve also clients that announce `terminal_type`, the machine's native protocol (see the
    /// module's notes); `on_record` takes each record they send.  Before any client attaches.
    pub fn serve_native(&self, terminal_type: &str, on_record: NativeHandler) {
        *lock(&self.0.native) = Some((terminal_type.to_string(), on_record));
        self.log(&format!("ConsoleLink: a client announcing {terminal_type} is served the native protocol"));
    }

    fn native(&self) -> Option<(String, NativeHandler)> {
        lock(&self.0.native).clone()
    }

    /// Native clients attached now.
    pub fn native_clients(&self) -> usize {
        lock(&self.0.state).natives.len()
    }

    /// Send `records` to every native client, in order, and keep `image` as what a native
    /// client that attaches later is sent: one step, so a client attaches before the records
    /// (and is sent them) or after (and its image holds them).  Returns the clients sent to.
    /// The run's thread sends, at every look: a client that stops reading holds it no longer
    /// than [`SEND_WAIT`], and one whose send fails is let go.
    pub fn send_native(&self, records: &[Vec<u8>], image: Vec<u8>) -> usize {
        let _wire = lock(&self.0.wire);
        let conns: Vec<(u64, Arc<TcpStream>)> = {
            let mut st = lock(&self.0.state);
            st.native_image = Some(image);
            st.natives.iter().map(|c| (c.id, Arc::clone(&c.stream))).collect()
        };
        if records.is_empty() {
            return conns.len();
        }
        let wire: Vec<u8> = records.iter().flat_map(|r| wrap_record(r)).collect();
        let mut ok = 0;
        for (id, stream) in conns {
            match (&*stream).write_all(&wire) {
                Ok(()) => ok += 1,
                Err(e) => {
                    // its thread sees the connection end and takes it off the list
                    self.log(&format!("ConsoleLink: native client {id}: send err {}, let go", io_repr(&e)));
                    lock(&self.0.state).natives.retain(|c| c.id != id);
                    solstice_host::net::end_connection(&stream);
                }
            }
        }
        ok
    }

    /// A client of the native protocol, from its attach (the image) to its end.
    fn serve_native_client(&self, stream: Arc<TcpStream>, shown: &str, terminal_type: &str, on_record: NativeHandler) {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        self.log(&format!("ConsoleLink: native client {shown} ({terminal_type})"));
        if let Err(e) = stream.set_write_timeout(Some(SEND_WAIT)) {
            self.log(&format!("ConsoleLink: native client {shown}: no send time-out: {}", io_repr(&e)));
        }
        {
            let _wire = lock(&self.0.wire);
            let image = {
                let mut st = lock(&self.0.state);
                st.natives.push(Conn { id, stream: Arc::clone(&stream) });
                st.native_image.clone()
            };
            if let Some(image) = image {
                if let Err(e) = (&*stream).write_all(&wrap_record(&image)) {
                    self.log(&format!("ConsoleLink: native client {shown}: image send err {}", io_repr(&e)));
                }
            }
        }
        self.clients_changed();
        if let Err(e) = self.recv_records(&stream, |raw| on_record(raw)) {
            self.log(&format!("ConsoleLink: native conn err {}", io_repr(&e)));
        }
        let n = {
            let mut st = lock(&self.0.state);
            st.natives.retain(|c| c.id != id);
            st.conns.len() + st.natives.len()
        };
        solstice_host::net::end_connection(&stream);
        self.log(&format!("ConsoleLink: native client gone, {n} attached"));
        self.clients_changed();
    }

    // ---- the "System not available" prompt and its spinner ---------------------------------

    /// Show the prompt now: at start-up, before the machine has said anything of the
    /// station's session.
    pub fn enable_placeholder(&self, reason: &str) {
        let _wire = lock(&self.0.wire);
        let gen = {
            let mut st = lock(&self.0.state);
            show_placeholder_locked(&mut st, reason);
            st.placeholder_gen
        };
        let me = self.clone();
        self.spawn(move || me.placeholder_loop(gen));
    }

    /// No LU-LU session is bound on the station: the system cannot write it.  A session that
    /// ended while the system runs ([`SESSION_ENDS`]: an UNBIND, a DACTLU, a station down)
    /// clears every client's screen and locks its keyboard ([`SESSION_END`]), as IBM's controller
    /// code clears its station; any other reason (the system powered off) shows the prompt,
    /// as does a session end while nothing of the system's has been written.  A transition that names no reason (a
    /// station up, an ACTLU) leaves the client as it is.  Client-side only: nothing here
    /// reaches the display or the system.
    pub fn station_unbound(&self, reason: Option<&str>) {
        let _wire = lock(&self.0.wire);
        let (gen, frame, conns, reason) = {
            let mut st = lock(&self.0.state);
            let was = st.bound;
            st.bound = Some(false);
            let mut reason = reason.map(str::to_string);
            if reason.is_none() && was == Some(true) {
                reason = Some("varied off".to_string()); // a bound session ended unnamed
            }
            let Some(reason) = reason else { return };
            if st.placeholder_active && reason == st.placeholder_reason {
                return;
            }
            let screen = !st.placeholder_active && st.screen_image.as_ref().is_some_and(|i| !i.is_empty());
            if screen && SESSION_ENDS.contains(&reason.as_str()) {
                let cleared = st.screen_image.as_deref() == Some(&SESSION_END[..]);
                st.screen_image = Some(SESSION_END.to_vec());
                st.last_panel = None;
                let conns = !st.conns.is_empty();
                drop(st);
                if !cleared {
                    self.log(&format!("ConsoleLink: no LU-LU session is bound ({reason}) -> the screen cleared, the keyboard locked"));
                    if conns {
                        self.broadcast(&wrap_panel(&SESSION_END), "session end", None);
                    }
                }
                return;
            }
            show_placeholder_locked(&mut st, &reason);
            (st.placeholder_gen, st.placeholder.clone().unwrap_or_default(), !st.conns.is_empty(), reason)
        };
        let named = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
        self.log(&format!("ConsoleLink: no LU-LU session is bound{named} -> System not available shown"));
        if conns {
            self.broadcast(&wrap_panel(&frame), "placeholder", None);
        }
        let me = self.clone();
        self.spawn(move || me.placeholder_loop(gen));
    }

    /// The front panel's code, posted: the prompt shows the last one after its reason, whatever
    /// the reason and whatever the system cleared since -- redrawn in place while the prompt is
    /// up (no Clear Unit, so no flicker).  A bound session is left as it is.
    pub fn post_src(&self, code: u32) {
        let _wire = lock(&self.0.wire);
        let shown = {
            let mut st = lock(&self.0.state);
            if st.src.replace(code) == Some(code) || !st.placeholder_active {
                return;
            }
            let shown = prompt_reason(&st, &st.placeholder_reason);
            st.placeholder = Some(build_placeholder(&shown));
            (!st.conns.is_empty()).then_some(shown)
        };
        if let Some(shown) = shown {
            self.broadcast(&wrap_panel(&reason_frame(&shown)), "placeholder", None);
        }
    }

    /// An LU-LU session is bound on the station: the prompt goes, and every client is sent the
    /// display's screen as it is (`set_screen_image`, called first) -- blank until the system
    /// writes it.
    pub fn station_bound(&self) {
        let _wire = lock(&self.0.wire);
        let (shown, image, conns) = {
            let mut st = lock(&self.0.state);
            if st.bound == Some(true) {
                return;
            }
            st.bound = Some(true);
            let shown = retire_placeholder_locked(&mut st);
            st.input_since = true;
            (shown, st.screen_image.clone(), !st.conns.is_empty())
        };
        self.log(&format!(
            "ConsoleLink: an LU-LU session is bound{}",
            if shown { " -> System not available retired; the client is sent the display's screen" } else { "" }
        ));
        if let (true, true, Some(image)) = (shown, conns, image) {
            if !image.is_empty() {
                self.broadcast(&wrap_panel(&image), "panel", None);
            }
        }
    }

    fn placeholder_loop(&self, gen: u64) {
        let mut i = 0u64;
        loop {
            std::thread::sleep(Duration::from_secs_f64(self.0.ph_tick));
            let _wire = lock(&self.0.wire);
            {
                let st = lock(&self.0.state);
                if st.closed || !st.placeholder_active || gen != st.placeholder_gen {
                    return;
                }
                if st.conns.is_empty() {
                    continue;
                }
                i += 1;
            }
            self.broadcast(&wrap_panel(&spin_frame(i)), "placeholder", None);
        }
    }

    /// What a just-attached client is sent: the prompt while it is shown, else the screen
    /// image, else the last frame.  Clears the identical-frame check: this client must still
    /// get the next repaint.
    fn attach_frame(&self) -> (Option<Vec<u8>>, &'static str) {
        let mut st = lock(&self.0.state);
        let out = if st.placeholder_active {
            (st.placeholder.clone(), "System not available prompt")
        } else {
            match &st.screen_image {
                Some(img) if !img.is_empty() => (Some(img.clone()), "screen image"),
                _ => (st.last_panel.clone(), "last panel (no screen image)"),
            }
        };
        st.input_since = true;
        out
    }

    /// The datastream that repaints the CURRENT screen, built by the display.  Called on the
    /// machine's thread beside `send_panel`, so the accept thread can send it without crossing
    /// back.  An empty image leaves the previous one standing.
    pub fn set_screen_image(&self, image: &[u8]) {
        if image.is_empty() {
            return;
        }
        lock(&self.0.state).screen_image = Some(image.to_vec());
    }

    // ---- status screens ------------------------------------------------------------------------

    /// A status-screen write (`step`: the system write's, see `send_panel`): sent at once, in
    /// its client form ([`status_form`]).  Returns what `send_panel` does.
    pub fn send_status(&self, frame: &[u8], step: Option<u64>) -> String {
        self.send_panel(status_form(frame), step)
    }

    /// A panel (a datastream) to every client.  An identical frame with no operator input
    /// since is not sent again (it would repaint the client under the operator's fingers).
    /// `step` names the frame as the system's write of that step, which a client's rejection
    /// answers; a frame with no step (the display's screen for a repaint) is the link's own.
    /// Returns "sent", or why nothing was: "no client", "unchanged, no operator input since",
    /// "a Save Screen or Read Immediate alone" or "the send failed".
    pub fn send_panel(&self, frame: &[u8], step: Option<u64>) -> String {
        let _wire = lock(&self.0.wire);
        let (unbound, retired, wire, relayed, note, conns, unbound_writes) = {
            let mut st = lock(&self.0.state);
            let unbound = st.bound == Some(false);
            if unbound {
                st.unbound_writes += 1;
            }
            let retired = retire_placeholder_locked(&mut st);
            if st.last_panel.as_deref() == Some(frame) && !st.input_since && !retired {
                return if st.conns.is_empty() { "no client" } else { "unchanged, no operator input since" }.to_string();
            }
            st.input_since = false;
            st.last_len = frame.len();
            st.last_panel = Some(frame.to_vec());
            st.read_screen_pending = false;
            // The client shows the prompt, not the screen this write amends: a fragment
            // would paint over the prompt, so it is sent the display's whole screen.
            let image = st.screen_image.clone().filter(|i| !i.is_empty());
            let (wire, relayed, note) = match (retired, &image) {
                (true, Some(image)) => (Some(image.clone()), false, None),
                _ if step.is_some() => client_form(frame, image.as_deref()),
                _ => (Some(frame.to_vec()), false, None),
            };
            (unbound, retired, wire, relayed, note, !st.conns.is_empty(), st.unbound_writes)
        };
        let sends_frame = wire.as_deref() == Some(frame) || relayed;
        if let Some(note) = note {
            self.log(&format!("ConsoleLink: {note}"));
        }
        if unbound {
            self.log(&format!(
                "ConsoleLink: FINDING: the system wrote the display while no LU-LU session is bound ({unbound_writes} so far); \
                 the write is shown{}",
                if retired { ", over the prompt" } else { "" }
            ));
        } else if retired {
            self.log(&format!(
                "ConsoleLink: a panel of the system's -> placeholder retired{}",
                if !sends_frame { "; the client is sent the display's screen" } else { "" }
            ));
        }
        if !conns {
            return "no client".to_string();
        }
        let Some(wire) = wire else { return "a Save Screen or Read Immediate alone".to_string() };
        if self.broadcast(&wrap_panel(&wire), if relayed { "panel" } else { "screen image" }, if relayed { step } else { None }) == 0 {
            return "the send failed".to_string();
        }
        if is_read_screen(&wire) {
            lock(&self.0.state).read_screen_pending = true;
        }
        "sent".to_string()
    }

    /// A client's Query Reply: logged in full and dropped, never forwarded -- the display
    /// answers the system's Query itself.  While the client owes an answer to the link's own
    /// Query, any structured-field reply (AID 0x88) is taken as that answer.
    fn take_query_reply(&self, id: u64, rec: &[u8]) -> bool {
        let owed = {
            let mut st = lock(&self.0.state);
            let owed = st.query_owed.contains(&id);
            if !(is_query_reply(rec) || (owed && rec.len() >= 3 && rec[2] == AID_WSF_REPLY)) {
                return false;
            }
            st.query_owed.remove(&id);
            owed
        };
        self.log(&format!(
            "ConsoleLink: the client's own Query Reply ({}, not forwarded): {}",
            if owed { "the answer to the link's Query" } else { "not asked for" },
            describe_query_reply(rec)
        ));
        self.log(&format!("ConsoleLink: the client's own Query Reply, verbatim: {}", hex(rec)));
        true
    }

    /// The client's own answer to a relayed Read Screen: dropped (the display's controller
    /// has already answered the command), and said so.  One record per Read Screen, and only
    /// until the next panel.
    fn drop_read_screen_reply(&self, rec: &[u8]) -> bool {
        {
            let mut st = lock(&self.0.state);
            if !st.read_screen_pending {
                return false;
            }
            st.read_screen_pending = false;
        }
        self.log(&format!(
            "dropped the client's Read Screen reply ({} bytes, {} ...): the display's controller answers Read Screen itself, and \
             this record has no cursor/AID header",
            rec.len(),
            hex(&rec[..rec.len().min(8)])
        ));
        true
    }

    /// A record with the ERR flag: the client rejected the last record it was sent.  Only a
    /// rejection of the system's own write goes on to the system.
    fn negative(&self, id: u64, rec: &[u8]) {
        if rec.len() < 4 {
            self.log(&format!(
                "a negative response from the client with {} data byte(s), not a four-byte sense code ({}): dropped",
                rec.len(),
                hex(rec)
            ));
            return;
        }
        let (sent, before) = {
            let st = lock(&self.0.state);
            (st.last_sent.get(&id).cloned(), st.last_relayed.get(&id).cloned())
        };
        let (step, what, n) = sent.unwrap_or((None, "nothing".to_string(), 0));
        let Some(step) = step else {
            self.log(&format!(
                "ConsoleLink: FINDING: the client REJECTED the link's own {what} ({n:#x} bytes on the wire) with sense {}; it is \
                 not the system's write, so nothing goes to the system{}",
                hex(&rec[..4]),
                match before {
                    None => String::new(),
                    Some((s, w, l)) => format!(
                        " (the last system write this client was sent is step {s}'s {w}, {l:#x} bytes: if the rejection crossed \
                         the link's frame on the wire it was that write's, and the system is not told)"
                    ),
                }
            ));
            return;
        };
        self.log(&format!("the client REJECTED the last write (step {step}): negative response, sense {}", hex(&rec[..4])));
        match &self.0.handlers.on_error {
            Some(h) => h(&rec[..4], step),
            None => self.log(&format!("negative response (no handler) {}", hex(rec))),
        }
    }

    fn recv_loop(&self, id: u64, stream: &Arc<TcpStream>) -> std::io::Result<()> {
        self.recv_records(stream, |raw| self.record(id, raw))
    }

    /// Read `stream`'s telnet records until it ends, handing each to `on_record`.  A record longer
    /// than [`RECORD_MAX`] is an error: the end of the client.
    fn recv_records(&self, stream: &Arc<TcpStream>, mut on_record: impl FnMut(&[u8])) -> std::io::Result<()> {
        // a telnet state machine: IAC commands stripped, IAC IAC unescaped, a record cut at
        // IAC EOR
        let mut s: &TcpStream = stream;
        let mut cur: Vec<u8> = Vec::new();
        let mut st = 0u8; // 0 data, 1 after IAC, 2 after an option verb
        let mut buf = [0u8; 512];
        loop {
            let n = match s.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) => return Err(e),
            };
            if self.0.debug {
                self.log(&format!("recv {}", hex(&buf[..n])));
            }
            for &c in &buf[..n] {
                match st {
                    0 => {
                        if c == IAC {
                            st = 1;
                        } else {
                            cur.push(c);
                        }
                    }
                    1 => {
                        if c == IAC {
                            cur.push(0xFF);
                            st = 0;
                        } else if c == EOR {
                            let raw = std::mem::take(&mut cur);
                            st = 0;
                            on_record(&raw);
                        } else if (251..=254).contains(&c) {
                            st = 2;
                        } else {
                            st = 0;
                        }
                    }
                    _ => st = 0,
                }
                if cur.len() > RECORD_MAX {
                    return Err(std::io::Error::new(ErrorKind::InvalidData, format!("a record longer than {RECORD_MAX} bytes")));
                }
            }
        }
    }

    /// One record a client sent, its telnet framing already removed.
    fn record(&self, id: u64, raw: &[u8]) {
        let Some(rec) = degds(raw) else {
            self.log(&format!("unparsed record (dropped): {} byte(s), header {}", raw.len(), hex(&raw[..raw.len().min(10)])));
            return;
        };
        let h = gds_header(raw);
        match h {
            None => self.log(&format!("inbound GDS header too short to read: {}", hex(&raw[..raw.len().min(10)]))),
            Some((vh, flags, opcode)) => self.log(&format!(
                "inbound GDS varhdr={vh} flags={flags:#06x} opcode={opcode:#04x}, {} data byte{}{}",
                rec.len(),
                if rec.len() == 1 { "" } else { "s" },
                if rec.len() < 3 { "  <-- NO AID: this key is named by flags/opcode alone" } else { "" }
            )),
        }
        if let Some((_, flags, _)) = h {
            if flags & GDS_FLAG_ERR != 0 {
                self.negative(id, &rec);
                return;
            }
        }
        let key = h.and_then(|(_, flags, _)| no_aid_key(flags, &rec));
        if rec.is_empty() && key.is_none() {
            self.log(&format!("a no-AID record naming no key this link knows (header {}): dropped", hex(&raw[..raw.len().min(10)])));
            return;
        }
        if let Some(key) = key {
            match &self.0.handlers.on_key {
                Some(h) => h(key),
                None => self.log(&format!("key {key} (no handler)")),
            }
            return;
        }
        if self.take_query_reply(id, &rec) || self.drop_read_screen_reply(&rec) {
            return;
        }
        match &self.0.handlers.on_input {
            Some(h) => {
                let last_len = {
                    let mut st = lock(&self.0.state);
                    st.input_since = true;
                    st.last_len
                };
                h(&rec, last_len);
            }
            None => self.log(&format!("input (no handler) {}", record_head(&rec))),
        }
    }
}

/// A record's data bytes (telnet already stripped) -> the raw inbound record.
fn degds(rec: &[u8]) -> Option<Vec<u8>> {
    if rec.len() < 10 || rec[2..4] != [0x12, 0xa0] {
        return None;
    }
    Some(rec.get(6 + rec[6] as usize..).map_or(Vec::new(), <[u8]>::to_vec))
}

/// (variable header length, flags, opcode) of an inbound GDS header, or `None`.
fn gds_header(rec: &[u8]) -> Option<(u8, u16, u8)> {
    if rec.len() < 10 || rec[6] < 4 {
        return None;
    }
    Some((rec[6], u16::from_be_bytes([rec[7], rec[8]]), rec[9]))
}

/// The prompt's reason as shown: `reason`, then the last code the front panel was given.
fn prompt_reason(st: &State, reason: &str) -> String {
    match st.src {
        Some(code) => format!("{reason}  {code:08X}"),
        None => reason.to_string(),
    }
}

fn show_placeholder_locked(st: &mut State, reason: &str) {
    st.placeholder = Some(build_placeholder(&prompt_reason(st, reason)));
    st.placeholder_reason = reason.to_string();
    st.placeholder_active = true;
    st.placeholder_gen += 1;
}

/// The prompt goes.  True if it was shown.
fn retire_placeholder_locked(st: &mut State) -> bool {
    let was = st.placeholder_active;
    st.placeholder_active = false;
    st.placeholder = None;
    st.placeholder_gen += 1;
    was
}

/// An I/O error as the log shows it: `OSError('the message')`.
fn io_repr(e: &std::io::Error) -> String {
    format!("OSError({})", py_repr(&strerror(e)))
}

/// The C library's text for an I/O error, without Rust's "(os error N)".
pub fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// What follows a refused bind's error: why the host refused it and what to do, where the host
/// explains it (Windows' reserved ranges of ports); else nothing.
pub fn bind_refusal(e: &std::io::Error) -> String {
    solstice_host::net::bind_refusal(e).map(|why| format!(" -- {why}")).unwrap_or_default()
}

fn sba(r: u8, c: u8) -> [u8; 3] {
    [0x11, r, c]
}

fn ic(r: u8, c: u8) -> [u8; 3] {
    [0x13, r, c]
}

fn cp037(text: &str) -> Vec<u8> {
    text.chars().map(|c| ebcdic::cp037_byte(c).unwrap_or(0x6f)).collect() // '?' for a character the page lacks
}

/// The panel a refused client is shown, 24 x 80 so every 5250 client can show it: Clear Unit
/// and a Write To Display that leaves the keyboard LOCKED, with no read.
pub fn build_refusal(station: &str, announced: &str, what: &str) -> Vec<u8> {
    build_refusal_or(station, announced, what, None)
}

/// [`build_refusal`], naming also the native protocol's terminal type `native` when the link
/// serves one.
pub fn build_refusal_or(station: &str, announced: &str, what: &str, native: Option<&str>) -> Vec<u8> {
    let line = |row: u8, text: &str, attr: u8| {
        let b: Vec<u8> = cp037(text).into_iter().take(76).collect();
        let mut out = sba(row, 2).to_vec();
        out.push(attr);
        out.extend_from_slice(&b);
        out.push(0x20);
        out
    };
    let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x00];
    ds.extend(line(8, &format!("This {what} is an {station} display station."), 0x22));
    ds.extend(line(10, &format!("Your TN5250 client announced {announced}."), 0x20));
    ds.extend(line(12, &format!("Reconnect with the terminal type {station}."), 0x22));
    if let Some(native) = native {
        ds.extend(line(14, &format!("A client of the {what}'s own protocol announces {native}."), 0x20));
    }
    ds
}

/// The reasons a session ends while the system runs (`bus::unavailable_reason`'s for an UNBIND,
/// a DACTLU and a station down): the client's screen is cleared, no prompt.
pub const SESSION_ENDS: [&str; 3] = ["varied off", "deactivated", "station down"];
/// What a client is sent when the session ends: Clear Unit, then a Write To Display with no
/// orders whose first control byte resets any pending aid and locks the keyboard
/// (SA21-9247-06 2-39, CC1 `001`) and whose second unlocks nothing.
pub const SESSION_END: [u8; 6] = [0x04, 0x40, 0x04, 0x11, 0x20, 0x00];

/// The client's form of a status screen: the write without the read it ends in, if any.  The
/// write handed the station no send direction, so the station cannot answer the read
/// (SA21-9247-06 2-7: the CD must be on before anything goes back), and a TN5250 client sent a
/// read unlocks its keyboard whatever the read's control character says.
pub fn status_form(ds: &[u8]) -> &[u8] {
    for read in [&[0x04u8, 0x52, 0x00, 0x00][..], &[0x04, 0x42, 0x00, 0x00][..]] {
        if let Some(rest) = ds.strip_suffix(read) {
            return rest;
        }
    }
    ds
}

/// One line on the bottom row of the prompt's 24 x 80 screen, from the left edge: the spinner
/// in column 1, then `"System not available - <reason>"`.  The attribute bytes take the cells
/// between: the one in column 2 is the space after the spinner, the reason's the space before
/// its dash.
pub const PH_TEXT: &str = "System not available";
/// The prompt's reason while an IPL runs and has not yet bound the station.
pub const IPL_IN_PROGRESS: &str = "IPL in progress";
/// The longest reason the prompt shows.
const PH_REASON_MAX: usize = 40;
pub const PH_SPIN_ROW: u8 = 24;
pub const PH_SPIN_COL: u8 = 1;
/// The prompt in reverse image, the reason in high intensity, then back to normal.
pub const PH_ATTR: u8 = 0x21;
pub const PH_REASON_ATTR: u8 = 0x22;
pub const PH_NORMAL: u8 = 0x20;
/// cp037 '|' '/' '-' '\\': one arm of a cross turning clockwise.
pub const PH_SPIN_FRAMES: [u8; 4] = [0x4f, 0x61, 0x60, 0xe0];
/// Where a 5250 station no controller has contacted draws its cursor: the upper-right corner.
/// Observed on real stations with no system session, not taken from the functions reference
/// (whose power-on and Clear Unit states put the cursor at row 1, column 2, a different state).
/// Every frame of the prompt ends with an Insert Cursor there: after a Write To Display that
/// leaves the keyboard locked a station moves the cursor to the write's insert-cursor address
/// (SA21-9247-06 2-14), and a TN5250 client does the same.
pub const PH_CURSOR: (u8, u8) = (1, 80);

/// Clear Unit, a Write To Display whose control character leaves the keyboard LOCKED (and no
/// read), then on the bottom row from the left edge the spinner at its first frame, the prompt
/// in reverse image and `" - <reason>"` with the reason in high intensity (no dash when there is
/// no reason), and the cursor in the upper-right corner.  24 x 80, so every 5250 client can
/// show it.
pub fn build_placeholder(reason: &str) -> Vec<u8> {
    let mut ds = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x00];
    ds.extend_from_slice(&sba(PH_SPIN_ROW, PH_SPIN_COL));
    ds.push(PH_SPIN_FRAMES[0]);
    ds.push(PH_ATTR);
    ds.extend(cp037(PH_TEXT));
    if !reason.is_empty() {
        ds.push(PH_REASON_ATTR);
        let short: String = reason.chars().take(PH_REASON_MAX).collect();
        ds.extend(cp037(&format!("- {short}")));
    }
    ds.push(PH_NORMAL);
    ds.extend_from_slice(&ic(PH_CURSOR.0, PH_CURSOR.1));
    ds
}

/// A minimal Write To Display (no Clear Unit, so no flicker) redrawing the prompt's reason in
/// place: from its attribute byte, the column after the prompt's text, padded to the longest a
/// reason can be so a shorter one leaves nothing of the last behind.
pub fn reason_frame(reason: &str) -> Vec<u8> {
    let mut ds = vec![0x04, 0x11, 0x00, 0x00];
    ds.extend_from_slice(&sba(PH_SPIN_ROW, PH_SPIN_COL + 2 + PH_TEXT.len() as u8));
    ds.push(PH_REASON_ATTR);
    let short: String = reason.chars().take(PH_REASON_MAX).collect();
    ds.extend(cp037(&format!("- {short:<PH_REASON_MAX$}")));
    ds.push(PH_NORMAL);
    ds.extend_from_slice(&ic(PH_CURSOR.0, PH_CURSOR.1));
    ds
}

/// A minimal Write To Display (no Clear Unit, so no flicker) redrawing the spinner, the cursor
/// left in the upper-right corner.
pub fn spin_frame(i: u64) -> Vec<u8> {
    let mut ds = vec![0x04, 0x11, 0x00, 0x00];
    ds.extend_from_slice(&sba(PH_SPIN_ROW, PH_SPIN_COL));
    ds.push(PH_SPIN_FRAMES[(i % PH_SPIN_FRAMES.len() as u64) as usize]);
    ds.extend_from_slice(&ic(PH_CURSOR.0, PH_CURSOR.1));
    ds
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::mpsc;

    const STATION: &str = "IBM-3179-2";
    /// A panel of the system's: Clear Unit, a write, "AB", Read MDT Fields.
    const PANEL: &[u8] = &[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc1, 0xc2, 0x04, 0x52, 0x00, 0x00];

    /// A scripted TN5250 client: it answers each TERMINAL-TYPE SEND with the next name of its
    /// list and repeats its last name at the end of it, as RFC 1091 has a client do.
    pub(crate) struct Client {
        stream: TcpStream,
        raw: Arc<Mutex<Vec<u8>>>,
        sends: Arc<AtomicU64>,
        closed: Arc<Mutex<bool>>,
    }

    impl Client {
        pub(crate) fn new(port: u16, names: &[&str], wont: bool) -> Client {
            let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let raw = Arc::new(Mutex::new(Vec::new()));
            let sends = Arc::new(AtomicU64::new(0));
            let closed = Arc::new(Mutex::new(false));
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let (mut reader, r, s, c) = (stream.duplicate().unwrap(), raw.clone(), sends.clone(), closed.clone());
            std::thread::spawn(move || {
                let mut opts = TelnetOptions::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    lock(&r).extend_from_slice(&buf[..n]);
                    for ev in opts.feed(&buf[..n]) {
                        match ev {
                            TelnetEvent::Do(TTYPE) => {
                                let _ = reader.write_all(&[IAC, if wont { WONT } else { WILL }, TTYPE]);
                            }
                            TelnetEvent::Sb(TTYPE, p) if p == [TTYPE_SEND] => {
                                let i = (s.fetch_add(1, Ordering::Relaxed) as usize).min(names.len() - 1);
                                let mut out = vec![IAC, SB, TTYPE, TTYPE_IS];
                                out.extend_from_slice(names[i].as_bytes());
                                out.extend_from_slice(&[IAC, SE]);
                                let _ = reader.write_all(&out);
                            }
                            _ => {}
                        }
                    }
                }
                *lock(&c) = true;
            });
            Client { stream, raw, sends, closed }
        }

        /// The 5250 datastreams the server sent: each record's GDS header dropped.
        pub(crate) fn records(&self) -> Vec<Vec<u8>> {
            self.framed().into_iter().map(|r| r[10..].to_vec()).collect()
        }

        /// The records the server sent, as framed: IAC unescaped, the options dropped.
        pub(crate) fn framed(&self) -> Vec<Vec<u8>> {
            let b = lock(&self.raw).clone();
            let (mut out, mut cur, mut i) = (Vec::new(), Vec::new(), 0);
            while i < b.len() {
                if b[i] != IAC {
                    cur.push(b[i]);
                    i += 1;
                } else if b[i + 1] == IAC {
                    cur.push(0xFF);
                    i += 2;
                } else if b[i + 1] == EOR {
                    out.push(std::mem::take(&mut cur));
                    i += 2;
                } else if b[i + 1] == SB {
                    while !(b[i] == IAC && b[i + 1] == SE) {
                        i += 1;
                    }
                    i += 2;
                } else {
                    i += 3;
                }
            }
            out
        }

        pub(crate) fn send(&mut self, bytes: &[u8]) {
            self.stream.write_all(bytes).unwrap();
        }
    }

    pub(crate) fn wait_for(what: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    struct Seen {
        lines: Arc<Mutex<Vec<String>>>,
        counts: Arc<Mutex<Vec<usize>>>,
        inputs: Arc<Mutex<Vec<Vec<u8>>>>,
        errors: Arc<Mutex<Vec<Rejection>>>,
        keys: Arc<Mutex<Vec<String>>>,
    }

    type Rejection = (Vec<u8>, u64);

    fn link(terminal_type: Option<&str>, query_client: bool) -> (ConsoleLink, Seen) {
        let seen = Seen {
            lines: Arc::new(Mutex::new(Vec::new())),
            counts: Arc::new(Mutex::new(Vec::new())),
            inputs: Arc::new(Mutex::new(Vec::new())),
            errors: Arc::new(Mutex::new(Vec::new())),
            keys: Arc::new(Mutex::new(Vec::new())),
        };
        let (l, c, i, e, k) = (seen.lines.clone(), seen.counts.clone(), seen.inputs.clone(), seen.errors.clone(), seen.keys.clone());
        let handlers = Handlers {
            on_input: Some(Arc::new(move |rec, _len| lock(&i).push(rec.to_vec()))),
            on_key: Some(Arc::new(move |key| lock(&k).push(key.to_string()))),
            on_error: Some(Arc::new(move |sense, step| lock(&e).push((sense.to_vec(), step)))),
            on_clients: Some(Arc::new(move |n, _port| lock(&c).push(n))),
            log: Arc::new(move |line| lock(&l).push(line.to_string())),
        };
        let link = ConsoleLink::new(0, &[IpAddr::from([127, 0, 0, 1])], terminal_type, "console", handlers, query_client).with_timing(0.5, 0.5, 0.05);
        link.start().unwrap();
        (link, seen)
    }

    fn gds(flags: u16, data: &[u8]) -> Vec<u8> {
        let mut body = vec![0x12, 0xa0, 0x00, 0x00, 0x04];
        body.extend_from_slice(&flags.to_be_bytes());
        body.push(0x00);
        body.extend_from_slice(data);
        let mut rec = ((body.len() + 2) as u16).to_be_bytes().to_vec();
        rec.extend(body);
        let mut out = esc(&rec);
        out.extend_from_slice(&[IAC, EOR]);
        out
    }

    /// A record that never ends takes its client off the link, at the longest a record can be;
    /// one that long is taken, and the other clients stay.
    #[test]
    fn a_record_without_an_end_ends_its_client() {
        let (link, seen) = link(Some(STATION), false);
        let mut a = Client::new(link.port(), &[STATION], false);
        let mut b = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| link.clients() == 2));
        let header = [0, 0, 0x12, 0xa0, 0, 0, 4, 0, 0, 3];
        let mut longest = header.to_vec();
        longest.resize(RECORD_MAX, 0x40);
        longest.extend_from_slice(&[IAC, EOR]);
        b.send(&longest);
        assert!(wait_for(|| lock(&seen.inputs).len() == 1), "{:?}", lock(&seen.lines));
        assert_eq!(lock(&seen.inputs)[0].len(), RECORD_MAX - header.len());
        a.send(&vec![0x40; RECORD_MAX + 1]);
        assert!(wait_for(|| link.clients() == 1 && *lock(&a.closed)));
        assert!(!*lock(&b.closed));
        assert!(lock(&seen.lines).iter().any(|l| l.contains("a record longer than 65536 bytes")));
        link.close();
    }

    /// A subnegotiation that runs on is kept to its limit, and what follows its end is read.
    #[test]
    fn a_subnegotiation_without_an_end_is_bounded() {
        let mut opts = TelnetOptions::new();
        opts.feed(&[IAC, SB, TTYPE, TTYPE_IS]);
        for _ in 0..100 {
            assert!(opts.feed(&[b'x'; 4096]).is_empty());
        }
        assert_eq!(opts.sb.len(), SUBNEGOTIATION_MAX);
        let got = opts.feed(&[IAC, SE, IAC, WILL, TTYPE]);
        assert!(matches!(&got[..], [TelnetEvent::Sb(TTYPE, p), TelnetEvent::Will(TTYPE)] if p.len() == SUBNEGOTIATION_MAX - 1), "{got:?}");
    }

    /// So many connections are served at once; one more is closed, and one is served again once
    /// another has gone.
    #[test]
    fn a_connection_past_the_most_is_turned_away_until_one_goes() {
        let (link, seen) = link(None, false);
        let connect = || {
            let c = TcpStream::connect(("127.0.0.1", link.port())).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            // the link speaks first, its options, to a connection it serves
            matches!((&c).read(&mut [0u8; 1]), Ok(1)).then_some(c)
        };
        let mut all: Vec<TcpStream> = (0..CONNECTIONS_MAX).map(|_| connect().expect("a place")).collect();
        assert!(connect().is_none(), "one too many");
        assert!(lock(&seen.lines).iter().any(|l| l.contains("turned away: 64 connections are served at once")));
        all.pop();
        assert!(wait_for(|| connect().is_some()));
        link.close();
    }

    #[test]
    fn the_stations_own_name_is_accepted_and_the_client_gets_the_systems_panels() {
        let (link, seen) = link(Some(STATION), false);
        let c = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "{:?}", lock(&seen.lines));
        assert_eq!(c.sends.load(Ordering::Relaxed), 1);
        assert!(lock(&seen.lines).iter().any(|s| s.starts_with("ConsoleLink: client ") && s.contains(STATION)));
        assert_eq!(link.send_panel(PANEL, Some(7)), "sent");
        assert!(wait_for(|| c.records().contains(&PANEL.to_vec())));
        assert_eq!(link.send_panel(PANEL, Some(8)), "unchanged, no operator input since");
        assert!(!*lock(&c.closed));
        link.close();
        assert!(wait_for(|| *lock(&c.closed)));
    }

    #[test]
    fn another_type_walks_the_list_and_is_refused_with_the_panel() {
        let (link, seen) = link(Some(STATION), false);
        let c = Client::new(link.port(), &["IBM-3477-FC", "IBM-5555-C01"], false);
        let refusal = build_refusal(STATION, "IBM-3477-FC, IBM-5555-C01", "console");
        assert!(wait_for(|| c.records().contains(&refusal)), "{:?}", lock(&seen.lines));
        assert_eq!(c.sends.load(Ordering::Relaxed), 3, "the list walked to its repeated last name");
        assert!(lock(&seen.lines).iter().any(|s| s.starts_with("ConsoleLink: refused ") && s.contains("announced IBM-3477-FC, IBM-5555-C01, the station is IBM-3179-2")));
        assert_eq!(lock(&seen.counts).as_slice(), &[0], "never a client");
        assert_eq!(link.send_panel(PANEL, Some(1)), "no client");
        link.close();
    }

    #[test]
    fn a_client_that_declines_the_option_is_refused() {
        let (link, seen) = link(Some(STATION), false);
        let c = Client::new(link.port(), &[], true);
        let refusal = build_refusal(STATION, "nothing", "console");
        assert!(wait_for(|| c.records().contains(&refusal)), "{:?}", lock(&seen.lines));
        link.close();
    }

    #[test]
    fn the_prompt_shows_until_the_bind_and_at_a_power_off() {
        let (link, seen) = link(Some(STATION), false);
        link.enable_placeholder("starting");
        let c = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| c.records().contains(&build_placeholder("starting"))));
        link.station_unbound(None); // station up, ACTLU: still unbound
        assert!(wait_for(|| c.records().contains(&spin_frame(2))), "the spinner turns");
        let image = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc1];
        link.set_screen_image(&image);
        link.station_bound();
        assert!(wait_for(|| c.records().contains(&image)), "the display's screen, at the BIND");
        assert!(lock(&seen.lines).iter().any(|s| s.contains("System not available retired")));
        let n = c.records().len();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(c.records().len(), n, "the spinner stopped with the prompt");
        // a power-off: no controller serves the station, the prompt names it
        link.station_unbound(Some("powered off"));
        assert!(wait_for(|| c.records().contains(&build_placeholder("powered off"))));
        assert_eq!(link.send_panel(PANEL, Some(3)), "sent");
        assert_eq!(link.unbound_writes(), 1);
        assert!(lock(&seen.lines).iter().any(|s| s.contains("FINDING: the system wrote the display while no LU-LU session is bound (1 so far); the write is shown, over the prompt")));
        link.close();
    }

    /// The prompt shows the last code the front panel was given after its reason, whatever the
    /// reason, redrawn in place as codes are posted; a bound session is left as it is, and the
    /// code it missed is shown when the prompt comes back.
    #[test]
    fn the_prompt_shows_the_last_code_posted() {
        let (link, _seen) = link(Some(STATION), false);
        link.enable_placeholder("starting");
        let c = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| c.records().contains(&build_placeholder("starting"))), "no code yet");
        link.post_src(0xC600_4100);
        assert!(wait_for(|| c.records().contains(&reason_frame("starting  C6004100"))), "the code, in place");
        link.station_unbound(Some(IPL_IN_PROGRESS));
        assert!(wait_for(|| c.records().contains(&build_placeholder("IPL in progress  C6004100"))), "a new reason keeps the code");
        link.post_src(0xC600_4031);
        assert!(wait_for(|| c.records().contains(&reason_frame("IPL in progress  C6004031"))));
        assert_eq!(link.attach_frame().0, Some(build_placeholder("IPL in progress  C6004031")), "and for a client that attaches now");
        link.station_bound();
        let n = c.records().len();
        link.post_src(0xC900_2810);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!c.records()[n..].iter().any(|r| r == &reason_frame("IPL in progress  C9002810")), "a bound station is left as it is");
        link.station_unbound(Some("varied off"));
        assert!(wait_for(|| c.records().contains(&build_placeholder("varied off  C9002810"))), "the code it missed, when the prompt comes back");
        link.close();
    }

    #[test]
    fn records_keys_and_negative_responses_reach_their_handlers() {
        let (link, seen) = link(Some(STATION), false);
        let mut c = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)));
        link.send_panel(PANEL, Some(42));
        assert!(wait_for(|| c.records().contains(&PANEL.to_vec())));
        c.send(&gds(0, &[0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xc1]));
        assert!(wait_for(|| lock(&seen.inputs).len() == 1));
        assert_eq!(lock(&seen.inputs)[0], vec![0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xc1]);
        c.send(&gds(0x0400, &[]));
        assert!(wait_for(|| *lock(&seen.keys) == ["sysreq".to_string()]));
        c.send(&gds(GDS_FLAG_ERR, &[0x10, 0x05, 0x01, 0x00]));
        assert!(wait_for(|| lock(&seen.errors).len() == 1));
        assert_eq!(lock(&seen.errors)[0], (vec![0x10, 0x05, 0x01, 0x00], 42));
        assert!(lock(&seen.lines).iter().any(|s| s == "the client REJECTED the last write (step 42): negative response, sense 10 05 01 00"));
        // a rejection of the link's own frame never reaches the system
        link.set_screen_image(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc2]);
        link.send_panel(&[0x04, 0x12, 0x01], Some(43)); // Restore Screen: the screen image goes
        assert!(wait_for(|| c.records().contains(&vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0xc2])));
        c.send(&gds(GDS_FLAG_ERR, &[0x10, 0x05, 0x01, 0x00]));
        assert!(wait_for(|| lock(&seen.lines).iter().any(|s| s.contains("REJECTED the link's own screen image"))));
        assert_eq!(lock(&seen.errors).len(), 1);
        assert_eq!(lock(&seen.inputs).len(), 1, "never a keystroke");
        link.close();
    }

    #[test]
    fn every_status_screen_is_sent_as_it_comes_without_its_read() {
        let (link, _seen) = link(None, false);
        let c = Client::new(link.port(), &["anything"], false);
        assert!(wait_for(|| link.clients() == 1));
        link.station_bound();
        // two IPL steps a few milliseconds apart, each ending in a read the station cannot answer
        let (a, b) = (vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x10, 0xc1, 0x04, 0x52, 0x00, 0x00], vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x10, 0xc2, 0x04, 0x52, 0x00, 0x00]);
        assert_eq!(link.send_status(&a, Some(1)), "sent");
        assert_eq!(link.send_status(&b, Some(2)), "sent");
        assert!(wait_for(|| c.records().contains(&a[..7].to_vec()) && c.records().contains(&b[..7].to_vec())), "both steps, neither with its read");
        assert!(!c.records().iter().any(|r| r.ends_with(&[0x04, 0x52, 0x00, 0x00])), "no read reaches the client");
        link.close();
    }

    #[test]
    fn a_session_that_ends_while_the_system_runs_clears_the_screen_with_no_prompt() {
        let (link, _seen) = link(None, false);
        let c = Client::new(link.port(), &["anything"], false);
        assert!(wait_for(|| link.clients() == 1));
        link.station_bound();
        let step = vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x10, 0xc1];
        link.set_screen_image(&step);
        link.send_status(&step, Some(1));
        // a manual IPL: VLIC's session ends, the operating system's begins
        link.station_unbound(Some("varied off"));
        link.station_unbound(Some("deactivated"));
        link.station_unbound(Some("station down"));
        assert!(wait_for(|| c.records().contains(&SESSION_END.to_vec())), "the screen cleared, the keyboard locked");
        assert_eq!(c.records().iter().filter(|r| r[..] == SESSION_END[..]).count(), 1, "once");
        let prompt = |c: &Client| c.records().iter().any(|r| r.windows(PH_TEXT.len()).any(|w| w == cp037(PH_TEXT).as_slice()));
        assert!(!prompt(&c), "no prompt");
        // the operating system binds and writes its status line on the blank screen
        link.station_bound();
        let line = vec![0x04, 0x11, 0x00, 0x00, 0x11, 0x18, 0x01, 0xc1];
        link.send_status(&line, Some(2));
        assert!(wait_for(|| c.records().contains(&line)));
        // a power-off: no controller serves the station, the prompt
        link.station_unbound(Some("powered off"));
        assert!(wait_for(|| prompt(&c)), "the prompt");
        link.close();
    }

    #[test]
    fn the_wire_format_round_trips() {
        let rec = vec![0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xff, 0xc1];
        let mut wire = gds(0, &rec);
        assert_eq!(parse_client_record(&wire), rec);
        wire.truncate(wire.len() - 2);
        assert_eq!(parse_client_record(&wire), rec);
        assert_eq!(parse_client_record(b"\x00\x05\x00\x00\x00"), Vec::<u8>::new());
        assert_eq!(wrap_panel(&[0x04, 0x40, 0xff])[..], [0x00, 0x0d, 0x12, 0xa0, 0x00, 0x00, 0x04, 0x00, 0x00, 0x03, 0x04, 0x40, 0xff, 0xff, IAC, EOR]);
        assert_eq!(record_head(&[0x05, 0x07, 0xf1, 0x11, 0x05, 0x07, 0xc1]), "05 07 f1 +4 field byte(s)");
        assert_eq!(no_aid_key(0x4000, &[]), Some("attn"));
        assert_eq!(no_aid_key(0x4000, &[1]), None);
        assert_eq!(client_form(&[0x04, 0x12, 0xaa], Some(&[0x04, 0x40])), (Some(vec![0x04, 0x40]), false, Some("Restore Screen: the client is sent the display's screen, not the display's saved image")));
        assert_eq!(client_form(&[0x04, 0x02], None).0, None);
        assert_eq!(endpoint("::1".parse().unwrap(), 2323), "[::1]:2323");
        let (tx, rx) = mpsc::channel();
        let mut opts = TelnetOptions::new();
        for ev in opts.feed(&[IAC, WILL, TTYPE, IAC, SB, TTYPE, TTYPE_IS, b'a', IAC, IAC, IAC, SE, IAC, EOR]) {
            tx.send(ev).unwrap();
        }
        assert_eq!(rx.try_recv(), Ok(TelnetEvent::Will(TTYPE)));
        assert_eq!(rx.try_recv(), Ok(TelnetEvent::Sb(TTYPE, vec![TTYPE_IS, b'a', 0xff])));
        assert_eq!(rx.try_recv(), Ok(TelnetEvent::Eor));
    }

    // -- the listener's address -----------------------------------------------------------

    fn listen(addresses: &[&str]) -> (Result<(), String>, ConsoleLink, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let l = lines.clone();
        let handlers = Handlers { on_input: None, on_key: None, on_error: None, on_clients: None, log: Arc::new(move |line| lock(&l).push(line.to_string())) };
        let addresses: Vec<IpAddr> = addresses.iter().map(|a| a.parse().unwrap()).collect();
        let link = ConsoleLink::new(0, &addresses, None, "console", handlers, false);
        (link.start(), link, lines)
    }

    #[test]
    fn the_listener_binds_the_declared_address_and_names_it() {
        let (started, link, lines) = listen(&["127.0.0.1"]);
        started.unwrap();
        assert!(lock(&lines).contains(&format!("ConsoleLink: listening on 127.0.0.1:{}", link.port())), "{:?}", lock(&lines));
        assert_eq!(link.addresses(), [IpAddr::from([127, 0, 0, 1])]);
        link.close();
        TcpStream::connect(("127.0.0.1", link.port())).unwrap_err();
        // every interface takes a client on this host too
        let (started, link, lines) = listen(&["0.0.0.0"]);
        started.unwrap();
        assert!(lock(&lines).contains(&format!("ConsoleLink: listening on 0.0.0.0:{}", link.port())));
        TcpStream::connect(("127.0.0.1", link.port())).unwrap();
        link.close();
        // an IPv6 address is bracketed (where this host can bind one)
        let (started, link, lines) = listen(&["::1"]);
        if started.is_ok() {
            assert!(lock(&lines).contains(&format!("ConsoleLink: listening on [::1]:{}", link.port())));
        }
        link.close();
        // several addresses: one port, a client on each (where the host's loopback is the
        // whole of 127/8)
        if solstice_host::net::loopback_net() {
            let (started, link, lines) = listen(&["127.0.0.1", "127.0.0.2"]);
            started.unwrap();
            for a in ["127.0.0.1", "127.0.0.2"] {
                assert!(lock(&lines).contains(&format!("ConsoleLink: listening on {a}:{}", link.port())), "{:?}", lock(&lines));
                TcpStream::connect((a, link.port())).unwrap();
            }
            link.close();
        }
    }

    #[test]
    fn an_address_this_host_does_not_have_is_named() {
        let (started, link, _) = listen(&["192.0.2.1"]); // TEST-NET-1
        let e = started.unwrap_err();
        assert!(e.starts_with("the TN5250 console cannot listen on 192.0.2.1:0: "), "{e}");
        link.close();
        // the second address refused: nothing listens on the first
        let (started, link, _) = listen(&["127.0.0.1", "192.0.2.1"]);
        assert!(started.unwrap_err().starts_with("the TN5250 console cannot listen on 192.0.2.1:"));
        assert_eq!(link.port(), 0);
        link.close();
    }

    // -- what a client says back ------------------------------------------------------------

    const SENSE: [u8; 4] = [0x10, 0x05, 0x01, 0x21];
    const SAVE: [u8; 2] = [0x04, 0x02];
    const IMAGE: [u8; 12] = [0x04, 0x40, 0x04, 0x11, 0x00, 0x18, 0x11, 0x01, 0x01, 0xc9, 0xd4, 0xc7];
    /// A Query Reply as a client sends it: the display's own reply for a 3179-2.
    const QUERY_REPLY: &str = "000088003ad9708006000101000000000000000000000000000000000001f3f1f7f9f24040020000006150000100000000233100000000000000000000";

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len() / 2).map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    /// A client attached and shown a panel the system wrote at `step` (none: no panel).
    fn attached(query_client: bool, step: Option<u64>) -> (ConsoleLink, Seen, Client) {
        let (link, seen) = link(Some(STATION), query_client);
        let c = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "{:?}", lock(&seen.lines));
        if let Some(step) = step {
            link.send_panel(PANEL, Some(step));
            assert!(wait_for(|| c.records().contains(&PANEL.to_vec())));
        }
        (link, seen, c)
    }

    fn said(seen: &Seen, part: &str) -> bool {
        wait_for(|| lock(&seen.lines).iter().any(|s| s.contains(part)))
    }

    #[test]
    fn an_err_record_without_a_sense_code_is_dropped_and_said_so() {
        let (link, seen, mut c) = attached(false, Some(40));
        c.send(&gds(GDS_FLAG_ERR, &[0x10, 0x05]));
        c.send(&gds(0, &[0x05, 0x07, 0xf1]));
        assert!(wait_for(|| lock(&seen.inputs).len() == 1));
        assert_eq!(lock(&seen.inputs)[0], [0x05, 0x07, 0xf1]);
        assert!(lock(&seen.errors).is_empty());
        assert!(said(&seen, "not a four-byte sense code"), "{:?}", lock(&seen.lines));
        link.close();
    }

    #[test]
    fn save_screen_is_not_relayed_and_restore_screen_sends_the_displays_screen() {
        let restore: Vec<u8> = RESTORE_SCREEN.iter().chain(IMAGE.iter()).copied().collect();
        assert_eq!(client_form(&SAVE, Some(&IMAGE)).0, None);
        assert!(client_form(&SAVE, Some(&IMAGE)).1);
        let mut write = PANEL[..PANEL.len() - 4].to_vec();
        write.extend_from_slice(&SAVE_SCREEN);
        assert_eq!(client_form(&write, Some(&IMAGE)).0.as_deref(), Some(&PANEL[..PANEL.len() - 4]), "the rest of the write still goes");
        assert_eq!(client_form(&restore, Some(b"SCREEN")).0.as_deref(), Some(&b"SCREEN"[..]));
        assert!(!client_form(&restore, Some(b"SCREEN")).1);
        assert_eq!(client_form(&restore, None).0.as_deref(), Some(&IMAGE[..]), "the image's own datastream");
        assert_eq!(client_form(PANEL, Some(&IMAGE)), (Some(PANEL.to_vec()), true, None));
        // Read Immediate (2-5): the display answers it; the client is not asked
        assert_eq!(client_form(&READ_IMMEDIATE, Some(&IMAGE)).0, None);
        let mut write = PANEL[..PANEL.len() - 4].to_vec();
        write.extend_from_slice(&READ_IMMEDIATE);
        assert_eq!(client_form(&write, Some(&IMAGE)).0.as_deref(), Some(&PANEL[..PANEL.len() - 4]));

        let (link, seen, mut c) = attached(false, Some(40));
        link.send_panel(&SAVE, Some(41));
        link.set_screen_image(&[0x04, 0x40, 0x04, 0x11, 0x00, 0x18]);
        link.send_panel(&restore, Some(42));
        assert!(wait_for(|| c.records().contains(&vec![0x04, 0x40, 0x04, 0x11, 0x00, 0x18])), "{:?}", c.records());
        let records = c.records();
        assert!(!records.iter().any(|r| r.ends_with(&SAVE_SCREEN)), "no Save Screen reached the client");
        assert!(!records.iter().any(|r| r.starts_with(&RESTORE_SCREEN)), "nor a Restore Screen");
        // a rejection of the Restore's stand-in is the link's, not the system's
        c.send(&gds(GDS_FLAG_ERR, &SENSE));
        assert!(said(&seen, "REJECTED the link's own screen image"), "{:?}", lock(&seen.lines));
        assert!(lock(&seen.errors).is_empty());
        let crossed = lock(&seen.lines).iter().find(|s| s.contains("REJECTED the link's own screen image")).cloned().unwrap();
        assert!(crossed.contains("the last system write this client was sent is step 40's"), "{crossed}");
        link.close();
    }

    #[test]
    fn a_rejection_names_the_write_the_client_was_sent_not_one_it_never_saw() {
        let (link, seen, mut c) = attached(false, Some(40));
        link.send_panel(PANEL, Some(41)); // the same frame, no input since: not re-sent
        link.send_panel(&SAVE, Some(42)); // a Save Screen alone: not relayed
        c.send(&gds(GDS_FLAG_ERR, &SENSE));
        assert!(wait_for(|| !lock(&seen.errors).is_empty()), "{:?}", lock(&seen.lines));
        assert_eq!(lock(&seen.errors).as_slice(), &[(SENSE.to_vec(), 40)]);
        assert!(lock(&seen.inputs).is_empty(), "the sense code is not an aid record");
        link.close();
    }

    #[test]
    fn a_frame_with_no_step_is_the_links_own() {
        // the display's screen sent for a repaint, and the screen image at attach, are not the system's writes
        let (link, seen, mut c) = attached(false, None);
        c.send(&gds(GDS_FLAG_ERR, &SENSE));
        assert!(said(&seen, "FINDING: the client REJECTED the link's own"), "{:?}", lock(&seen.lines));
        link.send_panel(PANEL, None);
        assert!(wait_for(|| c.records().contains(&PANEL.to_vec())));
        c.send(&gds(GDS_FLAG_ERR, &SENSE));
        assert!(wait_for(|| lock(&seen.lines).iter().filter(|s| s.contains("REJECTED the link's own")).count() == 2));
        assert!(lock(&seen.errors).is_empty());
        link.close();
    }

    #[test]
    fn the_links_own_query_is_sent_only_when_asked_for_and_a_reply_is_never_a_keystroke() {
        let reply = unhex(QUERY_REPLY);
        let (link, seen, mut c) = attached(false, Some(40));
        assert!(!c.records().contains(&WSF_QUERY.to_vec()));
        c.send(&gds(0, &reply));
        c.send(&gds(0, &[0x05, 0x07, 0xf1]));
        assert!(wait_for(|| lock(&seen.inputs).len() == 1));
        assert_eq!(lock(&seen.inputs).as_slice(), &[vec![0x05, 0x07, 0xf1]]);
        assert!(said(&seen, "Query Reply (not asked for, not forwarded)"), "{:?}", lock(&seen.lines));
        link.close();

        let (link, seen, mut c) = attached(true, None);
        assert!(wait_for(|| c.records().contains(&WSF_QUERY.to_vec())), "{:?}", c.records());
        c.send(&gds(0, &reply));
        c.send(&gds(0, &[0x05, 0x07, 0xf1]));
        assert!(wait_for(|| lock(&seen.inputs).len() == 1));
        assert_eq!(lock(&seen.inputs).as_slice(), &[vec![0x05, 0x07, 0xf1]], "the reply is not an operator record");
        let described = lock(&seen.lines).iter().find(|s| s.contains("the answer to the link's Query, not forwarded")).cloned();
        let described = described.unwrap_or_default();
        assert!(described.contains("device type '3179'") && described.contains("23 31"), "{:?}", lock(&seen.lines));
        assert!(said(&seen, &hex(&reply)), "logged verbatim");
        // a second reply is logged and dropped too
        c.send(&gds(0, &reply));
        c.send(&gds(0, &[0x05, 0x07, 0xf2]));
        assert!(wait_for(|| lock(&seen.inputs).len() == 2));
        assert_eq!(lock(&seen.inputs)[1], [0x05, 0x07, 0xf2]);
        link.close();
    }

    // -- the terminal type a client announces ---------------------------------------------

    impl Client {
        /// A client that never answers the negotiation: it only keeps what the server sends.
        fn silent(port: u16) -> Client {
            let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let (raw, sends, closed) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(false)));
            let (mut reader, r, c) = (stream.duplicate().unwrap(), raw.clone(), closed.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    lock(&r).extend_from_slice(&buf[..n]);
                }
                *lock(&c) = true;
            });
            Client { stream, raw, sends, closed }
        }
    }

    /// The refused client `c` is shown the refusal naming `announced` and nothing else, stays
    /// connected (the panel stays up), and is never a client.
    fn refused(link: &ConsoleLink, seen: &Seen, c: &Client, announced: &str) {
        let refusal = build_refusal(STATION, announced, "console");
        assert!(wait_for(|| !c.records().is_empty()), "the refusal panel arrives: {:?}", lock(&seen.lines));
        std::thread::sleep(Duration::from_millis(1000)); // longer than the link ever held a refused client before closing it
        assert!(!*lock(&c.closed), "the refused client is not closed: the panel stays up");
        assert_eq!(c.records(), [refusal], "the refusal panel and nothing else");
        assert!(lock(&seen.lines).iter().any(|s| s.starts_with("ConsoleLink: refused ") && s.ends_with(&format!(": announced {announced}, the station is {STATION}"))), "{:?}", lock(&seen.lines));
        assert!(lock(&seen.counts).iter().all(|n| *n == 0), "a refused connection is never a client");
        assert_eq!(link.clients(), 0);
    }

    #[test]
    fn names_compare_without_regard_to_case() {
        let (link, seen) = link(Some(STATION), false);
        let _c = Client::new(link.port(), &["ibm-3179-2"], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "{:?}", lock(&seen.lines));
        link.close();
    }

    #[test]
    fn the_station_second_in_the_clients_list_is_accepted_and_the_walk_stops_there() {
        let (link, seen) = link(Some(STATION), false);
        let c = Client::new(link.port(), &["IBM-3477-FC", STATION, "IBM-5251-11"], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "{:?}", lock(&seen.lines));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(c.sends.load(Ordering::Relaxed), 2, "no third SEND: the client's current type is the station's");
        link.close();
    }

    #[test]
    fn a_client_that_says_nothing_is_refused_when_the_wait_ends_and_another_type_is_held_not_closed() {
        let (link, seen) = link(Some(STATION), false);
        let c = Client::silent(link.port());
        refused(&link, &seen, &c, "nothing");
        link.close();
        let (other, seen) = self::link(Some(STATION), false);
        let c = Client::new(other.port(), &["IBM-3477-FC"], false);
        other.send_panel(PANEL, Some(1)); // the system paints during the refusal
        refused(&other, &seen, &c, "IBM-3477-FC");
        assert_eq!(c.sends.load(Ordering::Relaxed), 2, "the second SEND got the same name back: the end of the list");
        other.close();
    }

    #[test]
    fn every_client_negotiates_for_itself() {
        let (link, seen) = link(Some(STATION), false);
        let good = Client::new(link.port(), &[STATION], false);
        let bad = Client::new(link.port(), &["IBM-3477-FC"], false);
        assert!(wait_for(|| !bad.records().is_empty()), "the refusal panel");
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)));
        assert_eq!(link.send_panel(PANEL, Some(5)), "sent");
        assert!(wait_for(|| good.records().contains(&PANEL.to_vec())));
        assert!(!bad.records().contains(&PANEL.to_vec()));
        link.close();
    }

    #[test]
    fn a_refused_client_that_sends_a_record_is_sent_the_panel_again_and_its_leaving_is_logged() {
        let (link, seen) = link(Some(STATION), false);
        let mut c = Client::new(link.port(), &["IBM-3477-FC"], false);
        assert!(wait_for(|| c.records().len() == 1));
        // Clear: row 1, column 1, AID 0xBD, in the GDS header a client sends; then IAC EOR
        c.send(&[0x00, 0x0d, 0x12, 0xa0, 0x00, 0x00, 0x04, 0x00, 0x00, 0x03, 0x01, 0x01, 0xbd, IAC, EOR]);
        assert!(wait_for(|| c.records().len() == 2), "the panel again");
        assert_eq!(c.records()[1], c.records()[0]);
        assert!(!*lock(&c.closed));
        assert!(lock(&seen.counts).iter().all(|n| *n == 0), "still never a client");
        assert!(lock(&seen.inputs).is_empty(), "nor its record the system's");
        solstice_host::net::end_connection(&c.stream);
        assert!(
            wait_for(|| lock(&seen.lines).iter().any(|s| s.starts_with("ConsoleLink: refused client ") && s.contains(" gone after "))),
            "{:?}",
            lock(&seen.lines)
        );
        link.close();
    }

    #[test]
    fn a_link_that_names_no_station_accepts_every_client_and_says_so() {
        let (link, seen) = link(None, false);
        let _c = Client::new(link.port(), &["VT100"], false);
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "{:?}", lock(&seen.lines));
        assert!(lock(&seen.lines).iter().any(|s| s.contains("no station declared")));
        link.close();
    }

    /// A client that stays connected and stops reading is let go at the first panel its
    /// connection cannot take, within the send's wait: the sender is not held, the other clients
    /// go on receiving, and the link counts it gone.
    #[test]
    fn a_client_that_stops_reading_is_let_go_and_holds_no_one() {
        let (link, seen) = link(Some(STATION), false);
        let good = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| link.clients() == 1), "{:?}", lock(&seen.lines));
        // a client that negotiates by hand and then reads nothing more
        let mut stalled = TcpStream::connect(("127.0.0.1", link.port())).unwrap();
        stalled.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let (mut opts, mut buf) = (TelnetOptions::new(), [0u8; 4096]);
        let end = Instant::now() + Duration::from_secs(5);
        while link.clients() < 2 {
            assert!(Instant::now() < end, "the second client attached: {:?}", lock(&seen.lines));
            let Ok(n) = stalled.read(&mut buf) else { continue };
            for ev in opts.feed(&buf[..n]) {
                match ev {
                    TelnetEvent::Do(TTYPE) => stalled.write_all(&[IAC, WILL, TTYPE]).unwrap(),
                    TelnetEvent::Sb(TTYPE, p) if p == [TTYPE_SEND] => {
                        let mut out = vec![IAC, SB, TTYPE, TTYPE_IS];
                        out.extend_from_slice(STATION.as_bytes());
                        out.extend_from_slice(&[IAC, SE]);
                        stalled.write_all(&out).unwrap();
                    }
                    _ => {}
                }
            }
        }
        // panels, each different from the last, until the stalled client's connection is full:
        // the send that finds it so waits SEND_WAIT, once, and no send after it waits at all
        let mut panel = vec![0x40u8; 0x7000];
        let (mut sent, mut longest) = (0u32, Duration::ZERO);
        let began = Instant::now();
        while link.clients() == 2 {
            assert!(sent < 4000, "the stalled client was let go: {:?}", lock(&seen.lines).last());
            panel[..4].copy_from_slice(&sent.to_be_bytes());
            let t = Instant::now();
            assert_eq!(link.send_panel(&panel, None), "sent", "the reading client is still sent to");
            longest = longest.max(t.elapsed());
            sent += 1;
        }
        assert!(longest >= SEND_WAIT, "one send waited for the stalled client: {longest:?}");
        assert!(longest < SEND_WAIT * 4, "and no longer than the wait: {longest:?}");
        assert!(began.elapsed() < SEND_WAIT * 8, "one wait in all, not one a panel: {:?} for {sent} panels", began.elapsed());
        assert!(lock(&seen.lines).iter().any(|l| l.contains("send err") && l.contains("client let go")), "{:?}", lock(&seen.lines));
        assert!(wait_for(|| lock(&seen.counts).last() == Some(&1)), "its leaving is told: {:?}", lock(&seen.counts));
        assert!(wait_for(|| lock(&seen.lines).iter().any(|l| l == "ConsoleLink: client gone, 1 attached")), "{:?}", lock(&seen.lines));
        // the reading client was sent every panel, and is sent the next
        assert_eq!(link.send_panel(PANEL, None), "sent");
        assert!(wait_for(|| good.records().last().map(Vec::as_slice) == Some(PANEL)), "the reading client goes on");
        assert_eq!(good.records().len(), sent as usize + 1, "every panel reached the reading client");
        drop(stalled);
        link.close();
    }

    // -- the native protocol ----------------------------------------------------------------

    /// A client announcing the native type is served the machine's records, not 5250: the
    /// image at attach, then each record as sent, IAC doubled; its records go to the native
    /// handler.  A TN5250 client of the station's type on the same port is served 5250 as
    /// before and is sent none of them; a client of any other type is refused, told both names.
    #[test]
    fn a_client_announcing_the_native_type_is_served_the_native_records() {
        let (link, seen) = link(Some(STATION), false);
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let g = got.clone();
        link.serve_native("S38-CONSOLE", Arc::new(move |rec: &[u8]| lock(&g).push(rec.to_vec())));
        assert_eq!(link.send_native(&[], vec![0x00, 0x01, 0xFF]), 0, "no native client yet");
        let mut native = Client::new(link.port(), &["IBM-3477-FC", "s38-console"], false);
        assert!(wait_for(|| link.native_clients() == 1), "{:?}", lock(&seen.lines));
        assert!(wait_for(|| native.framed() == [vec![0x00, 0x01, 0xFF]]), "the image at attach, its X'FF' as one byte: {:?}", native.framed());
        assert_eq!(lock(&seen.counts).last(), Some(&1), "a native client is a client of the link");
        let tn5250 = Client::new(link.port(), &[STATION], false);
        assert!(wait_for(|| link.clients() == 2), "{:?}", lock(&seen.lines));
        assert_eq!(link.send_native(&[vec![0x01, 0x04, 0x00], vec![0x12, 0x00, 0x30]], vec![0x00, 0x02]), 1);
        assert!(wait_for(|| native.framed().len() == 3));
        assert_eq!(native.framed()[1..], [vec![0x01, 0x04, 0x00], vec![0x12, 0x00, 0x30]]);
        native.send(&[0x12, 0xF1, 0x00, 0x0C, 0x11, 0x00, 0x0A, 0xFF, 0xFF, 0xC1, IAC, EOR]);
        assert!(wait_for(|| lock(&got).len() == 1));
        assert_eq!(lock(&got)[0], [0x12, 0xF1, 0x00, 0x0C, 0x11, 0x00, 0x0A, 0xFF, 0xC1], "IAC IAC is one X'FF'");
        assert!(lock(&seen.inputs).is_empty(), "a native record is not a 5250 input");
        assert!(tn5250.records().iter().all(|r| r.first() != Some(&0x01) || r.len() != 3), "the TN5250 client is sent no native record");
        let late = Client::new(link.port(), &["S38-CONSOLE"], false);
        assert!(wait_for(|| late.framed() == [vec![0x00, 0x02]]), "a later client is sent the newest image: {:?}", late.framed());
        let other = Client::new(link.port(), &["IBM-3477-FC"], false);
        let refusal = build_refusal_or(STATION, "IBM-3477-FC", "console", Some("S38-CONSOLE"));
        assert!(wait_for(|| other.records() == [refusal.clone()]), "{:?}", other.records());
        solstice_host::net::end_connection(&native.stream);
        assert!(wait_for(|| link.native_clients() == 1), "a native client's leaving");
        link.close();
    }
}
