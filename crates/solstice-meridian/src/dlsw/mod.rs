//! Data link switching (RFC 1795, with RFC 2166's one connection between two switches): a
//! line's logical link carried over TCP to another switch -- another Meridian, or any switch
//! that speaks the standard -- in place of an Ethernet.
//!
//! A line that says `dlsw = true` has a [`port::DlswPort`] where a TAP's port would be: the
//! converter speaks LLC2 to it as to the other station on a LAN, and the port carries the link
//! as one circuit.  The process has one [`switch`]: its listening port (2065 by default), the
//! peers it dials, and the connection to each.  A line is reached by its own address: another
//! switch asking for it (CANUREACH) names it as its target and the line's other station as its
//! origin.

pub mod lan;
pub mod port;
pub mod ssp;
pub mod switch;

use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{self, Sender};

/// The `[dlsw]` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DlswConfig {
    /// Where to listen for other switches, if anywhere.
    pub listen: Option<SocketAddr>,
    /// The switches to dial.
    pub peers: Vec<SocketAddr>,
    /// The pacing window this switch grants each circuit (its capabilities' initial window).
    pub window: u16,
}

/// The port RFC 1795 reads on.
pub const PORT: u16 = 2065;

impl Default for DlswConfig {
    fn default() -> DlswConfig {
        DlswConfig {
            listen: None,
            peers: Vec::new(),
            window: 20,
        }
    }
}

/// What the switch tells a line.
pub enum ToLine {
    PeerUp { peer: usize, window: u16 },
    PeerDown(usize),
    Message { peer: usize, message: ssp::Message },
}

/// What a line has the switch send: to one peer, or to every peer up (an explorer).
pub enum ToSwitch {
    Send { peer: usize, message: ssp::Message },
    Explore(ssp::Message),
}

/// The switch being put together: a port for each line, then [`Builder::start`].
pub struct Builder {
    cfg: DlswConfig,
    lines: Vec<switch::LineEntry>,
    tx: Sender<ToSwitch>,
    rx: mpsc::Receiver<ToSwitch>,
}

impl Builder {
    pub fn new(cfg: DlswConfig) -> Builder {
        let (tx, rx) = mpsc::channel();
        Builder {
            cfg,
            lines: Vec::new(),
            tx,
            rx,
        }
    }

    /// A line's port: the line's own address and its other station's (as on an Ethernet).
    pub fn port(&mut self, name: Option<String>, own: [u8; 6], other: [u8; 6]) -> port::DlswPort {
        let (tx, rx) = mpsc::channel();
        let n = self.lines.len() as u32 + 1;
        self.lines.push(switch::LineEntry {
            port: n,
            own: ssp::bit_swapped(own),
            other: ssp::bit_swapped(other),
            tx,
        });
        port::DlswPort::new(
            name,
            n,
            own,
            other,
            self.cfg.window,
            rx,
            self.tx.clone(),
            false,
        )
    }

    /// The ports of a LAN side: one for each pair of a station on the LAN and a far station
    /// this switch stands for there.
    pub fn lan_ports(
        &mut self,
        name: &str,
        stations: &[[u8; 6]],
        remotes: &[[u8; 6]],
    ) -> Vec<port::DlswPort> {
        let mut out = Vec::new();
        for &local in stations {
            for &remote in remotes {
                let (tx, rx) = mpsc::channel();
                let n = self.lines.len() as u32 + 1;
                self.lines.push(switch::LineEntry {
                    port: n,
                    own: ssp::bit_swapped(local),
                    other: ssp::bit_swapped(remote),
                    tx,
                });
                let tag = format!("{name} {}", crate::wire::written(&local));
                out.push(port::DlswPort::new(
                    Some(tag),
                    n,
                    local,
                    remote,
                    self.cfg.window,
                    rx,
                    self.tx.clone(),
                    true,
                ));
            }
        }
        out
    }

    /// The switch, on a thread of its own; the address it listens on.
    #[cfg(test)]
    pub fn start(self) -> std::io::Result<Option<SocketAddr>> {
        self.started().map(|(at, _)| at)
    }

    /// The switch, on a thread of its own that ends once its Meridian is stopped (its listener
    /// let go with it); the address it listens on, and the thread.
    pub fn started(self) -> std::io::Result<(Option<SocketAddr>, std::thread::JoinHandle<()>)> {
        let listener = self.cfg.listen.map(TcpListener::bind).transpose()?;
        if let Some(l) = &listener {
            l.set_nonblocking(true)?;
        }
        let at = listener.as_ref().map(TcpListener::local_addr).transpose()?;
        let Builder { cfg, lines, rx, .. } = self;
        let thread = crate::ctx::spawn("dlsw".into(), move || switch::run(cfg, lines, rx, listener))?;
        Ok((at, thread))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solstice_host::net::EthernetPort;
    use solstice_lan_iop::llc2::{ethernet, from_ethernet, Event, Link, SNA_SAP};
    use std::time::{Duration, Instant};

    const A: [u8; 6] = [2, 0, 0, 0, 0x0b, 0x10];
    const B: [u8; 6] = [2, 0, 0, 0, 0x0b, 0x20];

    /// A station on a port: its link, and the units carried each way.
    struct Station {
        link: Link,
        port: port::DlswPort,
        own: [u8; 6],
        other: [u8; 6],
        heard: Vec<Event>,
    }

    impl Station {
        fn put(&mut self, pdu: Vec<u8>) {
            self.port
                .send(&ethernet(self.other, self.own, &pdu))
                .unwrap();
        }
        fn run(&mut self, now: u64) {
            while let Some(f) = self.port.recv() {
                let (_, _, pdu) = from_ethernet(&f).unwrap();
                for out in self.link.unit(pdu, now) {
                    self.port
                        .send(&ethernet(self.other, self.own, &out))
                        .unwrap();
                }
            }
            for out in self.link.tick(now) {
                self.port
                    .send(&ethernet(self.other, self.own, &out))
                    .unwrap();
            }
            self.heard.extend(self.link.events.drain(..));
        }
    }

    fn until(
        a: &mut Station,
        b: &mut Station,
        start: Instant,
        what: &str,
        mut done: impl FnMut(&Station, &Station) -> bool,
    ) {
        while !done(a, b) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "not within ten seconds: {what}"
            );
            let now = start.elapsed().as_nanos() as u64;
            a.run(now);
            b.run(now);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn two_switches_carry_a_link_identification_mode_and_information() {
        carry_a_link(false);
    }

    /// The far end a LAN side: its station is asked whether it is there (TEST) before the
    /// circuit is answered for.
    #[test]
    fn a_lan_side_tests_its_station_and_carries_the_link() {
        carry_a_link(true);
    }

    fn carry_a_link(lan: bool) {
        let mut one = Builder::new(DlswConfig {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            peers: vec![],
            window: 3,
        });
        let pa = one.port(Some("a".into()), A, B);
        let at = one.start().unwrap().unwrap();
        let mut two = Builder::new(DlswConfig {
            listen: None,
            peers: vec![at],
            window: 2,
        });
        let pb = if lan {
            two.lan_ports("v4", &[B], &[A]).remove(0)
        } else {
            two.port(Some("b".into()), B, A)
        };
        two.start().unwrap();
        let mut a = Station {
            link: Link::new(SNA_SAP, SNA_SAP),
            port: pa,
            own: A,
            other: B,
            heard: vec![],
        };
        let mut b = Station {
            link: Link::new(SNA_SAP, SNA_SAP),
            port: pb,
            own: B,
            other: A,
            heard: vec![],
        };
        let start = Instant::now();
        while a.port.peers_up().is_empty() || b.port.peers_up().is_empty() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the peers not up"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // a's identification reaches b as a command; b's answer reaches a as the response
        let xid = a.link.identify(false, true, &[0x32, 0x02]);
        a.put(xid);
        until(&mut a, &mut b, start, "b hears a's XID", |_, b| {
            !b.heard.is_empty()
        });
        assert_eq!(
            b.heard.remove(0),
            Event::Identification {
                response: false,
                poll: true,
                info: vec![0x32, 0x02]
            }
        );
        let answer = b.link.identify(true, true, &[0x32, 0x03]);
        b.put(answer);
        until(&mut a, &mut b, start, "a hears b's answer", |a, _| {
            !a.heard.is_empty()
        });
        assert_eq!(
            a.heard.remove(0),
            Event::Identification {
                response: true,
                poll: true,
                info: vec![0x32, 0x03]
            }
        );
        // a asks for the mode: up at both ends, a's only when b's is
        let sabme = a.link.connect(start.elapsed().as_nanos() as u64);
        a.put(sabme);
        until(&mut a, &mut b, start, "the mode set", |a, b| {
            a.link.up && b.link.up
        });
        assert_eq!(
            (a.heard.remove(0), b.heard.remove(0)),
            (Event::Up, Event::Up)
        );
        // more information than either window, both ways, in order
        for i in 0..12u8 {
            a.link.send(vec![0xA0, i]);
            b.link.send(vec![0xB0, i]);
        }
        until(&mut a, &mut b, start, "all information across", |a, b| {
            a.heard.len() == 12 && b.heard.len() == 12
        });
        assert_eq!(
            b.heard,
            (0..12u8)
                .map(|i| Event::Information(vec![0xA0, i]))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            a.heard,
            (0..12u8)
                .map(|i| Event::Information(vec![0xB0, i]))
                .collect::<Vec<_>>()
        );
        // b ends the link: a's ends too
        (a.heard, b.heard) = (vec![], vec![]);
        let disc = b.link.disconnect();
        b.heard.clear();
        b.put(disc);
        until(&mut a, &mut b, start, "a's link ended", |a, _| !a.link.up);
        assert_eq!(a.heard, [Event::Down]);
    }
}
