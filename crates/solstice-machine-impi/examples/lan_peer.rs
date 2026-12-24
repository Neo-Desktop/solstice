//! An SNA station on an Ethernet, at the far end of a logical link (IEEE 802.2 type 2, SAP 04)
//! from a machine or from a converter that carries a machine's SDLC line onto the LAN
//! (Meridian, `solstice-meridian`): it answers a test and an exchange of identification as a peer node does,
//! takes the mode when the other station sets it, and is then the LU 6.2 node `sdlc_peer` is.
//!
//!     cargo run --release -p solstice-machine-impi --example lan_peer -- TAP 02:00:00:00:04:00 [APPN.PEER]
//!
//! TAP is a TAP interface of the host that exists (a port of the bridge the other station is
//! on); the address is the station's own; the name its control point's.  Commands on the
//! standard input, a line each; `help` lists them.

#[path = "shared/lu62.rs"]
mod lu62;
#[path = "shared/wire.rs"]
mod wire;

use lu62::{bind, hex, unhex, Script};
use solstice_lan_iop::llc2::{self, describe, ethernet, from_ethernet, Event, Link, SNA_SAP};
use solstice_lan_iop::sdlc::identification_like;
use std::time::{Duration, Instant};

const HELP: &str = "commands:
  name NAME              the control point's name from the next identification on
  connect | disconnect   set the mode (SABME) / end it (DISC) from this station
  send HEX               a path information unit to send
  protocols HEX          the next BIND's byte 7 (b3: half duplex flip-flop)
  sessions FROM TO [FILE]  bind the service session, agree on the blank mode's sessions, bind one, attach the
                         distribution service and send it FILE, a message unit, as one chain
  bind FROM TO [MODE]    ask for a session, mode SNASVCMG unless given
  loud | quiet           write / do not write the supervisory units
  status                 where the station stands";

fn main() {
    let mut args = std::env::args().skip(1);
    let usage = "usage: lan_peer TAP OWN-ADDRESS [NAME]";
    let tap = args.next().expect(usage);
    let own = args.next().and_then(|a| wire::mac(&a)).expect(usage);
    let mut name = args.next().unwrap_or_else(|| "APPN.PEER".into());
    let mut port = wire::open(&tap).unwrap_or_else(|e| panic!("{e}"));
    let start = Instant::now();
    let say = |what: String| println!("{:>9.3} {what}", start.elapsed().as_secs_f64());
    say(format!("station {} on {}, SAP {SNA_SAP:02x}; `help` lists the commands", wire::written(&own), port.describe()));
    let (to_main, commands) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if to_main.send(line).is_err() {
                break;
            }
        }
    });
    let mut link = Link::new(SNA_SAP, SNA_SAP);
    let mut script = Script::default();
    // the other station: the one that spoke to this one first
    let mut other: Option<[u8; 6]> = None;
    let mut quiet = true;
    loop {
        let now = start.elapsed().as_nanos() as u64;
        let mut out: Vec<Vec<u8>> = Vec::new();
        while let Ok(line) = commands.try_recv() {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                [] => {}
                ["help"] => println!("{HELP}"),
                ["name", n] => name = n.to_string(),
                ["connect"] => out.push(link.connect(now)),
                ["disconnect"] => out.push(link.disconnect()),
                ["loud"] => quiet = false,
                ["quiet"] => quiet = true,
                ["send", bytes @ ..] => match unhex(&bytes.concat()) {
                    Some(info) => link.send(info),
                    None => println!("send HEX"),
                },
                ["protocols", hex] => match u8::from_str_radix(hex, 16) {
                    Ok(b) => script.protocols = b,
                    Err(_) => println!("protocols HEX"),
                },
                ["bind", from, to, mode @ ..] => match bind(from, to, mode.first().copied().unwrap_or("SNASVCMG"), 1, script.protocols) {
                    Some(info) => {
                        say(format!("the BIND: {}", hex(&info)));
                        link.send(info);
                    }
                    None => println!("bind FROM TO [MODE]: names of letters and digits, NET.NAME"),
                },
                ["sessions", from, to, file @ ..] => match script.sessions(from, to, file.first().copied()) {
                    Some(info) => {
                        say(format!("the BIND of the service session: {}", hex(&info)));
                        link.send(info);
                    }
                    None => println!("sessions FROM TO: names of letters and digits, NET.NAME"),
                },
                ["status"] => {}
                _ => println!("not a command: {line}\n{HELP}"),
            }
            say(format!(
                "> {line}: the mode is {}, {} units not acknowledged, the other station {}, named {name}",
                if link.up { "set" } else { "not set" },
                link.outstanding(),
                other.as_ref().map_or("not heard yet".into(), wire::written)
            ));
        }
        while let Some(frame) = port.recv() {
            let Some((to, from, pdu)) = from_ethernet(&frame) else { continue };
            let Some(u) = llc2::unit(pdu) else { continue };
            // a station's own address, or every station's for a test or an identification
            let unnumbered = matches!(u.kind, llc2::Kind::Unnumbered(..));
            if from == own || !(to == own || (to == [0xFF; 6] && unnumbered)) || other.is_some_and(|o| o != from) {
                continue;
            }
            if u.dsap != SNA_SAP && !(u.dsap == 0 && unnumbered) {
                continue;
            }
            if other.is_none() {
                say(format!("the other station is {}", wire::written(&from)));
                other = Some(from);
            }
            let supervisory = matches!(u.kind, llc2::Kind::Supervisory(..));
            if !(supervisory && quiet) {
                say(format!("in  {}: {}", describe(pdu), hex(pdu)));
            }
            // to the null SAP: answered from it, as the station's medium access does
            if u.dsap == 0 {
                if !u.response {
                    out.push([&[u.ssap, 0x01, pdu[2]][..], u.info].concat());
                }
                continue;
            }
            out.extend(link.unit(pdu, now));
        }
        out.extend(link.tick(now));
        while let Some(event) = link.events.pop_front() {
            match event {
                Event::Identification { response: false, poll, info } => {
                    // a peer's identification: this station's like it, the secondary of the two
                    let id = if info.is_empty() { Some(Vec::new()) } else { identification_like(&info, 0x0560_0001, &name) };
                    match id {
                        Some(id) => out.push(link.identify(true, poll, &id)),
                        None => say(format!("no identification can be made like this one for {name}")),
                    }
                }
                Event::Identification { .. } => {}
                Event::Up => say("the mode is set".into()),
                Event::Down => say("the mode is ended".into()),
                Event::Information(info) => {
                    say(format!("taken: {}", hex(&info)));
                    for unit in script.taken(&info, &name, &say) {
                        link.send(unit);
                    }
                }
            }
        }
        out.extend(link.tick(now));
        if let Some(other) = other {
            for pdu in out {
                if !(quiet && matches!(llc2::unit(&pdu).map(|u| u.kind), Some(llc2::Kind::Supervisory(..)))) {
                    say(format!("out {}: {}", describe(&pdu), hex(&pdu)));
                }
                if let Err(e) = port.send(&ethernet(other, own, &pdu)) {
                    say(format!("not sent: {e}"));
                }
            }
        }
        if let Some(why) = port.ended() {
            say(format!("the wire has ended: {why}"));
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
