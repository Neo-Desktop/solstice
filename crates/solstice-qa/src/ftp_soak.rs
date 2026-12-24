//! **solstice-ftp-soak** -- the host's side of an FTP soak over a machine's LAN port
//! (`qa/packs/v3r2-2617-ftp.pack` is the guest's side).
//!
//!     solstice-ftp-soak --out DIR [--host 10.99.3.1] [--guest 10.99.3.2] [--size-mb 8]
//!                       [--minutes 10] [--wait-minutes 60] [--client-minutes 100]
//!                       [--user QSECOFR] [--password QSECOFR]
//!
//! Once the guest's FTP server answers, it puts the guest's FTP subcommands into QGPL/FTPIN and
//! a file of random bytes to QGPL/SOAKUP, and gets that back, round after round for
//! `--minutes`.  Then it waits, up to `--client-minutes`, for the guest's own FTP client at the
//! server it runs on `--host`: the guest puts SOAKUP there, gets the file into SOAKDN and puts
//! that back.  Every copy is compared with the file.  `DIR/soak.log` is written as it goes and
//! `DIR/result.txt` at the end; the exit is 0 only when every copy matched and every transfer
//! was seen.
//!
//! It listens on port 21, so it needs that right: `qa/host/v3r2-2617-ftp.sh` runs it in a
//! network namespace of its own, where the TCP counters it reports are this soak's alone.

use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use solstice_qa::ftp::{self, Direction, Role, RoundsPlan, Server, TcpCounters, Transfer};

const USAGE: &str = "usage: solstice-ftp-soak --out DIR [--host ADDR] [--guest ADDR] [--size-mb N] [--minutes N] [--wait-minutes N] [--client-minutes N] [--user NAME] [--password TEXT]";

/// The guest's file the rounds use, and the file its client's subcommands go to.
const ROUND_FILE: &str = "QGPL/SOAKUP.SOAKUP";
const SCRIPT_FILE: &str = "QGPL/FTPIN.FTPIN";
/// The guest's client's turn: log in at the host's server, put, get, put back.
const SCRIPT: &[u8] = b"soak soak\r\nbin\r\nput QGPL/SOAKUP.SOAKUP up.bin\r\nget big.bin QGPL/SOAKDN.SOAKDN (replace\r\nput QGPL/SOAKDN.SOAKDN down.bin\r\nquit\r\n";

struct Options {
    out: PathBuf,
    host: Ipv4Addr,
    guest: Ipv4Addr,
    megabytes: usize,
    rounds: Duration,
    wait: Duration,
    client: Duration,
    user: String,
    password: String,
}

fn options(args: &[String]) -> Result<Options, String> {
    let minutes = |m: f64| Duration::from_secs_f64(m * 60.0);
    let mut o = Options { out: PathBuf::new(), host: Ipv4Addr::new(10, 99, 3, 1), guest: Ipv4Addr::new(10, 99, 3, 2), megabytes: 8, rounds: minutes(10.0), wait: minutes(60.0), client: minutes(100.0), user: "QSECOFR".into(), password: "QSECOFR".into() };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let bad = |what: &str| format!("{flag} {value}: not {what}");
        match flag.as_str() {
            "--out" => o.out = PathBuf::from(value),
            "--host" => o.host = value.parse().map_err(|_| bad("an address"))?,
            "--guest" => o.guest = value.parse().map_err(|_| bad("an address"))?,
            "--size-mb" => o.megabytes = value.parse().ok().filter(|n| *n > 0).ok_or_else(|| bad("a size"))?,
            "--minutes" => o.rounds = minutes(value.parse().map_err(|_| bad("a time"))?),
            "--wait-minutes" => o.wait = minutes(value.parse().map_err(|_| bad("a time"))?),
            "--client-minutes" => o.client = minutes(value.parse().map_err(|_| bad("a time"))?),
            "--user" => o.user = value.clone(),
            "--password" => o.password = value.clone(),
            _ => return Err(format!("{flag}: not an option")),
        }
    }
    if o.out.as_os_str().is_empty() {
        return Err("--out DIR is needed".into());
    }
    Ok(o)
}

/// The mean rate of the transfers of one role and direction, and how many.
fn mean(transfers: &[Transfer], role: Role, direction: Direction) -> Option<(f64, usize)> {
    let rates: Vec<f64> = transfers.iter().filter(|t| t.role == role && t.direction == direction).map(Transfer::kb_per_second).collect();
    (!rates.is_empty()).then(|| (rates.iter().sum::<f64>() / rates.len() as f64, rates.len()))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = match options(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("solstice-ftp-soak: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match soak(&o) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("solstice-ftp-soak: {e}");
            ExitCode::from(2)
        }
    }
}

fn soak(o: &Options) -> Result<bool, String> {
    let io = |what: &str, e: std::io::Error| format!("{what}: {e}");
    fs::create_dir_all(&o.out).map_err(|e| io("the results directory", e))?;
    let began = Instant::now();
    let file = Arc::new(Mutex::new(fs::File::create(o.out.join("soak.log")).map_err(|e| io("soak.log", e))?));
    let logger = || {
        let file = file.clone();
        move |text: &str| {
            let line = format!("{:8.1} {text}", began.elapsed().as_secs_f64());
            println!("{line}");
            if let Ok(mut f) = file.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    };
    let mut log = logger();

    // A whole number of 1024-byte records: a binary transfer fills the guest's records.
    let mut payload = vec![0u8; o.megabytes * 1024 * 1024];
    solstice_host::random::fill(&mut payload).map_err(|e| io("random bytes", e))?;
    let payload = Arc::new(payload);
    log(&format!("the file: {} bytes of random data", payload.len()));

    let before = TcpCounters::read();
    let server = Server::bind(o.host, payload.clone()).map_err(|e| io(&format!("the FTP server on {}:21", o.host), e))?;
    let served = server.state.clone();
    let server_log = logger();
    std::thread::spawn(move || server.run(server_log));

    // The guest's server: wait for it to answer, then give the guest half a minute.
    let deadline = Instant::now() + o.wait;
    let rounds = loop {
        if solstice_host::net::connect(&SocketAddrV4::new(o.guest, 21).into(), Duration::from_secs(5)).is_ok() {
            log("client: the guest's FTP server answers; the rounds begin in 30 s");
            std::thread::sleep(Duration::from_secs(30));
            let plan = RoundsPlan { guest: o.guest, user: &o.user, password: &o.password, file: ROUND_FILE, script: Some((SCRIPT_FILE, SCRIPT)), time: o.rounds };
            break ftp::rounds(&plan, &payload, &mut log);
        }
        if Instant::now() > deadline {
            log("client: the guest's FTP server never answered");
            break ftp::Rounds { transfers: Vec::new(), errors: vec!["the guest's FTP server never answered on port 21".into()] };
        }
        std::thread::sleep(Duration::from_secs(10));
    };
    log(&format!("client: {} transfers, {} errors; now the guest's own client is awaited", rounds.transfers.len(), rounds.errors.len()));

    let deadline = Instant::now() + o.client;
    while Instant::now() < deadline && !served.lock().map_err(|_| "the server's thread failed")?.done {
        std::thread::sleep(Duration::from_secs(1));
    }
    let served = served.lock().map_err(|_| "the server's thread failed")?;
    let problems = ftp::problems(&rounds, &served);

    let mut lines = vec![format!("FTP soak, host side: {}", if problems.is_empty() { "PASS" } else { "FAIL" })];
    lines.extend(problems.iter().map(|p| format!("  problem: {p}")));
    lines.push(format!("  file {} bytes; the host's rounds ran {:.1} minutes", payload.len(), o.rounds.as_secs_f64() / 60.0));
    for (what, role, direction) in [("the host puts", Role::GuestServes, Direction::ToGuest), ("the host gets", Role::GuestServes, Direction::FromGuest)] {
        if let Some((rate, n)) = mean(&rounds.transfers, role, direction) {
            lines.push(format!("  {what}: {n} transfers, {rate:.1} KB/s mean"));
        }
    }
    lines.extend(served.transfers.iter().map(|t| format!("  {t}")));
    let all = rounds.transfers.iter().chain(&served.transfers);
    let (pauses, longest) = all.fold((0, Duration::ZERO), |(n, l), t| (n + t.pauses, l.max(t.longest_gap)));
    lines.push(format!("  pauses of {} s or more in the data: {pauses} (the longest gap {:.1} s)", ftp::PAUSE.as_secs(), longest.as_secs_f64()));
    lines.push(match (before, TcpCounters::read()) {
        (Some(b), Some(a)) => {
            let c = a.since(b);
            format!("  the host's TCP: {} segments in, {} out, {} sent again by the host, {} came again from the guest, {} timeouts", c.segments_in, c.segments_out, c.sent_again, c.came_again, c.timeouts)
        }
        _ => "  the host's TCP counters: not available on this host".into(),
    });
    let text = lines.join("\n");
    log(&text);
    fs::write(o.out.join("result.txt"), format!("{text}\n")).map_err(|e| io("result.txt", e))?;
    Ok(problems.is_empty())
}
