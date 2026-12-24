//! An SDLC station on the far end of a 6152's line: the far end of its serial pseudowire on a
//! UDP address (`[mfiop] line = "udp ADDRESS:PORT THIS:PORT"` names it), it holds its signals up
//! and answers what the machine's card sends as [`solstice_lan_iop::sdlc::Station`] does, each
//! frame written out in SDLC's words.
//!
//!     cargo run --release -p solstice-machine-impi --example sdlc_peer -- 127.0.0.1:24001 [c1]
//!     ... -- 127.0.0.1:24001 c1 APPN.RMTSYS
//!
//! The second argument is the station's address (hexadecimal, `c1`), the third its control
//! point's name.  With a name it identifies itself as a station like the machine's
//! ([`solstice_lan_iop::sdlc::identification_like`]); without one, with the identification
//! the machine sends it.
//!
//! It takes commands on its standard input, a line each, to be a station or a cable that
//! fails (`help` lists them): silent and answering again, busy, out of its mode, rejecting a
//! frame, slow, its signals dropped and raised, the connection ended and refused.

#[path = "shared/lu62.rs"]
mod lu62;

use lu62::{bind, hex, unhex, Script};
use solstice_host::net::pseudowire::Datagrams;
use solstice_lan_iop::line::{Reader, Record, Signals};
use solstice_lan_iop::sdlc::{describe, identification_like, Station, POLL};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const HELP: &str = "commands:
  silent | answer        answer nothing / answer again
  busy | ready           answer polls with receive not ready / with receive ready again
  dm                     leave the mode: polls are answered with disconnected mode until the mode is set again
  frmr                   answer the next poll with a frame reject
  delay MS               answer each frame MS milliseconds late (0: at once)
  dtr up|down            raise or drop data terminal ready (the machine's data set ready)
  rts up|down            raise or drop request to send (the machine's carrier)
  cts up|down            give or withhold clear to send, as a modem would
  hangup                 start the pseudowire's end again (the machine's line sees its far end go, then come back)
  refuse | accept        close the pseudowire's end / open it again
  name NAME              the control point's name from the next identification on
  xid HEX                identify with exactly these bytes (an XID's information field) from now on
  quiet | loud           do not write / write the polls answered with nothing to say
  send HEX               information to send at the next poll (the bytes after the control byte)
  protocols HEX          the next BIND's byte 7 (33: full duplex, with control vectors; b1: half duplex flip-flop, without)
  sessions FROM TO [FILE]  bind the service session, agree on the blank mode's sessions, bind one, attach the
                         distribution service and send it FILE, a message unit, as one chain; pacing is kept
  bind FROM TO [MODE]    ask for a session: a BIND from the logical unit FROM (NET.NAME) to TO, mode SNASVCMG unless given
  status                 where the station stands";

fn up(on: bool) -> &'static str {
    if on {
        "up"
    } else {
        "down"
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let addr = args.next().and_then(|a| a.parse().ok()).expect("usage: sdlc_peer ADDRESS:PORT [STATION [NAME]]");
    let station = args.next().map_or(0xC1, |s| u8::from_str_radix(&s, 16).expect("the station's address, hexadecimal"));
    let mut name = args.next();
    let open = || Datagrams::bind(addr, None).expect("bind");
    let mut link = Some(open());
    let mut peer = Station::new(station, Vec::new());
    let mut reader = Reader::default();
    let start = Instant::now();
    let say = |what: String| println!("{:>9.3} {what}", start.elapsed().as_secs_f64());
    say(format!("station {station:02x} on {addr} (UDP); `help` lists the commands"));
    // the commands, read by a thread of their own
    let (to_main, commands) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if to_main.send(line).is_err() {
                break;
            }
        }
    });
    let (mut connected, mut silent, mut refusing, mut reject_next, mut quiet) = (false, false, false, false, true);
    let mut signals = Signals { dtr: true, rts: true, cts_down: false };
    let mut delay = Duration::ZERO;
    let mut script = Script::default();
    let mut answers: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    // polls with nothing to say, not written one by one while quiet: (in, out) since last told
    let (mut idle_polls, mut idle_told) = (0u64, Instant::now());
    loop {
        while let Ok(line) = commands.try_recv() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let mut tell_signals = false;
            match words.as_slice() {
                [] => {}
                ["help"] => println!("{HELP}"),
                ["silent"] => silent = true,
                ["answer"] => silent = false,
                ["busy"] => peer.busy = true,
                ["ready"] => peer.busy = false,
                ["dm"] => peer.connected = false,
                ["frmr"] => reject_next = true,
                ["delay", ms] => match ms.parse() {
                    Ok(ms) => delay = Duration::from_millis(ms),
                    Err(_) => println!("delay MS"),
                },
                ["dtr", w @ ("up" | "down")] => {
                    signals.dtr = *w == "up";
                    tell_signals = true;
                }
                ["rts", w @ ("up" | "down")] => {
                    signals.rts = *w == "up";
                    tell_signals = true;
                }
                ["cts", w @ ("up" | "down")] => {
                    signals.cts_down = *w == "down";
                    tell_signals = true;
                }
                ["hangup"] => {
                    // a new end, a new session: the far end takes it as a line that went and came back
                    drop(link.take());
                    link = Some(open());
                }
                ["refuse"] => {
                    refusing = true;
                    link = None;
                }
                ["accept"] => {
                    refusing = false;
                    link.get_or_insert_with(open);
                }
                ["name", n] => name = Some(n.to_string()),
                ["xid", bytes @ ..] => match unhex(&bytes.concat()) {
                    Some(id) if !id.is_empty() => {
                        name = None;
                        peer.identification = id;
                    }
                    _ => println!("xid HEX"),
                },
                ["quiet"] => quiet = true,
                ["loud"] => quiet = false,
                ["send", bytes @ ..] => match unhex(&bytes.concat()) {
                    Some(info) => peer.send(info),
                    None => println!("send HEX"),
                },
                ["bind", from, to, mode @ ..] => match bind(from, to, mode.first().copied().unwrap_or("SNASVCMG"), 1, script.protocols) {
                    Some(info) => {
                        say(format!("the BIND: {}", hex(&info)));
                        peer.send(info);
                    }
                    None => println!("bind FROM TO [MODE]: names of letters and digits, NET.NAME"),
                },
                ["sessions", from, to, file @ ..] => match script.sessions(from, to, file.first().copied()) {
                    Some(info) => {
                        say(format!("the BIND of the service session: {}", hex(&info)));
                        peer.send(info);
                    }
                    None => println!("sessions FROM TO: names of letters and digits, NET.NAME"),
                },
                ["protocols", hex] => match u8::from_str_radix(hex, 16) {
                    Ok(b) => script.protocols = b,
                    Err(_) => println!("protocols HEX"),
                },
                ["status"] => {}
                _ => println!("not a command: {line}\n{HELP}"),
            }
            if let Some(l) = link.as_mut().filter(|_| tell_signals && connected) {
                l.write_state(&Record::Signals(signals).bytes());
            }
            say(format!(
                "> {line}: {}{}{}{}, {} the mode, data terminal ready {}, request to send {}, clear to send {}, answers {} ms late, named {}",
                if connected { "connected" } else { "not connected" },
                if refusing { ", closed" } else { "" },
                if silent { ", silent" } else { "" },
                if peer.busy { ", busy" } else { "" },
                if peer.connected { "in" } else { "out of" },
                up(signals.dtr),
                up(signals.rts),
                up(!signals.cts_down),
                delay.as_millis(),
                name.as_deref().unwrap_or("as the machine")
            ));
        }
        let mut bytes = Vec::new();
        let now = link.as_mut().is_some_and(|l| l.read(&mut bytes));
        if now != connected {
            connected = now;
            say(if connected { "the line is connected".into() } else { "the line is gone".into() });
            reader = Reader::default();
            answers.clear();
            peer.connected = false;
            if let Some(l) = link.as_mut().filter(|_| connected) {
                l.write_state(&Record::Signals(signals).bytes());
            }
        }
        reader.feed(&bytes);
        while let Some(record) = reader.record() {
            match record {
                Record::Signals(s) => say(format!("far end: data terminal ready {}, request to send {}", up(s.dtr), up(s.rts))),
                Record::Frame(f) | Record::Followed(f) => {
                    if f.len() > 2 && f[1] & !POLL == 0xAF {
                        match name.as_deref() {
                            Some(name) => match identification_like(&f[2..], 0x0560_0001, name) {
                                Some(id) => peer.identification = id,
                                None => say(format!("no identification can be made like this one for {name}")),
                            },
                            None if peer.identification.is_empty() => peer.identification = f[2..].to_vec(),
                            None => {}
                        }
                    }
                    let polled = f.len() >= 2 && f[1] & POLL != 0;
                    let out = if silent {
                        Vec::new()
                    } else if reject_next && polled {
                        reject_next = false;
                        vec![vec![station, 0x87 | POLL, f[1], 0, 0x01]]
                    } else {
                        peer.frame(&f)
                    };
                    // a poll with nothing to say and its like in answer: counted while quiet
                    let idle = f.len() == 2 && f[1] & 0x0F == 0x01 && out.len() == 1 && out[0].len() == 2 && out[0][1] & 0x0F == 0x01;
                    if idle && quiet {
                        idle_polls += 1;
                    } else {
                        say(format!("in  {}: {}", describe(&f), hex(&f)));
                        if out.is_empty() {
                            say("    (not answered)".into());
                        }
                        for answer in &out {
                            say(format!("out {}: {}", describe(answer), hex(answer)));
                        }
                    }
                    while let Some(info) = peer.taken.pop_front() {
                        say(format!("taken: {}", hex(&info)));
                        for unit in script.taken(&info, name.as_deref().unwrap_or("APPN.PEER"), &say) {
                            peer.send(unit);
                        }
                    }
                    let due = Instant::now() + delay;
                    answers.extend(out.into_iter().map(|a| (due, a)));
                }
            }
        }
        while answers.front().is_some_and(|a| a.0 <= Instant::now()) {
            let (_, answer) = answers.pop_front().unwrap();
            // the answers due together go out as one transmission: no idle line between them
            let followed = answers.front().is_some_and(|a| a.0 <= Instant::now());
            if let Some(l) = link.as_mut() {
                l.write(&if followed { Record::Followed(answer) } else { Record::Frame(answer) }.bytes());
            }
        }
        if idle_polls > 0 && idle_told.elapsed() >= Duration::from_secs(10) {
            say(format!("{idle_polls} polls answered receive ready (`loud` writes each)"));
            idle_polls = 0;
        }
        if idle_polls == 0 {
            idle_told = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
