//! The host's side of an FTP soak: a binary file sent and fetched over a machine's LAN port, in
//! both directions and with the guest in both roles, each copy compared byte for byte with the
//! host's own.
//!
//! * [`rounds`]: the guest serves.  The host puts the file to a guest file and gets it back,
//!   round after round for a set time.
//! * [`Server`]: the guest calls.  A small FTP server on the host's address for the guest's own
//!   FTP client, which gets the file (`big.bin`) and puts its copies (`up.bin`, `down.bin`).
//!   Its reply texts carry `SOAK-` marks, so they are told apart in the guest's own record.
//! * [`TcpCounters`]: the host's TCP counters before and after, where the host has them
//!   (Linux's `/proc/net`): in a network namespace of its own they count this soak alone.
//!
//! The standard library alone: both ends speak just the FTP a binary transfer needs.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solstice_host::fs::Duplicate;

/// A gap in a transfer's data this long is a pause worth counting.
pub const PAUSE: Duration = Duration::from_secs(2);
/// The file the server sends, and the two it expects back.
pub const SERVED: &str = "big.bin";
pub const EXPECTED: [&str; 2] = ["up.bin", "down.bin"];

/// Which end is the FTP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The guest's FTP server, the host its client.
    GuestServes,
    /// The guest's FTP client, the host its server.
    GuestCalls,
}

/// Which way the file's bytes go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    ToGuest,
    FromGuest,
}

/// A copy against the host's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Same,
    /// Not the host's bytes: how many came.
    Differs { got: usize },
    /// Sent, and so not compared here: the guest's copy is judged when it comes back.
    Sent,
}

/// One transfer, as the host saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub role: Role,
    pub direction: Direction,
    pub name: String,
    pub bytes: usize,
    pub time: Duration,
    /// Gaps of [`PAUSE`] or more in the data, and the longest gap.
    pub pauses: u32,
    pub longest_gap: Duration,
    pub verdict: Verdict,
}

impl Transfer {
    pub fn kb_per_second(&self) -> f64 {
        self.bytes as f64 / 1024.0 / self.time.as_secs_f64().max(0.001)
    }
}

impl fmt::Display for Transfer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let who = match (self.role, self.direction) {
            (Role::GuestServes, Direction::ToGuest) => "the host puts",
            (Role::GuestServes, Direction::FromGuest) => "the host gets",
            (Role::GuestCalls, Direction::ToGuest) => "the guest gets",
            (Role::GuestCalls, Direction::FromGuest) => "the guest puts",
        };
        let verdict = match self.verdict {
            Verdict::Same => "the same".to_string(),
            Verdict::Differs { got } => format!("DIFFERENT ({got} bytes came)"),
            Verdict::Sent => "sent".to_string(),
        };
        write!(f, "{who} {}: {} bytes, {:.1} KB/s, {verdict}", self.name, self.bytes, self.kb_per_second())?;
        if self.pauses > 0 {
            write!(f, ", {} pause(s), the longest {:.1} s", self.pauses, self.longest_gap.as_secs_f64())?;
        }
        Ok(())
    }
}

/// Gaps between a transfer's pieces.
struct Gaps {
    last: Instant,
    pauses: u32,
    longest: Duration,
}

impl Gaps {
    fn new() -> Gaps {
        Gaps { last: Instant::now(), pauses: 0, longest: Duration::ZERO }
    }
    fn piece(&mut self) {
        let gap = self.last.elapsed();
        self.last = Instant::now();
        self.longest = self.longest.max(gap);
        if gap >= PAUSE {
            self.pauses += 1;
        }
    }
}

/// Send `data` in pieces, timing the gaps a slow receiver makes.
fn send(mut to: TcpStream, data: &[u8]) -> io::Result<Gaps> {
    let mut gaps = Gaps::new();
    for piece in data.chunks(8192) {
        to.write_all(piece)?;
        gaps.piece();
    }
    solstice_host::net::end_writing(&to)?;
    Ok(gaps)
}

/// Receive to the end, timing the gaps.
fn receive(mut from: TcpStream) -> io::Result<(Vec<u8>, Gaps)> {
    let mut gaps = Gaps::new();
    let mut all = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok((all, gaps));
        }
        all.extend_from_slice(&buf[..n]);
        gaps.piece();
    }
}

fn compare(got: &[u8], payload: &[u8]) -> Verdict {
    if got == payload {
        Verdict::Same
    } else {
        Verdict::Differs { got: got.len() }
    }
}

fn other(text: String) -> io::Error {
    io::Error::new(io::ErrorKind::Other, text)
}

/// An FTP control connection from the host: just what a binary put and get need.
pub struct Client {
    reader: BufReader<TcpStream>,
    control: TcpStream,
    guest: Ipv4Addr,
}

impl Client {
    /// Connect and log in; the server's greeting and its answer to the login.
    pub fn login(guest: Ipv4Addr, user: &str, password: &str) -> io::Result<(Client, String)> {
        let control = solstice_host::net::connect(&SocketAddrV4::new(guest, 21).into(), Duration::from_secs(30))?;
        control.set_read_timeout(Some(Duration::from_secs(600)))?;
        let mut c = Client { reader: BufReader::new(control.duplicate()?), control, guest };
        let greeting = c.reply(&[220])?;
        if c.command(&format!("USER {user}"), &[230, 331])?.starts_with("331") {
            c.command(&format!("PASS {password}"), &[230])?;
        }
        Ok((c, greeting))
    }

    /// One reply, its continuation lines joined; an error unless its code is one expected.
    fn reply(&mut self, expected: &[u16]) -> io::Result<String> {
        let mut text = String::new();
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(other(format!("the server closed the connection (so far: {text:?})")));
            }
            let line = line.trim_end();
            text.push_str(line);
            // `123 text` ends a reply; `123-text` and unnumbered lines continue it.
            let b = line.as_bytes();
            if b.len() >= 4 && b[..3].iter().all(u8::is_ascii_digit) && b[3] == b' ' {
                let code: u16 = line[..3].parse().unwrap_or(0);
                return if expected.contains(&code) { Ok(text) } else { Err(other(format!("the server answered {text:?}"))) };
            }
            text.push_str(" | ");
        }
    }

    fn command(&mut self, line: &str, expected: &[u16]) -> io::Result<String> {
        self.control.write_all(format!("{line}\r\n").as_bytes())?;
        self.reply(expected)
    }

    /// A passive data connection.
    fn data(&mut self) -> io::Result<TcpStream> {
        let answer = self.command("PASV", &[227])?;
        let numbers: Vec<u16> = answer.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
        // The code, then h1,h2,h3,h4,p1,p2: the last two are the port.
        let [.., p1, p2] = numbers[..] else { return Err(other(format!("no port in {answer:?}"))) };
        let stream = solstice_host::net::connect(&SocketAddrV4::new(self.guest, p1 << 8 | p2).into(), Duration::from_secs(60))?;
        stream.set_read_timeout(Some(Duration::from_secs(600)))?;
        stream.set_write_timeout(Some(Duration::from_secs(600)))?;
        Ok(stream)
    }

    /// Put `data` as `name`, as text (`TYPE A`) or binary.
    pub fn put(&mut self, name: &str, data: &[u8], text: bool) -> io::Result<Transfer> {
        self.command(if text { "TYPE A" } else { "TYPE I" }, &[200])?;
        let stream = self.data()?;
        self.command(&format!("STOR {name}"), &[125, 150])?;
        let began = Instant::now();
        let gaps = send(stream, data)?;
        self.reply(&[226, 250])?;
        Ok(Transfer { role: Role::GuestServes, direction: Direction::ToGuest, name: name.into(), bytes: data.len(), time: began.elapsed(), pauses: gaps.pauses, longest_gap: gaps.longest, verdict: Verdict::Sent })
    }

    /// Get `name` in binary and compare it with `payload`.
    pub fn get(&mut self, name: &str, payload: &[u8]) -> io::Result<Transfer> {
        self.command("TYPE I", &[200])?;
        let stream = self.data()?;
        self.command(&format!("RETR {name}"), &[125, 150])?;
        let began = Instant::now();
        let (got, gaps) = receive(stream)?;
        self.reply(&[226, 250])?;
        Ok(Transfer { role: Role::GuestServes, direction: Direction::FromGuest, name: name.into(), bytes: got.len(), time: began.elapsed(), pauses: gaps.pauses, longest_gap: gaps.longest, verdict: compare(&got, payload) })
    }

    pub fn quit(mut self) -> io::Result<String> {
        self.command("QUIT", &[221])
    }
}

/// What the host's rounds against the guest's server came to.
#[derive(Debug, Default)]
pub struct Rounds {
    pub transfers: Vec<Transfer>,
    pub errors: Vec<String>,
}

/// What the rounds are run with.
pub struct RoundsPlan<'a> {
    pub guest: Ipv4Addr,
    pub user: &'a str,
    pub password: &'a str,
    /// The guest's file the payload goes to and comes back from.
    pub file: &'a str,
    /// A text file put once before the first round: its guest name and its lines.
    pub script: Option<(&'a str, &'a [u8])>,
    pub time: Duration,
}

/// Put and get the payload round after round for the plan's time, logging each transfer.
/// Five errors end it.
pub fn rounds(plan: &RoundsPlan, payload: &[u8], log: &mut dyn FnMut(&str)) -> Rounds {
    let mut out = Rounds::default();
    let end = Instant::now() + plan.time;
    let mut client: Option<Client> = None;
    let mut script = plan.script;
    while Instant::now() < end && out.errors.len() < 5 {
        let round = (|| -> io::Result<[Transfer; 2]> {
            if client.is_none() {
                let (c, greeting) = Client::login(plan.guest, plan.user, plan.password)?;
                log(&format!("client: {greeting}"));
                client = Some(c);
            }
            let c = client.as_mut().expect("logged in above");
            if let Some((name, lines)) = script {
                c.put(name, lines, true)?;
                log(&format!("client: the guest's subcommands are in {name}"));
                script = None;
            }
            Ok([c.put(plan.file, payload, false)?, c.get(plan.file, payload)?])
        })();
        match round {
            Ok(pair) => {
                for t in pair {
                    log(&format!("client: {t}"));
                    out.transfers.push(t);
                }
            }
            Err(e) => {
                out.errors.push(format!("round {}: {e}", out.transfers.len() / 2 + 1));
                log(&format!("client: {}", out.errors[out.errors.len() - 1]));
                client = None;
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
    if let Some(c) = client {
        match c.quit() {
            Ok(bye) => log(&format!("client: {bye}")),
            Err(e) => log(&format!("client: the guest's server did not take QUIT: {e}")),
        }
    }
    out
}

/// What the guest's client did at the host's server.
#[derive(Debug, Default)]
pub struct Served {
    pub transfers: Vec<Transfer>,
    /// The guest's client said QUIT.
    pub done: bool,
    pub errors: Vec<String>,
}

/// The FTP server the guest's client talks to: one session at a time, any user and password,
/// one file to send and whatever is put kept by name.
pub struct Server {
    listener: TcpListener,
    host: Ipv4Addr,
    payload: Arc<Vec<u8>>,
    pub state: Arc<Mutex<Served>>,
}

impl Server {
    pub fn bind(host: Ipv4Addr, payload: Arc<Vec<u8>>) -> io::Result<Server> {
        Ok(Server { listener: TcpListener::bind(SocketAddrV4::new(host, 21))?, host, payload, state: Default::default() })
    }

    /// Serve sessions for ever, logging each line both ways.
    pub fn run(self, mut log: impl FnMut(&str)) {
        for control in self.listener.incoming() {
            let result = control.and_then(|c| self.session(c, &mut log));
            if let Err(e) = result {
                log(&format!("server: the session ended on an error: {e}"));
                self.state.lock().expect("the soak's state").errors.push(format!("the server's session: {e}"));
            }
        }
    }

    fn session(&self, mut control: TcpStream, log: &mut dyn FnMut(&str)) -> io::Result<()> {
        log(&format!("server: the guest's client connected from {}", control.peer_addr()?));
        let lines = BufReader::new(control.duplicate()?).lines();
        let mut reply = |text: &str, log: &mut dyn FnMut(&str)| -> io::Result<()> {
            log(&format!("server: > {text}"));
            control.write_all(format!("{text}\r\n").as_bytes())
        };
        reply("220 SOAK-READY", log)?;
        // Where the data goes: the guest's port (`PORT`), or ours it connects to (`PASV`).
        let mut active: Option<SocketAddrV4> = None;
        let mut passive: Option<TcpListener> = None;
        for line in lines {
            let line = line?;
            let (verb, arg) = line.split_once(' ').unwrap_or((&line, ""));
            let verb = verb.to_ascii_uppercase();
            log(&format!("server: < {}", if verb == "PASS" { "PASS ****" } else { &line }));
            match verb.as_str() {
                "USER" => reply("331 SOAK-PASSWORD", log)?,
                "PASS" => reply("230 SOAK-IN", log)?,
                "SYST" => reply("215 UNIX Type: L8", log)?,
                "TYPE" => reply(&format!("200 SOAK-TYPE-{}", arg.to_ascii_uppercase().chars().next().unwrap_or('?')), log)?,
                "MODE" | "STRU" | "NOOP" => reply("200 SOAK-OK", log)?,
                "PWD" => reply("257 \"/\" SOAK-DIR", log)?,
                "CWD" => reply("250 SOAK-OK", log)?,
                "PORT" => {
                    let n: Vec<u8> = arg.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    match n[..] {
                        [a, b, c, d, p1, p2] => {
                            active = Some(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), u16::from(p1) << 8 | u16::from(p2)));
                            passive = None;
                            reply("200 SOAK-PORT", log)?;
                        }
                        _ => reply("501 SOAK-BAD-PORT", log)?,
                    }
                }
                "PASV" => {
                    let l = TcpListener::bind(SocketAddrV4::new(self.host, 0))?;
                    let port = l.local_addr()?.port();
                    let [a, b, c, d] = self.host.octets();
                    passive = Some(l);
                    reply(&format!("227 SOAK-PASSIVE ({a},{b},{c},{d},{},{})", port >> 8, port & 255), log)?;
                }
                "RETR" | "STOR" => {
                    let name = arg.trim().rsplit('/').next().unwrap_or("").to_string();
                    if verb == "RETR" && name != SERVED {
                        reply("550 SOAK-NO-SUCH-FILE", log)?;
                        continue;
                    }
                    reply("150 SOAK-DATA", log)?;
                    let began = Instant::now();
                    let data = match (passive.take(), active) {
                        (Some(l), _) => l.accept().map(|(s, _)| s),
                        (None, Some(to)) => solstice_host::net::connect(&to.into(), Duration::from_secs(60)),
                        (None, None) => Err(other("neither PORT nor PASV came first".into())),
                    };
                    let done = data.and_then(|s| {
                        s.set_read_timeout(Some(Duration::from_secs(600)))?;
                        s.set_write_timeout(Some(Duration::from_secs(600)))?;
                        if verb == "RETR" {
                            let gaps = send(s, &self.payload)?;
                            Ok((Direction::ToGuest, self.payload.len(), gaps, Verdict::Sent))
                        } else {
                            let (got, gaps) = receive(s)?;
                            Ok((Direction::FromGuest, got.len(), gaps, compare(&got, &self.payload)))
                        }
                    });
                    match done {
                        Ok((direction, bytes, gaps, verdict)) => {
                            let t = Transfer { role: Role::GuestCalls, direction, name: name.clone(), bytes, time: began.elapsed(), pauses: gaps.pauses, longest_gap: gaps.longest, verdict };
                            log(&format!("server: {t}"));
                            self.state.lock().expect("the soak's state").transfers.push(t);
                            reply(&format!("226 SOAK-{} {name}", if verb == "RETR" { "SENT" } else { "STORED" }), log)?;
                        }
                        Err(e) => {
                            log(&format!("server: the data connection failed: {e}"));
                            self.state.lock().expect("the soak's state").errors.push(format!("{verb} {name}: {e}"));
                            reply("426 SOAK-DATA-FAILED", log)?;
                        }
                    }
                }
                "QUIT" => {
                    // Marked before the reply: a client that has read the 221 finds it set.
                    self.state.lock().expect("the soak's state").done = true;
                    reply("221 SOAK-BYE", log)?;
                    return Ok(());
                }
                _ => reply("502 SOAK-NOT-HERE", log)?,
            }
        }
        log("server: the guest closed the session");
        Ok(())
    }
}

/// The host's TCP counters (Linux: `/proc/net/snmp` and `/proc/net/netstat`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcpCounters {
    pub segments_in: u64,
    pub segments_out: u64,
    /// Segments the host sent again.
    pub sent_again: u64,
    /// Segments that came for data the host already had: the guest's sent again.
    pub came_again: u64,
    /// The host's retransmission timers that ran out.
    pub timeouts: u64,
}

impl TcpCounters {
    /// The counters now, or `None` where the host does not give them.
    pub fn read() -> Option<TcpCounters> {
        let (snmp, netstat) = solstice_host::sysinfo::tcp_tables()?;
        Some(TcpCounters {
            segments_in: counter(&snmp, "Tcp:", "InSegs")?,
            segments_out: counter(&snmp, "Tcp:", "OutSegs")?,
            sent_again: counter(&snmp, "Tcp:", "RetransSegs")?,
            came_again: counter(&netstat, "TcpExt:", "DelayedACKLost").unwrap_or(0),
            timeouts: counter(&netstat, "TcpExt:", "TCPTimeouts").unwrap_or(0),
        })
    }

    /// What was counted since `earlier`.
    pub fn since(self, earlier: TcpCounters) -> TcpCounters {
        TcpCounters {
            segments_in: self.segments_in - earlier.segments_in,
            segments_out: self.segments_out - earlier.segments_out,
            sent_again: self.sent_again - earlier.sent_again,
            came_again: self.came_again - earlier.came_again,
            timeouts: self.timeouts - earlier.timeouts,
        }
    }
}

/// A named counter of a `/proc/net` table: a line of names and a line of values, both
/// beginning with the table's name.
fn counter(text: &str, table: &str, name: &str) -> Option<u64> {
    let mut lines = text.lines().filter(|l| l.starts_with(table));
    while let (Some(names), Some(values)) = (lines.next(), lines.next()) {
        if let Some(at) = names.split_whitespace().position(|n| n == name) {
            return values.split_whitespace().nth(at)?.parse().ok();
        }
    }
    None
}

/// What must hold for the soak to pass, as the problems found (none: it passed).
pub fn problems(rounds: &Rounds, served: &Served) -> Vec<String> {
    let mut out: Vec<String> = rounds.errors.iter().chain(&served.errors).cloned().collect();
    let came_back = |t: &&Transfer| t.direction == Direction::FromGuest;
    if rounds.transfers.iter().filter(came_back).count() == 0 {
        out.push("no round of the host's put and get completed".into());
    }
    for t in rounds.transfers.iter().chain(&served.transfers).filter(|t| matches!(t.verdict, Verdict::Differs { .. })) {
        out.push(t.to_string());
    }
    if !served.done {
        out.push("the guest's FTP client never said QUIT".into());
    }
    if !served.transfers.iter().any(|t| t.direction == Direction::ToGuest) {
        out.push(format!("the guest never got {SERVED}"));
    }
    for name in EXPECTED {
        if !served.transfers.iter().any(|t| t.direction == Direction::FromGuest && t.name == name) {
            out.push(format!("the guest never put {name}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

    #[test]
    fn a_proc_table_gives_its_named_counter() {
        let snmp = "Ip: Forwarding DefaultTTL\nIp: 1 64\nTcp: RtoAlgorithm InSegs OutSegs RetransSegs\nTcp: 1 300 200 7\n";
        assert_eq!(counter(snmp, "Tcp:", "RetransSegs"), Some(7));
        assert_eq!(counter(snmp, "Tcp:", "InSegs"), Some(300));
        assert_eq!(counter(snmp, "Tcp:", "Nothing"), None);
        assert_eq!(counter(snmp, "TcpExt:", "InSegs"), None);
    }

    #[test]
    fn counters_are_taken_as_a_difference() {
        let a = TcpCounters { segments_in: 10, segments_out: 20, sent_again: 1, came_again: 2, timeouts: 0 };
        let b = TcpCounters { segments_in: 110, segments_out: 70, sent_again: 4, came_again: 2, timeouts: 1 };
        assert_eq!(b.since(a), TcpCounters { segments_in: 100, segments_out: 50, sent_again: 3, came_again: 0, timeouts: 1 });
    }

    #[test]
    fn a_transfer_says_who_what_and_how_it_compared() {
        let t = Transfer { role: Role::GuestCalls, direction: Direction::FromGuest, name: "up.bin".into(), bytes: 2048, time: Duration::from_secs(2), pauses: 1, longest_gap: Duration::from_millis(2500), verdict: Verdict::Differs { got: 2048 } };
        assert_eq!(t.to_string(), "the guest puts up.bin: 2048 bytes, 1.0 KB/s, DIFFERENT (2048 bytes came), 1 pause(s), the longest 2.5 s");
    }

    #[test]
    fn a_soak_with_nothing_done_names_every_missing_part() {
        let p = problems(&Rounds::default(), &Served::default());
        assert_eq!(p.len(), 5, "{p:?}");
        assert!(p[0].contains("no round") && p[1].contains("QUIT") && p[2].contains("big.bin") && p[4].contains("down.bin"));
    }

    /// The data connection of a session's `PORT` or `PASV`, from the client's side.
    fn passive(control: &mut TcpStream, reader: &mut BufReader<TcpStream>) -> TcpStream {
        control.write_all(b"PASV\r\n").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let n: Vec<u16> = line.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect();
        TcpStream::connect((LOCAL, n[n.len() - 2] << 8 | n[n.len() - 1])).unwrap()
    }

    /// The server against a client written here: get the file, put it back twice (once
    /// altered), quit.  On a port of the test's own, since 21 is not an ordinary user's.
    #[test]
    fn the_server_sends_its_file_and_judges_what_is_put() {
        let payload = Arc::new((0..50_000u32).map(|n| (n * 7) as u8).collect::<Vec<u8>>());
        let listener = TcpListener::bind((LOCAL, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Server { listener, host: LOCAL, payload: payload.clone(), state: Default::default() };
        let state = server.state.clone();
        std::thread::spawn(move || server.run(|_| {}));

        let mut control = TcpStream::connect((LOCAL, port)).unwrap();
        let mut reader = BufReader::new(control.duplicate().unwrap());
        let line = |reader: &mut BufReader<TcpStream>| {
            let mut l = String::new();
            reader.read_line(&mut l).unwrap();
            l.trim_end().to_string()
        };
        assert_eq!(line(&mut reader), "220 SOAK-READY");
        control.write_all(b"USER soak\r\n").unwrap();
        assert_eq!(line(&mut reader), "331 SOAK-PASSWORD");
        control.write_all(b"PASS soak\r\n").unwrap();
        assert_eq!(line(&mut reader), "230 SOAK-IN");

        let data = passive(&mut control, &mut reader);
        control.write_all(b"RETR big.bin\r\n").unwrap();
        assert_eq!(line(&mut reader), "150 SOAK-DATA");
        let (got, _) = receive(data).unwrap();
        assert_eq!(got, *payload);
        assert_eq!(line(&mut reader), "226 SOAK-SENT big.bin");

        for (name, bytes) in [("up.bin", payload.to_vec()), ("down.bin", payload[1..].to_vec())] {
            let data = passive(&mut control, &mut reader);
            control.write_all(format!("STOR dir/{name}\r\n").as_bytes()).unwrap();
            assert_eq!(line(&mut reader), "150 SOAK-DATA");
            send(data, &bytes).unwrap();
            assert_eq!(line(&mut reader), format!("226 SOAK-STORED {name}"));
        }
        control.write_all(b"QUIT\r\n").unwrap();
        assert_eq!(line(&mut reader), "221 SOAK-BYE");

        let served = state.lock().unwrap();
        assert!(served.done);
        let verdicts: Vec<Verdict> = served.transfers.iter().map(|t| t.verdict).collect();
        assert_eq!(verdicts, [Verdict::Sent, Verdict::Same, Verdict::Differs { got: payload.len() - 1 }]);
        let p = problems(&Rounds::default(), &served);
        assert!(p.iter().any(|x| x.contains("down.bin") && x.contains("DIFFERENT")), "{p:?}");
    }
}
