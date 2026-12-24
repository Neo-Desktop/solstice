//! `solstice s38tn HOST[:PORT] | DIR [--log FILE] [--script FILE]`: a System/38 console client for the terminal,
//! as tn5250 is a 5250 display's.  It connects to a System/38's console port, announces the native protocol's
//! terminal type (`S38-CONSOLE`, [`solstice_console::native`]) and runs a console of its own
//! ([`core::Console`]) on the records it is sent: the 16 x 64 screen in the host terminal, the operator's keys as
//! tn5250 lays them out ([`keymap`]), each attention key's reply and System Request sent back.
//!
//! `DIR` is a machine directory: the console's port and the first listen address come from its chassis file
//! (`[station."0.0"]`, `[listen]`).  `HOST` without a port is port 23, telnet's.
//!
//! - `--log FILE` appends every record both ways, in hex with the seconds since the start.  The cells of a
//!   non-display field are masked (`5C`): in the replies, and in the screen records the system sends after a key,
//!   which carry what was typed back.
//! - `--script FILE` runs without the terminal, one command a line ([`script`]): for tests and for a pack.
//!
//! The terminal is taken as `solstice panel` takes it ([`crate::ansi::Terminal`]: the keyboard raw, the alternate
//! screen) and given back as it was however the client ends; keys are read on a thread of their own
//! ([`keys::Keys`] decodes them), so the screen follows the system's writes while no key is pressed.

pub mod keymap;
pub mod keys;
pub mod screen;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use solstice_host::term::Tty;

use solstice_console::net::{self, Net};
use solstice_console::{Key, Session, COLS};

use self::keymap::{Action, Keymap};

pub const USAGE: &str = "usage: solstice s38tn HOST[:PORT] | DIR [--log FILE] [--script FILE]";

/// How long a passing note stays on the status line.
const NOTE: Duration = Duration::from_secs(2);

/// The command's arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct Args {
    /// `host:port`.
    pub addr: String,
    pub log: Option<String>,
    pub script: Option<String>,
}

/// The arguments after `s38tn`: `Err` is what to say (the usage, or why).
pub fn args(words: &[String]) -> Result<Args, String> {
    let mut a = Args { addr: String::new(), log: None, script: None };
    let mut it = words.iter();
    while let Some(s) = it.next() {
        match s.as_str() {
            "--log" => a.log = Some(it.next().ok_or("--log needs a file")?.clone()),
            "--script" => a.script = Some(it.next().ok_or("--script needs a file")?.clone()),
            "-h" | "--help" => return Err(USAGE.to_string()),
            _ if s.starts_with('-') => return Err(format!("unknown option {s}\n{USAGE}")),
            _ if a.addr.is_empty() => a.addr = s.clone(),
            _ => return Err(USAGE.to_string()),
        }
    }
    if a.addr.is_empty() {
        return Err(USAGE.to_string());
    }
    a.addr = address(&a.addr)?;
    Ok(a)
}

/// `HOST[:PORT]` (port 23 by default; a bare IPv6 address needs `[ ]`), or a machine directory's console.
fn address(given: &str) -> Result<String, String> {
    let dir = std::path::Path::new(given);
    if dir.join(crate::assets::CHASSIS_FILE).is_file() {
        return console_of(dir);
    }
    let has_port = given.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
    Ok(if has_port { given.to_string() } else { format!("{given}:23") })
}

/// The console's `address:port` in the machine directory `dir`: `[station."0.0"]`'s port on the first `[listen]`
/// address (this host's loopback when that is every interface).
pub fn console_of(dir: &std::path::Path) -> Result<String, String> {
    console_lookup(dir).map_err(|e| e.why)
}

/// Why a machine directory gave no console address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoConsole {
    /// What went wrong, for the operator.
    pub why: String,
    /// True when looking again will not change it: the machine is not a System/38, or its console declares no
    /// port.  False when the chassis could not be read or did not parse, which a later look may find otherwise
    /// (a chassis file being written as it was read).
    pub lasting: bool,
}

/// [`console_of`], with whether the lack of a console lasts.  The window uses this to reach a running
/// System/38's console, and stops looking only for a lack that lasts.
pub fn console_lookup(dir: &std::path::Path) -> Result<String, NoConsole> {
    let path = dir.join(crate::assets::CHASSIS_FILE);
    let c = crate::config::load(&path.to_string_lossy()).map_err(|e| NoConsole { why: format!("{}: {e}", path.display()), lasting: false })?;
    use solstice_environment::cisc::ImageKind;
    if !matches!(c.machine.image, ImageKind::S38 | ImageKind::S38Toy) {
        return Err(NoConsole {
            why: format!("{}: not a System/38 (its console is a 5250 display: connect a TN5250 client)", dir.display()),
            lasting: true,
        });
    }
    let port = c.stations.iter().find(|s| s.name() == "0.0").and_then(|s| s.listen_port).ok_or_else(|| NoConsole {
        why: format!("{}: the console declares no port ([station.\"0.0\"] port)", path.display()),
        lasting: true,
    })?;
    let ip = c.listen.addresses.first().copied().unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    let ip = if ip.is_unspecified() { std::net::IpAddr::from([127, 0, 0, 1]) } else { ip };
    Ok(if ip.is_ipv6() { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") })
}

/// One keymap action on the session ([`solstice_console::Session`] does the console work).  `Ok(false)`: the
/// operator quit.
fn run_action(s: &mut Session, a: &Action) -> Result<bool, String> {
    match a {
        Action::Key(k) => s.press(k)?,
        Action::SysReq => s.sys_req()?,
        Action::KeyError => s.keyboard_error(),
        Action::Quit => return Ok(false),
        Action::Redraw | Action::ShowKeys | Action::NotConsole(_) => {}
    }
    Ok(true)
}

/// `solstice s38tn ...`: the exit status (0 the operator quit or the script ran, 1 the connection or a script
/// line failed, 2 the arguments).
pub fn cmd_s38tn(words: &[String]) -> i32 {
    let a = match args(words) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let log = match a.log.as_ref().map(|p| std::fs::OpenOptions::new().create(true).append(true).open(p)).transpose() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("solstice s38tn: --log: {e}");
            return 2;
        }
    };
    let script_text = match &a.script {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("solstice s38tn: {path}: {e}");
                return 2;
            }
        },
        None => None,
    };
    let (tx, rx) = mpsc::channel::<Event>();
    let net_tx = tx.clone();
    let send = match net::connect(&a.addr, move |n| net_tx.send(Event::Net(n)).is_ok()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("solstice s38tn: {}: {e}", a.addr);
            return 1;
        }
    };
    let mut s = Session::new(send, log);
    match script_text {
        Some(text) => script(&mut s, &rx, &text),
        None => interactive(&mut s, tx, &rx, &a.addr),
    }
}

/// What the interactive loop waits on: the host's records and the keyboard's bytes.
pub enum Event {
    Net(Net),
    Keys(Vec<u8>),
    /// The keyboard can no longer be read: why.
    KeysClosed(String),
}

/// What the status line shows now.
fn status(s: &Session, keymap: &Keymap, note: &Option<(String, Instant)>, host: &str) -> screen::Status {
    screen::Status {
        read_out: s.read_out,
        inhibited: s.con.inhibited(),
        reset: s.con.reset_required(),
        attention: s.con.attention(),
        keys: keymap.status(),
        note: note.as_ref().map(|(n, _)| n.clone()).unwrap_or_default(),
        host: host.to_string(),
    }
}

fn interactive(s: &mut Session, tx: mpsc::Sender<Event>, rx: &mpsc::Receiver<Event>, host: &str) -> i32 {
    let mut term = match crate::ansi::Terminal::take(Tty::stdin(), Box::new(std::io::stdout())) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("solstice s38tn: the terminal: {e}");
            return 1;
        }
    };
    crate::ansi::hook_panics();
    // the keyboard on a thread of its own: the raw mode's read returns after a tenth of a second
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        loop {
            match solstice_host::term::read_keys(Tty::stdin(), &mut buf) {
                Ok(0) => {}
                Ok(n) => {
                    if tx.send(Event::Keys(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    // the session cannot go on without a keyboard: it says why and ends
                    let _ = tx.send(Event::KeysClosed(e.to_string()));
                    return;
                }
            }
        }
    });
    let (mut keys, mut keymap, mut scr) = (keys::Keys::default(), Keymap::default(), screen::Screen::default());
    let mut note: Option<(String, Instant)> = None;
    let mut full = true;
    let ended: String = loop {
        let size = solstice_host::term::window_size(Tty::stdout()).unwrap_or((80, 24));
        // the console's alarm coming on: the terminal's bell, once (a terminal's is brief, as a
        // 5251's alarm is; the console's own sounds until the operator answers)
        if s.con.take_sound() {
            let _ = term.out().write_all(b"\x07");
        }
        if let Err(e) = scr.draw(term.out(), size, &s.con, &status(s, &keymap, &note, host), full) {
            break format!("the terminal: {e}");
        }
        full = false;
        // the next event, or a tenth of a second to look at the window's size and the note
        let ev = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => ev,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if note.as_ref().is_some_and(|(_, t)| t.elapsed() > NOTE) {
                    note = None;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break "the connection ended".to_string(),
        };
        match ev {
            Event::Net(Net::Record(r)) => {
                if let Err(e) = s.apply(&r) {
                    break e;
                }
            }
            Event::Net(Net::Closed(why)) => break why,
            Event::KeysClosed(why) => break format!("the keyboard: {why}"),
            Event::Keys(bytes) => {
                let mut quit = false;
                for k in keys.feed(&bytes) {
                    if scr.popup.is_some() {
                        scr.popup = None; // any key closes it, and is not a key itself
                        full = true;
                        continue;
                    }
                    for act in keymap.feed(k) {
                        match &act {
                            Action::Redraw => full = true,
                            Action::ShowKeys => scr.popup = Some(keymap::help()),
                            Action::NotConsole(k) => note = Some((format!("not an S/38 console key: {}", k.name()), Instant::now())),
                            _ => {}
                        }
                        match run_action(s, &act) {
                            Ok(true) => {}
                            Ok(false) => quit = true,
                            Err(e) => {
                                drop(term);
                                eprintln!("solstice s38tn: {host}: {e}");
                                return 1;
                            }
                        }
                    }
                }
                if quit {
                    return 0;
                }
            }
        }
    };
    drop(term);
    eprintln!("solstice s38tn: {host}: {ended}");
    1
}

/// `--script FILE`: the session without the terminal, one command a line.
///
/// - `wait TEXT [SECONDS]`: until TEXT is on the screen and the console takes keys (a read out, not inhibited);
///   60 s by default.
/// - `type TEXT`: each character, as typed.
/// - `key NAME`: a key by the console's names (`enter`, `cf3`, `rollup`, `tab`, `reset`, ...), or `sysreq`.
/// - `hex XX`: Hex and two digits.
/// - `print`: the screen, framed, on standard output.
/// - `sleep MS`, and `#` comments.
///
/// Exit status 0 when every line ran, 1 at the first line that failed (a `wait` that timed out prints the
/// screen) or a lost connection.
pub fn script(s: &mut Session, rx: &mpsc::Receiver<Event>, text: &str) -> i32 {
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Err(e) = script_line(s, rx, line) {
            eprintln!("solstice s38tn: script line {}: {e}", n + 1);
            print!("{}", framed(s));
            return 1;
        }
    }
    0
}

/// Take the host's records until `until`.
fn pump(s: &mut Session, rx: &mpsc::Receiver<Event>, until: Instant) -> Result<(), String> {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(20))) {
            Ok(Event::Net(Net::Record(r))) => s.apply(&r)?,
            Ok(Event::Net(Net::Closed(why))) => return Err(why),
            Ok(Event::Keys(_) | Event::KeysClosed(_)) => {} // a script reads no keyboard
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= until => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("the connection ended".to_string()),
        }
    }
}

/// The screen as `print` shows it.
pub fn framed(s: &Session) -> String {
    let mut out = format!("+{}+\n", "-".repeat(COLS));
    for r in s.con.rows() {
        out.push_str(&format!("|{r}|\n"));
    }
    out.push_str(&format!("+{}+\n", "-".repeat(COLS)));
    let (r, c) = s.con.cursor_rc();
    out.push_str(&format!(
        "cursor {r},{c}  read {}  inhibited {}  reset {}  attention {}  alarm {}\n",
        s.read_out,
        s.con.inhibited(),
        s.con.reset_required(),
        s.con.attention(),
        s.con.alarm()
    ));
    out
}

fn script_line(s: &mut Session, rx: &mpsc::Receiver<Event>, line: &str) -> Result<(), String> {
    let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
    match cmd {
        "wait" => {
            let (want, secs) = match arg.rsplit_once(' ') {
                Some((t, n)) if n.parse::<f64>().is_ok() => (t, n.parse().unwrap_or(60.0)),
                _ => (arg, 60.0),
            };
            let until = Instant::now() + Duration::from_secs_f64(secs);
            loop {
                if s.con.text().contains(want) && s.read_out && !s.con.inhibited() {
                    return Ok(());
                }
                if Instant::now() >= until {
                    return Err(format!("waited {secs} s for {want:?}"));
                }
                pump(s, rx, Instant::now() + Duration::from_millis(50))?;
            }
        }
        "type" => {
            for c in arg.chars() {
                run_action(s, &Action::Key(Key::Char(c)))?;
            }
            Ok(())
        }
        "key" if arg == "sysreq" => run_action(s, &Action::SysReq).map(|_| ()),
        "key" => match Key::named(arg) {
            None => Err(format!("no key {arg:?}")),
            Some(k) => run_action(s, &Action::Key(k)).map(|_| ()),
        },
        "hex" => match u8::from_str_radix(arg, 16) {
            Ok(b) if arg.len() == 2 => run_action(s, &Action::Key(Key::Hex(b))).map(|_| ()),
            _ => Err(format!("hex {arg:?}: two hex digits")),
        },
        "print" => {
            pump(s, rx, Instant::now() + Duration::from_millis(100))?;
            print!("{}", framed(s));
            Ok(())
        }
        "sleep" => {
            let ms: u64 = arg.parse().map_err(|_| format!("sleep {arg:?}: milliseconds"))?;
            pump(s, rx, Instant::now() + Duration::from_millis(ms))
        }
        _ => Err(format!("unknown command {cmd:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::wait_for;
    use crate::link::{ConsoleLink, Handlers};

    use solstice_machine_impi::s38_console::native as machine_native;
    use std::sync::{Arc, Mutex};

    /// The window stops looking for a console only when looking again cannot find one: a chassis that is not
    /// there or does not load is looked at again; one that is not a System/38's is not.
    #[test]
    fn a_lack_of_console_lasts_only_when_the_chassis_says_so() {
        let dir = std::env::temp_dir().join(format!("solstice-console-lookup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(crate::assets::CHASSIS_FILE);
        let _ = std::fs::remove_file(&path);
        assert!(!console_lookup(&dir).unwrap_err().lasting, "no chassis yet");
        std::fs::write(&path, "[machine\nmodel = ").unwrap();
        assert!(!console_lookup(&dir).unwrap_err().lasting, "a chassis caught half written");
        let c = crate::config::s38_chassis();
        let port = c.stations.iter().find(|s| s.name() == "0.0").unwrap().listen_port.unwrap();
        let text = crate::config::emit(&c, None);
        std::fs::write(&path, &text).unwrap();
        assert!(console_lookup(&dir).unwrap().ends_with(&format!(":{port}")));
        // the same chassis with the console's port line taken out: the chassis rules refuse it, so it is a
        // chassis that does not load, looked at again (the operator may be putting the port back)
        let station = text.find("[station.\"0.0\"]").unwrap();
        let line = station + text[station..].find(&format!("port = {port}")).unwrap();
        let end = line + text[line..].find('\n').unwrap() + 1;
        std::fs::write(&path, format!("{}{}", &text[..line], &text[end..])).unwrap();
        let e = console_lookup(&dir).unwrap_err();
        assert!(!e.lasting && e.why.contains("port required"), "{e:?}");
        std::fs::write(&path, crate::config::emit(&crate::config::default_chassis(), None)).unwrap();
        let e = console_lookup(&dir).unwrap_err();
        assert!(e.lasting && e.why.contains("not a System/38"), "{e:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_port_and_the_telnet_port() {
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(args(&w(&["example.org"])).unwrap().addr, "example.org:23");
        assert_eq!(args(&w(&["127.0.0.1:23960", "--log", "x"])).unwrap(), Args { addr: "127.0.0.1:23960".into(), log: Some("x".into()), script: None });
        assert_eq!(args(&w(&["[::1]:2300"])).unwrap().addr, "[::1]:2300");
        assert!(args(&w(&[])).is_err());
        assert!(args(&w(&["h", "--keys", "legacy"])).is_err(), "an unknown option");
    }

    /// The client against the console link itself: it is served as a native client, takes the screen and a
    /// write, and its typing and Enter reach the link's native handler as a reply record.
    #[test]
    fn the_client_on_the_console_links_native_protocol() {
        let link = ConsoleLink::new(0, &[std::net::IpAddr::from([127, 0, 0, 1])], Some("IBM-3179-2"), "console", Handlers { log: Arc::new(|_| {}), ..Handlers::default() }, false);
        link.start().unwrap();
        let got = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let g = got.clone();
        link.serve_native(machine_native::TERMINAL_TYPE, Arc::new(move |rec: &[u8]| g.lock().unwrap().push(rec.to_vec())));
        // the device's screen: a prompt and an input field at row 2 col 10, a read out, the keyboard open
        let mut dev = solstice_machine_impi::s38_console::ConsoleDevice::default();
        let prompt: Vec<u8> = [&[0x11, 2, 0][..], &solstice_formats::ebcdic::cp037_encode("NAME:").unwrap(), &[0x11, 2, 9, 0x30, 0x40, 0x40, 0x40, 0x40, 0x24, 0x11, 2, 10, 0x13]].concat();
        dev.write(0x04, &prompt);
        dev.read_pending = true;
        dev.keyboard_locked = false;
        dev.indicators(0x0A); // a break message waiting: the alarm and the Attention indicator on
        link.send_native(&[], dev.native_screen());

        let (tx, rx) = mpsc::channel::<Event>();
        let send = net::connect(&format!("127.0.0.1:{}", link.port()), move |n| tx.send(Event::Net(n)).is_ok()).unwrap();
        let mut s = Session::new(send, None);
        assert_eq!(script(&mut s, &rx, "wait NAME: 5\n"), 0, "{}", framed(&s));
        assert_eq!(s.con.cursor_rc(), (2, 10));
        // the screen record's flags: the Attention indicator lit, the alarm on and told once
        assert!(s.con.attention() && s.con.alarm());
        assert!(s.con.take_sound() && !s.con.take_sound());
        // a write the link relays: the client applies it as the device did, its control byte's
        // alarm (off) and Attention (off) with the keyboard's unlock; then one that turns the
        // alarm on again
        let mut write = vec![machine_native::WRITE, 0x00, 0x35, 0, 0, 0, 2];
        write.extend_from_slice(&[0x11, 1, 0, 0xD5, 0xD6]);
        link.send_native(&[write], dev.native_screen());
        assert_eq!(script(&mut s, &rx, "wait NO 5\n"), 0, "{}", framed(&s));
        assert!(!s.con.alarm() && !s.con.attention() && !s.con.take_sound());
        let mut write = vec![machine_native::WRITE, 0x00, 0x38, 0, 0, 0, 2];
        write.extend_from_slice(&[0x11, 0, 0, 0xC8, 0xC9]);
        link.send_native(&[write], dev.native_screen());
        assert_eq!(script(&mut s, &rx, "wait HI 5\n"), 0, "{}", framed(&s));
        assert!(s.con.alarm() && !s.con.attention() && s.con.take_sound());
        assert!(framed(&s).ends_with("attention false  alarm true\n"), "{}", framed(&s));
        assert_eq!(script(&mut s, &rx, "type AB\nkey enter\n"), 0, "{}", framed(&s));
        assert!(wait_for(|| !got.lock().unwrap().is_empty()));
        assert_eq!(got.lock().unwrap()[0], [machine_native::REPLY, 0xF1, 2, 12, 0x11, 2, 10, 0xC1, 0xC2, 0x40, 0x40]);
        assert!(s.con.inhibited(), "the Enter inhibits the keyboard until the system unlocks it");
        assert_eq!(script(&mut s, &rx, "key sysreq\n"), 0);
        assert!(wait_for(|| got.lock().unwrap().len() == 2));
        assert_eq!(got.lock().unwrap()[1], [machine_native::SYS_REQ]);
        link.close();
    }
}
