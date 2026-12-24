//! The summary of every line: each converter posts its station's state once a second
//! ([`Summary`]) on a board all lines share, and the board is shown three ways, as a `[summary]`
//! table asks:
//!
//! ```toml
//! [summary]
//! file = "meridian.status"     # optional: a short block each station, written once a second
//! json = "meridian.json"       # optional: the same as JSON
//! http = "127.0.0.1:8065"      # optional: a page (and /status.json) served there
//! ```
//!
//! The stations of a multipoint line (lines naming the same `machine`) are shown together, in
//! station order.  Each line's own `status` screen, the whole of it, stays as it is.
//!
//! The page shows the machines' network names and their traffic: serve it on a loopback address
//! unless the network it is on is the operator's own.

use solstice_formats::json::{Object, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Where the summary goes: the `[summary]` table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SummaryConfig {
    pub file: Option<String>,
    pub json: Option<String>,
    pub http: Option<SocketAddr>,
}

/// One line's state, as its converter last posted it.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// The line's name, and the machine line it is a station of.
    pub name: String,
    pub machine: String,
    /// The station address the machine polls.
    pub station: u8,
    /// Where its link goes: the route's name, or the far station's address.
    pub partner: String,
    /// The LAN side's logical link: up since, held down from the panel, or down.
    pub link: Link,
    /// The machine side: in normal response mode, or not.
    pub nrm: bool,
    pub polls_per_s: u64,
    pub last_xid: Option<SystemTime>,
    pub last_snrm: Option<SystemTime>,
    /// I-frames and their bytes, from the machine and to it.
    pub from_machine: (u64, u64),
    pub to_machine: (u64, u64),
    /// Bytes a second each way, the last minute's seconds (the last the latest).
    pub rate_from_machine: Vec<u64>,
    pub rate_to_machine: Vec<u64>,
    /// The error counters not zero: their name (`SDLC REJ`, `LLC2 DM`, ...), received and sent.
    pub errors: Vec<(String, u64, u64)>,
    /// The latest I-frame-to-acknowledgement time on the machine's line, and BIND to its
    /// response, in milliseconds.
    pub ack_ms: Option<f64>,
    pub bind_ms: Option<f64>,
    /// The latest events, newest first.
    pub events: Vec<(SystemTime, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Up(SystemTime),
    Held,
    Down,
}

/// The board the lines post on: one place each.
#[derive(Clone)]
pub struct Board {
    places: Arc<Mutex<Vec<Option<Summary>>>>,
}

/// One line's place on the board.
pub struct Place {
    board: Board,
    index: usize,
}

impl Board {
    pub fn new(lines: usize) -> Board {
        Board {
            places: Arc::new(Mutex::new(vec![None; lines])),
        }
    }

    pub fn place(&self, index: usize) -> Place {
        Place {
            board: self.clone(),
            index,
        }
    }

    /// What has been posted, in the order shown: by machine line (as first configured), then
    /// station address.
    pub fn snapshot(&self) -> Vec<Summary> {
        let places = self.places.lock().unwrap_or_else(|p| p.into_inner());
        ordered(places.iter().flatten().cloned().collect())
    }
}

impl Place {
    pub fn post(&self, summary: Summary) {
        let mut places = self.board.places.lock().unwrap_or_else(|p| p.into_inner());
        places[self.index] = Some(summary);
    }
}

fn ordered(list: Vec<Summary>) -> Vec<Summary> {
    let mut machines: Vec<String> = Vec::new();
    for s in &list {
        if !machines.contains(&s.machine) {
            machines.push(s.machine.clone());
        }
    }
    let mut out = list;
    out.sort_by_key(|s| {
        (
            machines.iter().position(|m| *m == s.machine).unwrap_or(0),
            s.station,
        )
    });
    out
}

/// A time as the host's clock shows it, `offset` seconds from UTC.
fn clock(t: SystemTime, offset: i64) -> String {
    let s = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        + offset;
    let s = s.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bytes(b: u64) -> String {
    if b >= 10_240 {
        format!("{} KB", b / 1024)
    } else {
        format!("{b} B")
    }
}

impl Summary {
    fn link_text(&self, offset: i64) -> String {
        match self.link {
            Link::Up(t) => format!("UP since {}", clock(t, offset)),
            Link::Held => "HELD DOWN".into(),
            Link::Down => "DOWN".into(),
        }
    }

    fn errors_text(&self) -> String {
        if self.errors.is_empty() {
            return "none".into();
        }
        self.errors
            .iter()
            .map(|(n, i, o)| format!("{n} {i}/{o}"))
            .collect::<Vec<_>>()
            .join("  ")
    }
}

/// How many events each station shows on the summary page.
const EVENTS: usize = 3;

/// The summary page: a short block each station, the stations of one machine line together.
pub fn text(list: &[Summary], now: SystemTime, offset: i64) -> String {
    let mut s = format!(" Meridian   {}\n", clock(now, offset));
    let mut machine: Option<&str> = None;
    for st in list {
        if machine != Some(st.machine.as_str()) {
            machine = Some(&st.machine);
            let n = list.iter().filter(|o| o.machine == st.machine).count();
            let kind = if n > 1 {
                format!("multipoint, {n} stations")
            } else {
                "point to point".into()
            };
            s += &format!("\n machine line {}  ({kind})\n", st.machine);
        }
        let ms = |v: Option<f64>| v.map_or("--".to_string(), |v| format!("{v:.1} ms"));
        let at = |t: Option<SystemTime>| t.map_or("--".to_string(), |t| clock(t, offset));
        let rate =
            |q: &[u64]| format!("{:.1} KB/s", q.last().copied().unwrap_or(0) as f64 / 1024.0);
        s += &format!(
            "\n  {:02x}  {}  {}   {}  ({})\n",
            st.station,
            st.name,
            st.partner,
            st.link_text(offset),
            if st.nrm {
                "normal response mode"
            } else {
                "disconnected"
            }
        );
        s += &format!(
            "      polls {}/s   last XID {}  SNRM {}   I-frame ack {}  BIND {}\n",
            st.polls_per_s,
            at(st.last_xid),
            at(st.last_snrm),
            ms(st.ack_ms),
            ms(st.bind_ms)
        );
        s += &format!(
            "      from the machine {} ({}) {}   to it {} ({}) {}   errors {}\n",
            st.from_machine.0,
            bytes(st.from_machine.1),
            rate(&st.rate_from_machine),
            st.to_machine.0,
            bytes(st.to_machine.1),
            rate(&st.rate_to_machine),
            st.errors_text()
        );
        for (t, e) in st.events.iter().take(EVENTS) {
            let e: String = e.chars().take(90).collect();
            s += &format!("      │ {}  {e}\n", clock(*t, offset));
        }
    }
    if list.is_empty() {
        s += "\n no line has posted yet\n";
    }
    s
}

/// The summary as JSON: `{"time": UNIX-SECONDS, "lines": [...]}`, times in Unix seconds.
pub fn json(list: &[Summary], now: SystemTime) -> String {
    let lines: Vec<Value> = list
        .iter()
        .map(|st| {
            let (state, since) = match st.link {
                Link::Up(t) => ("up", Some(unix(t))),
                Link::Held => ("held", None),
                Link::Down => ("down", None),
            };
            let errors: Vec<Value> = st
                .errors
                .iter()
                .map(|(n, i, o)| {
                    Object::new()
                        .with("name", n.as_str())
                        .with("received", *i)
                        .with("sent", *o)
                        .into()
                })
                .collect();
            let events: Vec<Value> = st
                .events
                .iter()
                .map(|(t, e)| {
                    Object::new()
                        .with("time", unix(*t))
                        .with("what", e.as_str())
                        .into()
                })
                .collect();
            Object::new()
                .with("name", st.name.as_str())
                .with("machine", st.machine.as_str())
                .with("station", format!("{:02x}", st.station))
                .with("partner", st.partner.as_str())
                .with("link", state)
                .with("link_since", since)
                .with("normal_response_mode", st.nrm)
                .with("polls_per_s", st.polls_per_s)
                .with("last_xid", st.last_xid.map(unix))
                .with("last_snrm", st.last_snrm.map(unix))
                .with(
                    "from_machine",
                    Object::new()
                        .with("iframes", st.from_machine.0)
                        .with("bytes", st.from_machine.1),
                )
                .with(
                    "to_machine",
                    Object::new()
                        .with("iframes", st.to_machine.0)
                        .with("bytes", st.to_machine.1),
                )
                .with("rate_from_machine", st.rate_from_machine.clone())
                .with("rate_to_machine", st.rate_to_machine.clone())
                .with("errors", errors)
                .with("ack_ms", st.ack_ms)
                .with("bind_ms", st.bind_ms)
                .with("events", events)
                .into()
        })
        .collect();
    Value::from(Object::new().with("time", unix(now)).with("lines", lines)).dump()
}

/// Writes the files once a second, for as long as the process runs.
fn write_files(board: Board, cfg: SummaryConfig) {
    let offset = solstice_host::time::local_offset(unix(SystemTime::now()) as i64);
    while !crate::ctx::stopped() {
        let list = board.snapshot();
        let now = SystemTime::now();
        for (file, body) in [
            (
                &cfg.file,
                cfg.file.as_ref().map(|_| text(&list, now, offset)),
            ),
            (&cfg.json, cfg.json.as_ref().map(|_| json(&list, now))),
        ] {
            if let (Some(file), Some(body)) = (file, body) {
                let tmp = format!("{file}.new");
                if std::fs::write(&tmp, body).is_ok() {
                    let _ = std::fs::rename(&tmp, file);
                }
            }
        }
        crate::ctx::sleep(Duration::from_secs(1));
    }
}

/// Text for an HTML page: `&`, `<`, `>` and `"` escaped.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A minute of bytes a second as a small line graph (SVG), scaled to its own peak.
fn graph(q: &[u64], colour: &str) -> String {
    let (w, h) = (180.0, 28.0);
    let top = q.iter().copied().max().unwrap_or(0).max(1) as f64;
    let n = q.len().max(2) as f64 - 1.0;
    let points: Vec<String> = q
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            format!(
                "{:.1},{:.1}",
                w - (q.len() - 1 - i) as f64 * w / n.max(59.0),
                h - 1.0 - v as f64 * (h - 2.0) / top
            )
        })
        .collect();
    format!(
        "<svg width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\"><line x1=\"0\" y1=\"{y}\" x2=\"{w}\" y2=\"{y}\" class=\"base\"/><polyline fill=\"none\" stroke=\"{colour}\" stroke-width=\"1.5\" points=\"{}\"/></svg>",
        points.join(" "),
        y = h - 1.0
    )
}

/// The page served at `/`: the summary as cards, a card each station, the stations of one
/// machine line under one heading; it asks for itself again each second.  No script.
pub fn html(list: &[Summary], now: SystemTime, offset: i64) -> String {
    let mut s = String::from(concat!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"1\">",
        "<title>Meridian</title><style>",
        ":root{color-scheme:light dark;--fg:#1d1d1f;--mute:#6e6e73;--card:#f5f5f7;--line:#d2d2d7;--up:#1a7f37;--down:#c62828;--held:#9a6700;--a:#0969da;--b:#8250df}",
        "@media(prefers-color-scheme:dark){:root{--fg:#e6e6e6;--mute:#9a9aa0;--card:#1f2023;--line:#3a3b3f;--up:#3fb950;--down:#f85149;--held:#d29922;--a:#58a6ff;--b:#bc8cff}}",
        "body{font:14px/1.4 system-ui,sans-serif;color:var(--fg);margin:16px 20px}",
        "h1{font-size:18px;margin:0 0 4px}h2{font-size:14px;color:var(--mute);font-weight:500;margin:18px 0 8px}",
        ".cards{display:grid;grid-template-columns:repeat(auto-fill,minmax(400px,1fr));gap:10px}",
        ".card{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:10px 12px}",
        ".top{display:flex;gap:8px;align-items:baseline}.stn{font:600 15px ui-monospace,monospace}",
        ".who{font-weight:600}.st{margin-left:auto;font-weight:600}.up{color:var(--up)}.down{color:var(--down)}.held{color:var(--held)}",
        ".kv{display:grid;grid-template-columns:auto 1fr;gap:1px 10px;margin:6px 0;color:var(--mute)}.kv b{color:var(--fg);font-weight:500}",
        ".rate{display:flex;align-items:center;gap:6px;color:var(--mute);font-size:12px}.base{stroke:var(--line)}",
        ".ev{font:12px ui-monospace,monospace;color:var(--mute);margin-top:6px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}",
        ".err{color:var(--down)}",
        "</style></head><body>"
    ));
    s += &format!(
        "<h1>Meridian</h1><div style=\"color:var(--mute)\">{}</div>",
        clock(now, offset)
    );
    if list.is_empty() {
        s += "<p>No line has posted yet.</p>";
    }
    let mut machine: Option<&str> = None;
    for st in list {
        if machine != Some(st.machine.as_str()) {
            if machine.is_some() {
                s += "</div>";
            }
            machine = Some(&st.machine);
            let n = list.iter().filter(|o| o.machine == st.machine).count();
            let kind = if n > 1 {
                format!("multipoint, {n} stations")
            } else {
                "point to point".into()
            };
            s += &format!(
                "<h2>machine line {} &middot; {kind}</h2><div class=\"cards\">",
                esc(&st.machine)
            );
        }
        let (class, state) = match st.link {
            Link::Up(_) => ("up", st.link_text(offset)),
            Link::Held => ("held", st.link_text(offset)),
            Link::Down => ("down", st.link_text(offset)),
        };
        let ms = |v: Option<f64>| v.map_or("--".to_string(), |v| format!("{v:.1} ms"));
        let at = |t: Option<SystemTime>| t.map_or("--".to_string(), |t| clock(t, offset));
        let kbs = |q: &[u64]| format!("{:.1} KB/s", q.last().copied().unwrap_or(0) as f64 / 1024.0);
        s += &format!(
            "<div class=\"card\"><div class=\"top\"><span class=\"stn\">{:02x}</span><span class=\"who\">{}</span><span style=\"color:var(--mute)\">{}</span><span class=\"st {class}\">{}</span></div>",
            st.station,
            esc(&st.partner),
            esc(&st.name),
            esc(&state)
        );
        s += &format!(
            "<div class=\"kv\"><span>line</span><b>{} &middot; polls {}/s &middot; last XID {} &middot; SNRM {}</b>\
             <span>traffic</span><b>from the machine {} ({}) &middot; to it {} ({})</b>\
             <span>timing</span><b>I-frame ack {} &middot; BIND {}</b>\
             <span>errors</span><b{}>{}</b></div>",
            if st.nrm { "normal response mode" } else { "disconnected" },
            st.polls_per_s,
            at(st.last_xid),
            at(st.last_snrm),
            st.from_machine.0,
            bytes(st.from_machine.1),
            st.to_machine.0,
            bytes(st.to_machine.1),
            ms(st.ack_ms),
            ms(st.bind_ms),
            if st.errors.is_empty() { "" } else { " class=\"err\"" },
            esc(&st.errors_text())
        );
        s += &format!(
            "<div class=\"rate\">from {}{}</div><div class=\"rate\">to&nbsp;&nbsp;&nbsp;&nbsp;{}{}</div>",
            graph(&st.rate_from_machine, "var(--a)"),
            kbs(&st.rate_from_machine),
            graph(&st.rate_to_machine, "var(--b)"),
            kbs(&st.rate_to_machine)
        );
        for (t, e) in st.events.iter().take(EVENTS) {
            s += &format!("<div class=\"ev\">{} {}</div>", clock(*t, offset), esc(e));
        }
        s += "</div>";
    }
    if machine.is_some() {
        s += "</div>";
    }
    s + "</body></html>"
}

/// The most a request's head may hold, and how long it may take to come.
const HEAD_LIMIT: u64 = 8192;
const HEAD_WAIT: Duration = Duration::from_secs(5);
/// The requests served at once; one more is closed unanswered.
const CLIENTS: usize = 8;

fn respond(mut stream: TcpStream, board: &Board, offset: i64) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let start = Instant::now();
    let mut first = String::new();
    let mut reader = BufReader::new(Read::take(&stream, HEAD_LIMIT));
    if reader.read_line(&mut first).is_err() {
        return;
    }
    if !first.ends_with('\n') {
        let _ = write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }
    // the rest of the request's head, unread
    let mut header = String::new();
    while start.elapsed() < HEAD_WAIT && reader.read_line(&mut header).is_ok_and(|n| n > 2) {
        header.clear();
    }
    let path = first.split_whitespace().nth(1).unwrap_or("");
    let (status, kind, body) = match (first.split_whitespace().next(), path) {
        (Some("GET"), "/") => (
            "200 OK",
            "text/html; charset=utf-8",
            html(&board.snapshot(), SystemTime::now(), offset),
        ),
        (Some("GET"), "/status.json") => (
            "200 OK",
            "application/json",
            json(&board.snapshot(), SystemTime::now()),
        ),
        (Some("GET"), _) => ("404 Not Found", "text/plain", "not here\n".into()),
        _ => ("405 Method Not Allowed", "text/plain", "GET only\n".into()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// Serves the page and the JSON at `addr`, each request on its own thread, [`CLIENTS`] at
/// most at once.
///
/// The listener does not block: between connections the loop looks whether its Meridian has
/// been stopped, so the address is let go with it (a machine's next IML binds it again).
fn serve(listener: TcpListener, board: Board) {
    let offset = solstice_host::time::local_offset(unix(SystemTime::now()) as i64);
    let busy = Arc::new(AtomicUsize::new(0));
    while !crate::ctx::stopped() {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                crate::ctx::sleep(ACCEPT_POLL);
                continue;
            }
            Err(_) => continue,
        };
        // an accepted stream blocks, whatever the listener (macOS hands on non-blocking)
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        if busy.fetch_add(1, Ordering::SeqCst) >= CLIENTS {
            busy.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (b, done) = (board.clone(), busy.clone());
        let served = std::thread::Builder::new()
            .name("summary-request".into())
            .spawn(move || {
                respond(stream, &b, offset);
                done.fetch_sub(1, Ordering::SeqCst);
            });
        if served.is_err() {
            busy.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// How often the server's loop looks for a stop between connections.
const ACCEPT_POLL: Duration = Duration::from_millis(100);

/// Starts what `cfg` asks for: the files' writer and the server, their threads put in
/// `threads` (each ends once its Meridian is stopped).  An address that cannot be served is the
/// error.
pub fn start(
    board: &Board,
    cfg: SummaryConfig,
    threads: &mut Vec<std::thread::JoinHandle<()>>,
) -> Result<(), String> {
    if let Some(addr) = cfg.http {
        let listener = TcpListener::bind(addr).map_err(|e| format!("summary http {addr}: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("summary http {addr}: {e}"))?;
        let b = board.clone();
        threads.push(
            crate::ctx::spawn("summary-http".into(), move || serve(listener, b))
                .map_err(|e| e.to_string())?,
        );
        crate::ctx::say(&format!("summary page on http://{addr}/"));
    }
    if cfg.file.is_some() || cfg.json.is_some() {
        let b = board.clone();
        threads.push(
            crate::ctx::spawn("summary".into(), move || write_files(b, cfg))
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(s)
    }

    fn station(name: &str, machine: &str, station: u8) -> Summary {
        Summary {
            name: name.into(),
            machine: machine.into(),
            station,
            partner: format!("NETA.{}", name.to_uppercase()),
            link: Link::Down,
            nrm: false,
            polls_per_s: 0,
            last_xid: None,
            last_snrm: None,
            from_machine: (0, 0),
            to_machine: (0, 0),
            rate_from_machine: Vec::new(),
            rate_to_machine: Vec::new(),
            errors: Vec::new(),
            ack_ms: None,
            bind_ms: None,
            events: Vec::new(),
        }
    }

    #[test]
    fn the_stations_of_a_multipoint_line_show_together_in_station_order() {
        let board = Board::new(3);
        board.place(0).post(station("b", "udp m1", 2));
        board.place(1).post(station("solo", "udp m2", 1));
        board.place(2).post(station("a", "udp m1", 1));
        let names: Vec<String> = board.snapshot().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["a", "b", "solo"]);
        let page = text(&board.snapshot(), at(0), 0);
        assert!(page.contains("machine line udp m1  (multipoint, 2 stations)"));
        assert!(page.contains("machine line udp m2  (point to point)"));
        assert!(page.find("  01  a").unwrap() < page.find("  02  b").unwrap());
    }

    #[test]
    fn a_station_block_shows_its_link_traffic_errors_and_latest_events() {
        let mut s = station("nib", "udp m1", 2);
        s.link = Link::Up(at(3600 + 16 * 60 + 42));
        s.nrm = true;
        s.polls_per_s = 103;
        s.from_machine = (10, 370);
        s.to_machine = (8, 508);
        s.rate_from_machine = vec![0, 2048];
        s.errors = vec![("LLC2 DM".into(), 4, 0)];
        s.ack_ms = Some(18.25);
        s.events = (0..5).map(|i| (at(i), format!("event {i}"))).collect();
        let page = text(&[s], at(0), 0);
        assert!(page.contains("  02  nib  NETA.NIB   UP since 01:16:42  (normal response mode)"));
        assert!(page.contains("polls 103/s   last XID --  SNRM --   I-frame ack 18.2 ms  BIND --"));
        assert!(page.contains(
            "from the machine 10 (370 B) 2.0 KB/s   to it 8 (508 B) 0.0 KB/s   errors LLC2 DM 4/0"
        ));
        assert_eq!(page.matches("│").count(), EVENTS);
    }

    #[test]
    fn the_json_carries_each_line_with_times_in_unix_seconds() {
        let mut s = station("svc", "udp m1", 1);
        s.link = Link::Up(at(1000));
        s.events = vec![(at(999), "the link is up".into())];
        let j = solstice_formats::json::parse(&json(&[s], at(1001))).unwrap();
        assert_eq!(j.get("time").and_then(Value::as_i64), Some(1001));
        let line = &j.get("lines").and_then(Value::as_array).unwrap()[0];
        assert_eq!(line.get("station").and_then(Value::as_str), Some("01"));
        assert_eq!(line.get("link").and_then(Value::as_str), Some("up"));
        assert_eq!(line.get("link_since").and_then(Value::as_i64), Some(1000));
        assert_eq!(
            line.get("events").and_then(Value::as_array).unwrap()[0]
                .get("what")
                .and_then(Value::as_str),
            Some("the link is up")
        );
    }

    #[test]
    fn the_server_answers_the_page_and_the_json_and_nothing_else() {
        use std::io::Read;
        let board = Board::new(1);
        board.place(0).post(station("svc", "udp m1", 1));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let b = board.clone();
        std::thread::spawn(move || serve(listener, b));
        let get = |path: &str| {
            let mut c = TcpStream::connect(addr).unwrap();
            write!(c, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out
        };
        assert!(get("/").starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/html"));
        let j = get("/status.json");
        assert!(j.starts_with("HTTP/1.1 200 OK\r\nContent-Type: application/json"));
        let body = solstice_formats::json::parse(j.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let line = &body.get("lines").and_then(Value::as_array).unwrap()[0];
        assert_eq!(
            line.get("partner").and_then(Value::as_str),
            Some("NETA.SVC")
        );
        assert!(get("/other").starts_with("HTTP/1.1 404"));
    }

    #[test]
    fn a_slow_or_endless_request_holds_neither_the_server_nor_its_memory() {
        let board = Board::new(1);
        board.place(0).post(station("svc", "udp m1", 1));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let b = board.clone();
        std::thread::spawn(move || serve(listener, b));
        // a client that sends nothing: the next is answered meanwhile
        let _slow = TcpStream::connect(addr).unwrap();
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        write!(c, "GET / HTTP/1.1\r\n\r\n").unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"));
        // a request line with no end is cut off at the head's limit
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(&vec![b'A'; HEAD_LIMIT as usize + 10]).unwrap();
        let mut out = Vec::new();
        let read = c.read_to_end(&mut out);
        assert!(
            !matches!(&read, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut),
            "{read:?}"
        );
        if read.is_ok() {
            assert!(out.starts_with(b"HTTP/1.1 400"));
        }
    }
}
